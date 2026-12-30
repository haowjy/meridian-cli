use crate::replay::*;
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::core::{Engine, Input};
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};

const CODEX_IDS: [&str; 5] = [
    "aaaaaaaa-1111-4111-8111-111111111111",
    "bbbbbbbb-1111-4111-8111-111111111111",
    "cccccccc-1111-4111-8111-111111111111",
    "dddddddd-1111-4111-8111-111111111111",
    "eeeeeeee-1111-4111-8111-111111111111",
];

#[test]
fn codex_opens_joins_and_loses_a_message_accepted_just_before_an_interrupt() {
    let [a, b, c, d, e] = CODEX_IDS;
    let recording = "codex/join-and-interrupt.txt";
    let mut run = Run::new(HarnessKind::Codex, SessionMode::Fresh, true, recording);
    run.input(message(a, true));
    run.until("requestApproval");
    run.expect(&[
        "bound",
        &format!("sending {a}"),
        &format!("started {a}"),
        "asks commandExecution",
    ]);
    let written = run.written();
    let methods: Vec<_> = written.iter().map(|line| &line["method"]).collect();
    let handshake = [
        "initialize",
        "initialized",
        "configRequirements/read",
        "config/read",
        "thread/start",
    ];
    assert_eq!(methods[..5], handshake);
    assert_eq!(written[5]["id"], a);
    let thread = &written[4]["params"];
    assert_eq!(thread["approvalsReviewer"], "user");
    assert_eq!(thread["config"]["default_permissions"], "meridian");
    let servers = json!({ "theirs": { "enabled": false } });
    assert_eq!(thread["config"]["mcp_servers"], servers);
    run.answer(true);
    assert_eq!(run.written()[0]["result"], json!({ "decision": "accept" }));

    run.input(message(b, true));
    let steer = run.written().remove(0);
    assert_eq!(
        (&steer["method"], &steer["id"]),
        (&json!("turn/steer"), &json!(b))
    );
    // Codex's answer to it isn't yet proof that the execution read it.
    run.until(&format!("\"id\": \"{b}\""));
    run.expect(&["closed allow", &format!("sending {b}")]);
    run.until("turn/completed");
    run.expect(&[&format!("joined {b}"), "completed done pear"]);

    run.input(message(c, true));
    run.until(&format!("\"clientId\": \"{c}\""));
    run.input(message(d, true));
    run.input(interrupt(Some(c)));
    // The recorded one came earlier, when the reply to `turn/start` still counted as a start.
    let turn = "01a2afb0-19e7-7121-aa4a-6148568e59c7";
    run.feed(json!({ "id": d, "result": { "turnId": turn } }));
    assert_eq!(run.written().pop().unwrap()["method"], "turn/interrupt");
    run.until("turn/completed");
    run.input(message(e, true));
    run.rest();
    run.expect(&[
        &format!("sending {c}"),
        &format!("started {c}"),
        &format!("sending {d}"),
        &format!("unknown {d}"),
        "cancelled the-interrupt",
        &format!("sending {e}"),
        &format!("started {e}"),
        "completed after",
    ]);
}

#[test]
fn codex_message_refused_at_an_executions_end_starts_the_next() {
    let (a, b) = (
        "aaaaaaaa-8881-4111-8111-111111111111",
        "bbbbbbbb-8881-4111-8111-111111111111",
    );
    let mut run = Run::codex("codex/refused.txt");
    run.input(message(a, true));
    run.until("firstUnread");
    run.events.clear();
    run.written();
    run.input(message(b, true));
    run.rest();
    // Codex says so only after the execution's end.
    run.expect(&[
        &format!("sending {b}"),
        "completed one",
        &format!("refused {b}"),
        &format!("sending {b}"),
        &format!("started {b}"),
        "completed two",
    ]);
    let written = run.written();
    let methods: Vec<_> = written.iter().map(|line| &line["method"]).collect();
    assert_eq!(methods, ["turn/steer", "turn/start"]);
}

#[test]
fn codex_usage_is_each_calls_own_even_after_a_resume() {
    let mut run = Run::codex("codex/join-and-interrupt.txt");
    // Without a policy there is no `config/read`, and its recorded reply changes nothing.
    run.input(message(CODEX_IDS[0], true));
    run.until("turn/completed");
    assert_eq!(run.usage(), [(9466, 126), (170, 40), (66, 55)]);

    let id = "01a2afaf-eb05-7e43-b3ab-a0c3bb1d6817".to_owned();
    let mode = SessionMode::Resume(id);
    let mut run = Run::new(HarnessKind::Codex, mode, false, "codex/resume.txt");
    run.input(message("aaaaaaaa-3333-4111-8111-111111111111", true));
    run.rest();
    assert_eq!(run.usage(), [(3430, 5)]);
    assert_eq!(brief(run.events.last().unwrap()).unwrap(), "completed pear");
}

/// A Codex process with the turn `t`, which carries `a`.
fn codex_execution() -> Run {
    let mut run = Run::codex("");
    run.input(message("a", true));
    run.feed(json!({ "id": "engine:initialize", "result": {} }));
    run.feed(json!({ "id": "engine:thread", "result": { "thread": { "id": "th" } } }));
    run.feed(json!({ "id": "a", "result": { "turn": { "id": "t" } } }));
    // Codex takes it before it has written it down.
    run.expect(&["bound", "sending a"]);
    let item = json!({ "type": "userMessage", "id": "u", "clientId": "a" });
    let params = json!({ "threadId": "th", "turnId": "t", "item": item });
    run.feed(json!({ "method": "item/started", "params": params }));
    run.expect(&["started a"]);
    run.written();
    run
}

fn codex_end(turn: Value) -> Value {
    json!({ "method": "turn/completed", "params": { "threadId": "th", "turn": turn } })
}

#[test]
fn codex_gets_an_answer_to_every_request() {
    let mut run = codex_execution();
    run.feed(json!({ "id": 7, "method": "brand/new", "params": {} }));
    let answer = &run.written()[0];
    assert_eq!(
        (&answer["id"], &answer["error"]["code"]),
        (&json!(7), &json!(-32601))
    );
    run.expect(&["reported brand/new"]);
    let deny = [
        (
            "item/fileChange/requestApproval",
            json!({ "decision": "decline" }),
        ),
        (
            "mcpServer/elicitation/request",
            json!({ "action": "decline" }),
        ),
        (
            "item/permissions/requestApproval",
            json!({ "permissions": {}, "scope": "turn" }),
        ),
        ("item/tool/requestUserInput", json!({ "answers": {} })),
    ];
    for (n, (method, expected)) in deny.into_iter().enumerate() {
        run.feed(json!({ "id": n, "method": method, "params": { "turnId": "t" } }));
        run.answer(false);
        assert_eq!(run.written()[0]["result"], expected, "{method}");
    }
    run.events.clear();
    // One Codex takes back, and one its execution leaves behind.
    run.feed(json!({ "id": 8, "method": "item/fileChange/requestApproval", "params": { "turnId": "t" } }));
    let resolved = json!({ "threadId": "th", "requestId": 8 });
    run.feed(json!({ "method": "serverRequest/resolved", "params": resolved }));
    run.feed(json!({ "id": 9, "method": "item/fileChange/requestApproval", "params": { "turnId": "t" } }));
    run.feed(codex_end(json!({ "id": "t", "status": "completed" })));
    let [asks, gone] = ["asks fileChange", "closed withdrawn"];
    run.expect(&[asks, gone, asks, gone, "completed "]);
}

#[test]
fn codex_ends_an_execution_as_what_it_says() {
    let spent = json!({ "message": "limit", "codexErrorInfo": "usageLimitExceeded" });
    let dropped = json!({ "message": "gone", "codexErrorInfo": { "httpConnectionFailed": {} } });
    for (execution, expected) in [
        (
            json!({ "id": "t", "status": "failed", "error": spent }),
            "error out_of_quota",
        ),
        (
            json!({ "id": "t", "status": "failed", "error": dropped }),
            "error httpConnectionFailed",
        ),
        (
            json!({ "id": "t", "status": "brand_new" }),
            "error protocol_changed",
        ),
        (json!({ "id": "t" }), "error protocol_changed"),
        (
            json!({ "id": "t", "status": "interrupted" }),
            "cancelled by itself",
        ),
    ] {
        let mut run = codex_execution();
        // A subagent's thread, on the same connection.
        let other = json!({ "id": "u", "status": "completed" });
        let params = json!({ "threadId": "other", "turn": other });
        run.feed(json!({ "method": "turn/completed", "params": params }));
        run.feed(codex_end(execution));
        run.expect(&[expected]);
    }
}

#[test]
fn codex_message_it_needs_and_cannot_read_is_no_success() {
    let mut run = codex_execution();
    run.feed(codex_end(json!({ "status": "completed" })));
    run.expect(&["error protocol_changed"]);

    let mut run = codex_execution();
    let textless = json!({ "type": "agentMessage", "id": "m" });
    let params = json!({ "threadId": "th", "turnId": "t", "item": textless });
    run.feed(json!({ "method": "item/completed", "params": params }));
    run.feed(codex_end(json!({ "id": "t", "status": "completed" })));
    run.expect(&["error protocol_changed"]);

    // Those servers would run unasked.
    let mut run = Run::new(HarnessKind::Codex, SessionMode::Fresh, true, "");
    run.input(message("a", true));
    run.feed(json!({ "id": "engine:initialize", "result": {} }));
    run.feed(json!({ "id": "engine:requirements", "result": { "requirements": null } }));
    let servers = json!({ "config": { "mcp_servers": ["one"] } });
    run.feed(json!({ "id": "engine:config", "result": servers }));
    run.expect(&["failed a"]);

    let mut run = Run::codex("");
    run.input(message("a", true));
    run.feed(json!({ "id": "engine:initialize" }));
    run.expect(&["failed a"]);

    // Too long for Codex. It says so before it takes anything.
    let mut run = Run::codex("");
    run.input(message("a", true));
    run.feed(json!({ "id": "engine:initialize", "result": {} }));
    run.feed(json!({ "id": "engine:thread", "result": { "thread": { "id": "th" } } }));
    let error = json!({ "code": -32602, "message": "too long" });
    run.feed(json!({ "id": "a", "error": error }));
    run.expect(&["bound", "sending a", "failed a"]);
}

/// Codex has the message only once it says so, and it runs one twice that comes twice.
#[test]
fn codex_message_that_it_may_have_is_never_sent_again() {
    let item = |turn: &str| {
        let item = json!({ "type": "userMessage", "id": "item-b", "clientId": "b" });
        let params = json!({ "threadId": "th", "turnId": turn, "item": item });
        json!({ "method": "item/completed", "params": params })
    };
    let internal = json!({ "id": "b", "error": { "code": -32603, "message": "broke" } });
    let accepted = json!({ "id": "b", "result": { "turnId": "t" } });
    // As a steer, which Codex took or answered with an error that doesn't say that it took nothing.
    for (reply, taken) in [(&internal, true), (&internal, false), (&accepted, false)] {
        let mut run = codex_execution();
        run.input(message("b", true));
        run.feed(reply.clone());
        run.expect(&["sending b"]);
        if taken {
            run.feed(item("t"));
        }
        run.feed(codex_end(json!({ "id": "t", "status": "completed" })));
        run.expect(&[if taken { "joined b" } else { "unknown b" }, "completed "]);
        assert_eq!(run.written().len(), 1);
    }

    // As a turn of its own, which comes after the error, if it comes.
    let idle = || {
        let mut run = codex_execution();
        run.feed(codex_end(json!({ "id": "t", "status": "completed" })));
        run.input(message("b", true));
        run.feed(internal.clone());
        run.expect(&["completed ", "sending b"]);
        run
    };
    for taken in [true, false] {
        let mut run = idle();
        let params = json!({ "threadId": "th", "turn": { "id": "next" } });
        run.feed(json!({ "method": "turn/started", "params": params }));
        run.expect(&[]);
        if taken {
            run.feed(item("next"));
        }
        run.feed(codex_end(json!({ "id": "next", "status": "completed" })));
        run.expect(match taken {
            true => &["started b", "completed "],
            false => &["started ", "unknown b", "completed "],
        });
        assert_eq!(run.written().len(), 1);
    }
    let mut run = idle();
    run.tick(0);
    run.tick(120_000);
    run.expect(&["unknown b"]);
    assert!(run.signalled);
}

#[test]
fn codex_that_ignores_an_interrupt_is_given_up_whatever_else_it_says() {
    let mut run = codex_execution();
    run.input(interrupt(Some("a")));
    run.tick(0);
    let params = json!({ "threadId": "th", "turnId": "t", "itemId": "m", "delta": "more" });
    run.feed(json!({ "method": "item/agentMessage/delta", "params": params }));
    run.tick(29_999);
    run.expect(&[]);
    run.tick(30_000);
    run.expect(&["error protocol_changed"]);
    assert!(run.signalled);
}

#[test]
fn codex_dead_or_silent_before_a_message_was_written_never_sent_it() {
    let mut run = Run::codex("");
    run.input(message("a", true));
    run.exit();
    run.expect(&["withdrawn a", "exited"]);

    let mut run = Run::codex("");
    run.input(message("a", true));
    run.tick(0);
    run.tick(120_000);
    run.expect(&["failed a"]);
}

#[test]
fn codex_fork_has_its_own_id_and_none_of_its_parents_usage() {
    let message_id = "12a78dee-ad8d-430f-bd2f-c7075b314b6c";
    let parent = "01a2b98e-35bb-7073-a5a9-6ae742ce482f";
    let mode = SessionMode::Fork(parent.into());
    let mut run = Run::new(HarnessKind::Codex, mode, false, "codex/fork.txt");
    run.input(message(message_id, true));
    run.rest();
    let native_id = "01a2b98e-5ebf-7873-96e6-925a0e5a0012".to_owned();
    assert!(run.events.contains(&Event::NativeBound { native_id }));
    assert_eq!(run.usage(), [(9432, 122)]);
    let written = run.written();
    let fork = written.iter().find(|line| line["id"] == "engine:thread");
    let fork = fork.unwrap();
    assert_eq!(fork["method"], "thread/fork");
    assert_eq!(fork["params"]["threadId"], parent);
    // As the parent says of itself, since nothing here names them.
    assert_eq!(fork["params"]["model"], "gpt-5.6-luna");
    let turn = written.iter().find(|line| line["id"] == message_id);
    assert_eq!(turn.unwrap()["params"]["effort"], "low");

    // The parent's count may also come once the fork's first turn runs.
    let mut run = codex_execution();
    let total = json!({ "inputTokens": 100, "outputTokens": 10 });
    let usage = json!({ "total": total, "last": total });
    let params = json!({ "threadId": "th", "turnId": "the-parents", "tokenUsage": usage });
    run.feed(json!({ "method": "thread/tokenUsage/updated", "params": params }));
    assert_eq!(run.usage(), []);
}

/// Without them a thread that goes on has them only until it is summarized.
#[test]
fn codex_gets_instructions_beside_the_persons_own() {
    for (mode, method, id) in [
        (SessionMode::Fresh, "thread/start", "new"),
        (SessionMode::Resume("p".into()), "thread/resume", "p"),
        (SessionMode::Fork("p".into()), "thread/fork", "new"),
    ] {
        let mut request = LaunchRequest::new(HarnessKind::Codex, mode, "/work".into());
        request.model = Some("gpt-5.6-luna".into());
        request.effort = Some("low".into());
        request.system_prompt = Some("Be brief.".into());
        let mut run = Run::codex("");
        run.engine = Engine::new(&request, None);
        run.input(Input::Opened);
        run.input(message("a", true));
        run.feed(json!({ "id": "engine:initialize", "result": {} }));
        assert_eq!(run.written.remove(2)["method"], "config/read");
        let config = json!({ "developer_instructions": "Mine." });
        run.feed(json!({ "id": "engine:config", "result": { "config": config } }));
        if method == "thread/fork" {
            // What it doesn't say is as the launch has it.
            run.feed(json!({ "id": "engine:parent", "result": { "thread": { "id": "p" } } }));
            assert_eq!(run.written.remove(2)["method"], "thread/read");
        }
        run.feed(json!({ "id": "engine:thread", "result": { "thread": { "id": id } } }));
        let written = run.written();
        let (thread, turn) = (&written[2], &written[3]);
        assert_eq!(thread["method"], method);
        assert_eq!(thread["params"]["model"], "gpt-5.6-luna");
        assert_eq!(
            thread["params"]["developerInstructions"],
            "Mine.\n\nBe brief."
        );
        assert_eq!(turn["params"]["effort"], "low");
    }
}
