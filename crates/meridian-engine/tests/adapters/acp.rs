use crate::replay::*;
use meridian_engine::adapter::{AcpProgram, HarnessKind, LaunchRequest, SessionMode, plan_launch};
use meridian_engine::core::{Engine, Input};
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};

fn request(mode: SessionMode) -> LaunchRequest {
    LaunchRequest::new(HarnessKind::Acp, mode, "/work".into())
}

fn start(request: &LaunchRequest, recording: &str) -> Run {
    let mut run = Run::new(HarnessKind::Acp, SessionMode::Fresh, false, recording);
    run.engine = Engine::new(request, None);
    run.input(Input::Opened);
    run
}

fn resume(id: &str) -> SessionMode {
    SessionMode::Resume(id.into())
}

/// The reply to `initialize` of an agent that can do this.
fn initialized(can: Value) -> Value {
    let info = json!({ "name": "Agent", "version": "1.2.3" });
    let result = json!({ "protocolVersion": 1, "agentCapabilities": can, "agentInfo": info });
    json!({ "id": "engine:initialize", "result": result })
}

fn update(session: &str, update: Value) -> Value {
    let params = json!({ "sessionId": session, "update": update });
    json!({ "method": "session/update", "params": params })
}

fn said(text: &str) -> Value {
    let content = json!({ "type": "text", "text": text });
    json!({ "sessionUpdate": "agent_message_chunk", "content": content })
}

fn asks(rpc_id: Value, kinds: &[&str]) -> Value {
    let options = kinds
        .iter()
        .map(|kind| json!({ "kind": kind, "optionId": format!("{kind}-id") }));
    let params = json!({
        "sessionId": "s",
        "toolCall": { "toolCallId": "call", "name": "shell" },
        "options": options.collect::<Vec<_>>(),
    });
    json!({ "id": rpc_id, "method": "session/request_permission", "params": params })
}

/// A process with the session `s`, to which `a` was written.
fn prompted() -> Run {
    let mut run = start(&request(SessionMode::Fresh), "");
    run.input(message("a", true));
    run.feed(initialized(json!({})));
    run.feed(json!({ "id": "engine:session", "result": { "sessionId": "s" } }));
    run.expect(&["bound", "sending a"]);
    run.written();
    run
}

/// The same, and the agent works on it.
fn working() -> Run {
    let mut run = prompted();
    run.feed(update("s", said("so far")));
    run.expect(&["started a"]);
    run
}

fn ends(reason: &str) -> Value {
    json!({ "id": "a", "result": { "stopReason": reason } })
}

fn failure(run: &Run) -> &str {
    match run.events.last().unwrap() {
        Event::MessageFailed { reason, .. } => reason,
        Event::ExecutionError { detail, .. } => detail.as_deref().unwrap(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn acp_drives_agents_that_differ_by_what_they_say_of_themselves() {
    for (recording, model, effort_id, usage) in [
        (
            "acp/agy-tools.txt",
            "gemini-4-hydrogen",
            "thought_level",
            vec![(19115, 322)],
        ),
        ("acp/grok-tools.txt", "grok-4.7", "reasoning_effort", vec![]),
    ] {
        let mut request = request(SessionMode::Fresh);
        request.model = Some(model.into());
        request.effort = Some("low".into());
        request.system_prompt = Some("Be brief.".into());
        let mut run = start(&request, recording);
        run.input(message("a", true));
        run.until(r#""id": "engine:session""#);
        run.until(r#""id": "engine:setting""#);
        run.until(r#""id": "engine:setting""#);
        run.expect(&["bound", "sending a"]);
        let written = run.written();
        let methods: Vec<_> = written.iter().map(|line| &line["method"]).collect();
        let set = "session/set_config_option";
        let expected = ["initialize", "session/new", set, set, "session/prompt"];
        assert_eq!(methods, expected);
        assert_eq!(written[0]["params"]["clientCapabilities"], json!({}));
        assert_eq!(written[2]["params"]["configId"], "model");
        assert_eq!(written[2]["params"]["value"], model);
        assert_eq!(written[3]["params"]["configId"], effort_id);
        assert_eq!(
            written[4]["params"]["prompt"][0]["text"],
            "Be brief.\n\n---\n\ntext of a"
        );

        // One writes files without asking, the other asks for that too.
        while run.engine.core.execution.is_none() || !run.engine.core.permissions.is_empty() {
            if !run.engine.core.permissions.is_empty() {
                run.answer(true);
                let answer = &run.written()[0]["result"]["outcome"];
                assert_eq!(answer["outcome"], "selected");
                assert!(["allow", "allow-once"].contains(&answer["optionId"].as_str().unwrap()));
            }
            run.until(r#""update""#);
        }
        while run.engine.core.execution.is_some() {
            if !run.engine.core.permissions.is_empty() {
                run.answer(true);
            }
            run.until(r#""jsonrpc""#);
        }
        assert_eq!(run.usage(), usage, "{recording}");
        let tools = run.events.iter().filter_map(|event| match event {
            Event::ToolStart { name, .. } => Some(("starts", name.as_str())),
            Event::ToolEnd { name, is_error, .. } => {
                assert!(!is_error);
                Some(("ends", name.as_str()))
            }
            _ => None,
        });
        let tools: Vec<_> = tools.collect();
        assert_eq!(tools.len(), 6, "{tools:?}");
        assert!(["write_file", "write"].contains(&tools[0].1));
        let reported = |it: &Event| matches!(it, Event::UnknownMessage { .. });
        assert!(!run.events.iter().any(reported), "{:?}", run.events);
        let completed = brief(run.events.last().unwrap()).unwrap();
        assert!(completed.starts_with("completed "), "{completed}");
        assert!(completed.contains("cmd-5"), "{completed}");
    }
}

#[test]
fn acp_execution_that_ends_with_a_refused_permission_is_no_success() {
    let mut run = start(&request(SessionMode::Fresh), "acp/opencode-refused.txt");
    run.input(message("a", true));
    run.until("session/request_permission");
    run.answer(false);
    let answer = run.written().pop().unwrap();
    assert_eq!(answer["id"], 0);
    assert_eq!(
        answer["result"]["outcome"],
        json!({ "outcome": "selected", "optionId": "reject" })
    );
    run.rest();
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "asks write",
        "closed deny",
        "error permission_denied",
    ]);

    // Another agent calls it finished. One that says something after the refusal is.
    for (goes_on, ending) in [(false, "error permission_denied"), (true, "completed done")] {
        let mut run = working();
        run.feed(update(
            "s",
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t" }),
        ));
        run.feed(asks(json!(0), &["allow_once", "reject_once"]));
        run.answer(false);
        if goes_on {
            run.feed(update("s", said("done")));
        }
        run.feed(ends("end_turn"));
        run.expect(&["asks shell", "closed deny", ending]);
    }
}

#[test]
fn acp_answers_and_logs_what_comes_after_the_reply() {
    let mut run = start(&request(SessionMode::Fresh), "acp/opencode-background.txt");
    run.input(message("a", true));
    run.until("session/request_permission");
    run.written();
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "completed STARTED",
        "asks shell",
    ]);
    run.answer(true);
    assert_eq!(run.written()[0]["result"]["outcome"]["optionId"], "once");
    run.rest();
    let thought = "reported session/update/agent_thought_chunk";
    let said = "reported session/update/agent_message_chunk";
    let mut late = briefs(&std::mem::take(&mut run.events));
    late.dedup();
    assert_eq!(late, ["closed allow", thought, said]);
}

#[test]
fn acp_load_throws_away_what_it_repeats() {
    let id = "5e1d09e8-a5c1-4143-9ac5-4bbf23024e18";
    let mut run = start(&request(resume(id)), "");
    run.input(message("a", true));
    run.feed(initialized(json!({ "loadSession": true })));
    let load = run.written().pop().unwrap();
    assert_eq!(load["method"], "session/load");
    assert_eq!(load["params"]["sessionId"], id);

    // This agent also has `session/resume`, but what it repeats for `session/load` was recorded.
    let mut run = start(&request(resume(id)), "acp/agy-load.txt");
    run.input(message("a", true));
    run.rest();
    assert_eq!(run.written()[1]["method"], "session/resume");
    run.expect(&["bound", "sending a"]);
    let streamed = |it: &Event| matches!(it, Event::Stream { .. });
    assert!(!run.events.iter().any(streamed));
}

#[test]
fn acp_resume_is_that_session_or_an_error() {
    let mut run = start(&request(resume("wanted")), "");
    run.input(message("a", true));
    run.feed(initialized(json!({ "loadSession": false })));
    assert_eq!(
        failure(&run),
        "resume_failed: Agent 1.2.3: it can't resume a session"
    );

    let mut run = start(&request(resume("wanted")), "");
    run.input(message("a", true));
    run.feed(initialized(
        json!({ "sessionCapabilities": { "resume": {} } }),
    ));
    run.feed(json!({ "id": "engine:session", "result": { "sessionId": "another" } }));
    assert!(failure(&run).starts_with("resume_failed: "));

    // Most don't name it again. The conversation has its system prompt already.
    let mut asked = request(resume("wanted"));
    asked.system_prompt = Some("Be brief.".into());
    let mut run = start(&asked, "");
    run.input(message("a", true));
    run.feed(initialized(
        json!({ "sessionCapabilities": { "resume": {} } }),
    ));
    run.feed(json!({ "id": "engine:session", "result": {} }));
    let native_id = "wanted".to_owned();
    assert!(run.events.contains(&Event::NativeBound { native_id }));
    let prompt = run.written().pop().unwrap();
    assert_eq!(prompt["params"]["prompt"][0]["text"], "text of a");
}

#[test]
fn acp_of_another_version_is_refused_with_both() {
    let mut run = start(&request(SessionMode::Fresh), "");
    run.input(message("a", true));
    run.feed(json!({ "id": "engine:initialize", "result": { "protocolVersion": 2 } }));
    assert_eq!(
        failure(&run),
        "protocol_changed: the agent: it speaks ACP version 2, and Meridian only version 1"
    );
    run.expect(&["failed a"]);
    // And it takes no other message.
    run.input(message("b", true));
    run.expect(&["failed b"]);
    let methods = run.written();
    assert_eq!(methods.len(), 1, "{methods:?}");
}

#[test]
fn acp_names_the_model_or_effort_that_an_agent_does_not_have() {
    let model = |current: &str| {
        let model = json!({ "id": "m", "category": "model", "currentValue": current });
        json!({ "sessionId": "s", "configOptions": [model] })
    };
    let refusal = |set: Value| {
        let mut asked = request(SessionMode::Fresh);
        asked.model = Some("wanted".into());
        asked.effort = Some("low".into());
        let mut run = start(&asked, "");
        run.input(message("a", true));
        run.feed(initialized(json!({})));
        run.feed(json!({ "id": "engine:session", "result": model("usual") }));
        run.feed(set);
        let sent = |line: &Value| line["method"] == "session/prompt";
        assert!(!run.written().iter().any(sent));
        let failure = failure(&run).to_owned();
        run.expect(&["failed a"]);
        failure
    };
    let error = json!({ "code": -32602, "message": "Invalid params", "data": "unknown model id" });
    for (set, expected) in [
        (
            json!({ "id": "engine:setting", "error": error }),
            r#"setting_refused: Agent 1.2.3: the model "wanted": Invalid params (unknown model id)"#,
        ),
        (
            json!({ "id": "engine:setting", "result": model("usual") }),
            r#"setting_refused: Agent 1.2.3: the model "wanted": it runs on "usual""#,
        ),
        (
            json!({ "id": "engine:setting", "result": model("wanted") }),
            "setting_refused: Agent 1.2.3: it has no setting for the effort",
        ),
        (
            json!({ "id": "engine:setting", "result": {} }),
            "protocol_changed: Agent 1.2.3: no model in the reply that sets it",
        ),
    ] {
        assert_eq!(refusal(set), expected);
    }
}

#[test]
fn acp_only_end_turn_is_a_success() {
    for (reason, expected) in [
        ("end_turn", "completed so far"),
        ("cancelled", "cancelled by itself"),
        ("max_tokens", "error max_tokens"),
        ("max_turn_requests", "error max_turn_requests"),
        ("refusal", "error refusal"),
        ("brand_new", "error protocol_changed"),
    ] {
        let mut run = working();
        run.feed(ends(reason));
        run.expect(&[expected]);
    }
    let mut run = working();
    run.feed(json!({ "id": "a", "result": {} }));
    run.expect(&["error protocol_changed"]);

    let error = json!({ "code": -32603, "message": "Free usage limit reached" });
    let mut run = working();
    run.feed(json!({ "id": "a", "error": error }));
    assert_eq!(failure(&run), "Agent 1.2.3: Free usage limit reached");
    run.expect(&["error agent_error"]);
    // It took the prompt, though nothing showed that it worked on it.
    let mut run = prompted();
    run.feed(json!({ "id": "a", "error": error }));
    assert_eq!(failure(&run), "Agent 1.2.3: Free usage limit reached");
    run.expect(&["started a", "error agent_error"]);
    // Only an error of the request itself says that it didn't.
    let mut run = prompted();
    run.feed(json!({ "id": "a", "error": { "code": -32602, "message": "no such session" } }));
    run.expect(&["failed a"]);
    let mut run = prompted();
    run.feed(ends("end_turn"));
    run.expect(&["started a", "completed "]);
}

#[test]
fn acp_message_it_needs_and_cannot_read_is_no_success() {
    let nameless = json!({ "sessionUpdate": "tool_call" });
    let textless = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text" } });
    for changed in [nameless, textless] {
        let mut run = working();
        run.feed(update("s", changed));
        run.feed(ends("end_turn"));
        run.expect(&["error protocol_changed"]);
    }
    let mut run = working();
    run.feed(json!({ "method": "session/update", "params": { "update": said("lost") } }));
    run.feed(ends("end_turn"));
    run.expect(&[
        "reported session/update/no_session",
        "error protocol_changed",
    ]);

    // The protocol leaves an ID out of the reply to a resume, and not the reply itself.
    for (reply, expected) in [
        (json!({ "result": {} }), &["bound", "sending a"][..]),
        (json!({}), &["failed a"]),
        (json!({ "result": { "sessionId": 7 } }), &["failed a"]),
    ] {
        let mut run = start(&request(resume("s")), "");
        run.input(message("a", true));
        run.feed(initialized(json!({ "loadSession": true })));
        let mut line = json!({ "id": "engine:session" });
        line.as_object_mut()
            .unwrap()
            .extend(reply.as_object().unwrap().clone());
        run.feed(line);
        run.expect(expected);
    }

    let mut run = working();
    run.feed(json!({ "id": 3, "method": "session/request_permission", "params": {} }));
    assert_eq!(run.written()[0]["error"]["code"], -32602);
    run.expect(&["error protocol_changed"]);

    let mut run = working();
    let step = run.engine.stdout_line("Content-Length: 120");
    assert!(step.request_signal_interrupt);
    run.take(step);
    run.expect(&["error protocol_changed"]);
}

#[test]
fn acp_passes_over_what_it_does_not_know_and_answers_every_request() {
    let mut run = prompted();
    // None of these shows that the message was read.
    run.feed(update("s", json!({ "sessionUpdate": "usage_update" })));
    run.feed(update("a-subagent", said("of a subagent")));
    run.feed(json!({ "method": "_vendor/notice", "params": {} }));
    run.feed(update("s", json!({ "sessionUpdate": "brand_new" })));
    run.feed(json!({ "method": "brand/new", "params": {} }));
    run.feed(json!({ "id": 7, "method": "_vendor/ask", "params": {} }));
    run.feed(json!({ "id": null, "error": { "code": -32700, "message": "Parse error" } }));
    let answer = &run.written()[0];
    assert_eq!(
        (&answer["id"], &answer["error"]["code"]),
        (&json!(7), &json!(-32601))
    );
    run.expect(&[
        "reported session/update/brand_new",
        "reported brand/new",
        "reported _vendor/ask",
        "reported unexpected reply",
    ]);
}

#[test]
fn acp_answers_a_permission_only_for_this_once() {
    let always = ["allow_always", "reject_always"];
    let all = ["allow_always", "allow_once", "reject_always", "reject_once"];
    for (kinds, allow, chosen, closed) in [
        (&all[..], true, Some("allow_once-id"), "closed allow"),
        (&all[..], false, Some("reject_once-id"), "closed deny"),
        // What was allowed for once only can't be for good.
        (&always[..], true, None, "closed deny"),
        (&always[..], false, None, "closed deny"),
    ] {
        let mut run = prompted();
        run.feed(asks(json!("1"), kinds));
        run.answer(allow);
        let answer = &run.written()[0];
        assert_eq!(answer["id"], "1");
        let outcome = &answer["result"]["outcome"];
        assert_eq!(outcome["optionId"].as_str(), chosen);
        assert_eq!(outcome["outcome"] == "cancelled", chosen.is_none());
        run.expect(&["started a", "asks shell", closed]);
    }

    let mut run = working();
    run.feed(asks(json!(4), &all));
    run.feed(json!({ "method": "$/cancel_request", "params": { "requestId": 4 } }));
    let answer = &run.written()[0];
    assert_eq!(
        (&answer["id"], &answer["error"]["code"]),
        (&json!(4), &json!(-32800))
    );
    run.expect(&["asks shell", "closed withdrawn"]);
}

#[test]
fn acp_interrupt_waits_for_the_start_and_answers_what_is_asked() {
    let mut run = prompted();
    run.input(interrupt(Some("a")));
    // An agent can lose a cancel that comes right after the prompt.
    assert_eq!(run.written(), [] as [Value; 0]);
    run.feed(asks(json!(0), &["allow_once", "reject_once"]));
    let written = run.written();
    assert_eq!(written[0]["method"], "session/cancel");
    assert!(written[0].get("id").is_none());
    let cancelled = json!({ "outcome": { "outcome": "cancelled" } });
    assert_eq!(
        (&written[1]["id"], &written[1]["result"]),
        (&json!(0), &cancelled)
    );
    run.feed(asks(json!(1), &["allow_once", "reject_once"]));
    assert_eq!(run.written()[0]["result"], cancelled);
    run.input(message("b", true));
    run.feed(ends("cancelled"));
    run.expect(&[
        "started a",
        "asks shell",
        "closed withdrawn",
        "cancelled the-interrupt",
        "sending b",
    ]);
}

#[test]
fn acp_gets_no_second_prompt_while_one_is_open() {
    let mut run = working();
    run.input(message("b", true));
    assert_eq!(run.written(), [] as [Value; 0]);
    run.feed(ends("end_turn"));
    assert_eq!(run.written()[0]["id"], "b");
    run.expect(&["completed so far", "sending b"]);
}

#[test]
fn acp_final_answer_is_the_last_message_alone() {
    let mut run = working();
    let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "c", "title": "shell" });
    run.feed(update("s", call));
    run.feed(update("s", said("the ")));
    run.feed(update("s", said("end")));
    run.feed(ends("end_turn"));
    run.expect(&["completed the end"]);
}

#[test]
fn acp_silence_ends_after_a_limit() {
    let mut run = start(&request(resume("wanted")), "");
    run.input(message("a", true));
    run.tick(0);
    run.tick(120_000);
    run.expect(&["failed a"]);

    let mut run = start(&request(resume("wanted")), "");
    run.input(message("a", true));
    run.feed(initialized(json!({ "loadSession": true })));
    run.tick(0);
    run.tick(120_000);
    assert!(failure(&run).starts_with("protocol_changed: Agent 1.2.3: "));

    // The prompt was written, so it may have been read.
    let mut run = prompted();
    run.tick(0);
    run.tick(599_000);
    run.expect(&[]);
    run.tick(600_000);
    run.expect(&["unknown a"]);

    // One that works may be silent for as long as it likes, until it is interrupted.
    let mut run = working();
    run.tick(0);
    run.tick(9_000_000);
    run.expect(&[]);
    run.input(interrupt(Some("a")));
    run.tick(9_000_000);
    run.tick(9_030_000);
    run.expect(&["error protocol_changed"]);

    let mut run = start(&request(SessionMode::Fresh), "");
    run.input(message("a", true));
    run.exit();
    run.expect(&["withdrawn a", "exited"]);
}

#[test]
fn acp_launch_is_of_the_program_it_names() {
    let mut asked = request(SessionMode::Fresh);
    let refusal = |request: &LaunchRequest| plan_launch(request).unwrap_err().to_string();
    assert_eq!(
        refusal(&asked),
        "acp is spoken by many programs, and the launch names none"
    );
    asked.cli_path = Some("/bin/agent".into());
    asked.cli_version = Some("0.0.1".into());
    asked.account_dir = Some("/accounts/work".into());
    assert_eq!(refusal(&asked), "acp can't take an account directory");
    asked.acp = Some(AcpProgram {
        args: vec!["acp".into()],
        account_variable: Some("AGENT_HOME".into()),
    });
    let plan = plan_launch(&asked).unwrap();
    assert_eq!(plan.program, std::path::Path::new("/bin/agent"));
    assert_eq!(plan.args, ["acp"]);
    assert_eq!(plan.env, [("AGENT_HOME".into(), "/accounts/work".into())]);
    ask_first(&mut asked);
    assert_eq!(
        refusal(&asked),
        "acp can't take a policy that asks the host"
    );
}

#[test]
fn acp_forks_a_session_where_the_agent_can() {
    let asked = request(SessionMode::Fork("parent".into()));
    let opened = |can: Value| {
        let mut run = start(&asked, "");
        run.input(message("a", true));
        run.written();
        run.feed(initialized(json!({ "sessionCapabilities": can })));
        run
    };
    let mut run = opened(json!({ "fork": {} }));
    let written = run.written();
    assert_eq!(written[0]["method"], "session/fork");
    assert_eq!(written[0]["params"]["sessionId"], "parent");
    run.feed(json!({ "id": "engine:session", "result": { "sessionId": "new" } }));
    run.expect(&["bound", "sending a"]);

    // One that names no new session may be going on in the parent.
    let mut run = opened(json!({ "fork": {} }));
    run.feed(json!({ "id": "engine:session", "result": {} }));
    run.expect(&["failed a"]);

    let run = opened(json!({ "resume": {} }));
    assert_eq!(
        failure(&run),
        "fork_failed: Agent 1.2.3: it can't fork a session"
    );
}
