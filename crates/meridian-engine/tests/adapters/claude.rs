use crate::replay::*;
use meridian_engine::adapter::{HarnessKind, SessionMode};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};

#[test]
fn claude_joins_a_message_into_the_running_execution() {
    let mut run = Run::claude("claude/midturn.txt");
    let (a, b) = (
        "aaaaaaaa-1111-4000-8000-00000000000a",
        "bbbbbbbb-1111-4000-8000-00000000000b",
    );
    run.input(message(a, true));
    assert_eq!(run.written()[0]["priority"], "later");
    run.until("rate_limit_event");
    run.input(message(b, true));
    let line = run.written().remove(0);
    assert_eq!((&line["uuid"], line.get("priority")), (&json!(b), None));
    run.until("task_notification");
    run.expect(&[
        &format!("sending {a}"),
        &format!("started {a}"),
        "bound",
        &format!("sending {b}"),
    ]);
    run.rest();
    assert_eq!(run.usage(), [(4, 86)]);
    // It was recorded without the partial messages that say when a reply begins.
    let saved = format!("saved {a}+{b}");
    run.expect(&[&format!("joined {b}"), &saved, "completed pear"]);
}

#[test]
fn claude_asks_and_an_interrupt_withdraws_the_request() {
    let mut run = Run::claude("claude/interrupt.txt");
    run.input(message("u-turn-1", true));
    run.until("can_use_tool");
    let id = run.engine.core.permissions.first().unwrap().clone();
    run.written();
    run.input(interrupt(Some("u-turn-1")));
    assert_eq!(run.written()[0]["request"]["subtype"], "interrupt");
    run.until("\"result\"");
    let (allow, message_text) = (true, None);
    run.input(Input::Answer {
        id,
        allow,
        message: message_text,
    });
    assert_eq!(run.written(), [] as [Value; 0]);
    run.input(message("u-turn-2", true));
    run.rest();
    run.expect(&[
        "sending u-turn-1",
        "started u-turn-1",
        "bound",
        "asks Write",
        "closed withdrawn",
        "saved u-turn-1",
        "cancelled the-interrupt",
        "sending u-turn-2",
        "started u-turn-2",
        "completed plum",
    ]);
}

#[test]
fn claude_is_answered() {
    let mut run = Run::claude("claude/deny.txt");
    run.input(message("u-turn-1", true));
    run.until("can_use_tool");
    run.written();
    run.answer(false);
    let answer = &run.written()[0]["response"]["response"];
    assert_eq!(answer, &json!({ "behavior": "deny", "message": "Denied." }));
    run.until("\"result\"");
    assert!(briefs(&run.events).contains(&"closed deny".to_owned()));

    let mut run = Run::claude("claude/join-and-interrupt.txt");
    run.input(message("11111111-1111-4111-8111-111111111111", true));
    run.until("can_use_tool");
    run.written();
    run.answer(true);
    let answer = &run.written()[0]["response"]["response"];
    assert_eq!(
        answer["updatedInput"]["command"],
        "sleep 6 && touch made.txt"
    );
}

#[test]
fn claude_starts_the_message_an_interrupted_execution_never_read() {
    let ids = ["1", "2", "3", "4"].map(|n| n.repeat(8) + "-1111-4111-8111-111111111111");
    let mut run = Run::claude("claude/join-and-interrupt.txt");
    run.input(message(&ids[0], true));
    run.until("can_use_tool");
    run.answer(true);
    run.input(message(&ids[1], true));
    run.until("\"terminal_reason\"");
    run.events.clear();
    run.input(message(&ids[2], false));
    run.until("\"started\"");
    run.input(message(&ids[3], true));
    run.input(interrupt(Some(&ids[2])));
    run.rest();
    run.expect(&[
        &format!("sending {}", ids[2]),
        &format!("started {}", ids[2]),
        &format!("sending {}", ids[3]),
        &format!("saved {}", ids[2]),
        "cancelled the-interrupt",
        &format!("started {}", ids[3]),
        "completed joined-late",
    ]);
}

#[test]
fn claude_background_work_ends_with_the_execution_that_answers_it() {
    let mut run = Run::claude("claude/background.txt");
    run.input(message("11111111-2222-4111-8111-111111111111", true));
    run.until("\"terminal_reason\"");
    assert!(!run.engine.core.is_idle());
    run.rest();
    assert!(run.engine.core.is_idle());
    let events = briefs(&run.events);
    let expected = [
        "background true",
        "completed INTERIM",
        "started ",
        "completed FINISHED-77",
        "background false",
    ];
    assert_eq!(events[events.len() - 5..], expected);
}

/// A Claude process with an execution that carries `a`.
fn claude_execution() -> Run {
    let mut run = Run::claude("");
    run.input(message("a", true));
    run.feed(json!({ "type": "command_lifecycle", "command_uuid": "a", "state": "started" }));
    run.feed(json!({ "type": "system", "subtype": "init", "session_id": "s" }));
    run.expect(&["sending a", "started a", "bound"]);
    let begins = json!({ "type": "message_start", "message": { "id": "r" } });
    run.feed(json!({ "type": "stream_event", "event": begins }));
    run.expect(&["saved a"]);
    run.written();
    run
}

fn claude_result(changes: Value) -> Value {
    let mut result = json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "report",
        "stop_reason": "end_turn", "terminal_reason": "completed",
    });
    for (name, value) in changes.as_object().unwrap() {
        result[name] = value.clone();
    }
    result
}

fn background(tasks: Value) -> Value {
    json!({ "type": "system", "subtype": "background_tasks_changed", "tasks": tasks })
}

#[test]
fn claude_background_work_that_nothing_answers_ends_after_a_quiet_time() {
    let mut run = claude_execution();
    run.feed(background(json!([{ "task_id": "t", "ambient": true }])));
    run.expect(&[]);
    run.feed(background(json!([{ "task_id": "t" }])));
    run.feed(claude_result(json!({})));
    run.tick(1_000);
    run.tick(60_000);
    run.expect(&["background true", "completed report"]);
    run.feed(background(json!([])));
    run.tick(61_000);
    run.tick(65_900);
    run.expect(&[]);
    run.tick(66_000);
    run.expect(&["background false"]);
}

#[test]
fn claude_is_never_told_to_go_to_another_conversation() {
    for text in [
        "/clear",
        " \n/clear now",
        "/new",
        "/reset",
        "/resume x",
        "/branch",
    ] {
        let mut run = Run::claude("");
        run.input(Input::Message {
            id: "m1".into(),
            text: text.into(),
            may_join: true,
        });
        assert!(run.written.is_empty(), "{text}");
        let reason = "a headless spawn cannot move to another conversation".to_owned();
        let id = "m1".to_owned();
        assert_eq!(
            run.events.last(),
            Some(&Event::MessageFailed { id, reason })
        );
    }
    let mut run = Run::claude("");
    run.input(Input::Message {
        id: "m1".into(),
        text: "/clearly not a command".into(),
        may_join: true,
    });
    assert_eq!(run.written.len(), 1);
}

#[test]
fn claude_in_another_session_ends_the_execution_and_keeps_the_first_one() {
    let mut run = claude_execution();
    run.feed(json!({ "type": "system", "subtype": "init", "session_id": "s" }));
    run.expect(&[]);
    run.feed(json!({ "type": "system", "subtype": "init", "session_id": "another" }));
    run.expect(&["error conversation_moved"]);
}

#[test]
fn claude_gets_an_answer_to_a_request_it_is_not_known_to_make() {
    let mut run = claude_execution();
    let request = json!({ "subtype": "brand_new", "email": "user@example.com" });
    run.feed(json!({ "type": "control_request", "request_id": "r", "request": request }));
    let response = &run.written()[0]["response"];
    assert_eq!(
        (&response["subtype"], &response["request_id"]),
        (&json!("error"), &json!("r"))
    );
    assert!(!format!("{:?}", run.events).contains("user@example.com"));
    run.expect(&["reported control_request/brand_new"]);
}

#[test]
fn claude_results_end_an_execution_as_what_they_say() {
    let long = "x".repeat(10_000);
    for (changes, expected) in [
        (json!({}), vec!["completed report"]),
        // The false failures: `is_error` over a report that ended well.
        (
            json!({ "is_error": true }),
            vec!["reported result/is_error", "completed report"],
        ),
        (
            json!({ "is_error": true, "stop_reason": null }),
            vec!["error api_error"],
        ),
        (
            json!({ "is_error": true, "api_error_status": 529 }),
            vec!["error api_error"],
        ),
        (json!({ "is_error": null }), vec!["error protocol_changed"]),
        (
            json!({ "subtype": "brand_new" }),
            vec!["error protocol_changed"],
        ),
        (json!({ "result": null }), vec!["error protocol_changed"]),
        (
            json!({ "stop_reason": "brand_new" }),
            vec!["error protocol_changed"],
        ),
        (json!({ "stop_reason": "refusal" }), vec!["error refusal"]),
        (json!({ "stop_reason": 1 }), vec!["error protocol_changed"]),
        (
            json!({ "terminal_reason": {} }),
            vec!["error protocol_changed"],
        ),
        (
            json!({ "terminal_reason": "prompt_too_long" }),
            vec!["error prompt_too_long"],
        ),
        (
            json!({ "subtype": "error_max_turns", "result": null, "errors": [long] }),
            vec!["error error_max_turns"],
        ),
    ] {
        let mut run = claude_execution();
        run.feed(claude_result(changes));
        run.expect(&expected);
    }
}

#[test]
fn claude_message_is_dropped_only_where_it_says_so() {
    let changed = ["sending a", "reported command_lifecycle", "unknown a"];
    for (state, expected) in [
        ("cancelled", &["sending a", "failed a"][..]),
        ("brand_new", &changed),
    ] {
        let mut run = Run::claude("");
        run.input(message("a", true));
        run.feed(json!({ "type": "command_lifecycle", "command_uuid": "a", "state": "queued" }));
        run.feed(json!({ "type": "command_lifecycle", "command_uuid": "a", "state": state }));
        run.expect(expected);
    }
}

#[test]
fn claude_out_of_quota_says_when_it_resets() {
    let mut run = claude_execution();
    let window = json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1797 });
    run.feed(json!({ "type": "rate_limit_event", "rate_limit_info": window }));
    let content = json!([{ "type": "text", "text": "You've hit your limit" }]);
    let message = json!({ "id": "m", "content": content });
    run.feed(json!({ "type": "assistant", "error": "rate_limit", "message": message }));
    run.feed(claude_result(
        json!({ "is_error": true, "stop_reason": "stop_sequence" }),
    ));
    let Event::ExecutionError { reason, detail, .. } = run.events.last().unwrap() else {
        panic!("{:?}", run.events);
    };
    assert_eq!(reason, "out_of_quota");
    assert_eq!(
        detail.as_deref(),
        Some("You've hit your limit (resets at Unix time 1797)")
    );
}

#[test]
fn an_interrupt_claude_never_answers_fails_the_execution() {
    let mut run = claude_execution();
    run.input(interrupt(Some("a")));
    run.tick(0);
    run.tick(29_999);
    run.expect(&[]);
    let step = run.engine.tick(30_000);
    assert!(step.request_signal_interrupt);
    assert_eq!(briefs(&step.events), ["error protocol_changed"]);
    run.input(message("b", true));
    run.expect(&["failed b"]);
}

#[test]
fn claude_fork_is_a_session_of_its_own() {
    let message_id = "a1432e5e-307c-48e6-8c8c-e48d1c07b9a3";
    let mode = SessionMode::Fork("the-parent".into());
    let mut run = Run::new(HarnessKind::Claude, mode, false, "claude/fork.txt");
    run.input(message(message_id, true));
    run.rest();
    let native_id = "4857e4b0-bf4c-47c8-8649-639b3336da0e".to_owned();
    assert!(run.events.contains(&Event::NativeBound { native_id }));
    let Event::ExecutionCompleted { text } = run.events.last().unwrap() else {
        panic!("{:?}", run.events);
    };
    assert!(text.contains("sleep 25"), "{text}");
}
