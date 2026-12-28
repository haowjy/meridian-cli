use crate::replay::*;
use meridian_engine::adapter::{
    HarnessKind, LaunchRequest, SandboxPolicy, SessionMode, adapter, plan_launch,
};
use meridian_engine::core::{Engine, Input};
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};
use std::path::PathBuf;

/// With the text that was recorded.
fn says(id: &str, text: &str) -> Input {
    Input::Message {
        id: id.into(),
        text: text.into(),
        may_join: true,
    }
}

fn with_skill(mode: SessionMode, recording: &str) -> Run {
    let mut run = Run::new(HarnessKind::Pi, mode.clone(), false, recording);
    let mut request = LaunchRequest::new(HarnessKind::Pi, mode, "/work".into());
    // Pi says it without the `..`.
    request.skills = vec!["/work/../skills/probe-skill".into()];
    run.engine = Engine::new(adapter(&request), None);
    run.input(Input::Opened);
    run
}

fn state(id: &str) -> Value {
    let data = json!({ "sessionId": id });
    json!({ "type": "response", "id": "engine:state", "success": true, "data": data })
}

fn reply(id: &str, data: Value) -> Value {
    json!({ "type": "response", "id": id, "success": true, "data": data })
}

fn disposition(id: &str, what: &str) -> Value {
    reply(id, json!({ "disposition": what }))
}

fn starts(role: &str, text: &str) -> Value {
    let content = json!([{ "type": "text", "text": text }]);
    json!({ "type": "message_start", "message": { "role": role, "content": content } })
}

fn settled(aborted: bool) -> Value {
    json!({ "type": "agent_settled", "aborted": aborted })
}

fn asks(id: &str, method: &str) -> Value {
    json!({ "type": "extension_ui_request", "id": id, "method": method, "options": ["Allow", "Block"] })
}

/// An open conversation in which nothing runs.
fn open(recording: &str) -> Run {
    let mut run = Run::new(HarnessKind::Pi, SessionMode::Fresh, false, recording);
    run.input(says("m", "text"));
    run.feed(state("s"));
    run
}

/// One whose execution carries `m`.
fn execution() -> Run {
    let mut run = open("");
    run.feed(disposition("m", "started"));
    run.feed(json!({ "type": "agent_start" }));
    run.feed(starts("user", "text"));
    run.expect(&["bound", "sending m", "started m"]);
    run.written();
    run
}

fn types(lines: &[Value]) -> Vec<&str> {
    let types = lines.iter().map(|line| line["type"].as_str().unwrap());
    types.collect()
}

#[test]
fn pi_is_told_what_was_recorded_and_says_what_happened() {
    let recording = "pi/conversation.txt";
    let mut run = with_skill(SessionMode::Fresh, recording);
    let after = "Answer with the word AFTERWARDS alone. Use no tool.";
    run.input(says(
        "allowed",
        "The second code word is WALNUT-7. Run `echo $PI_SESSION_ID` with bash. Answer with its output alone.",
    ));
    run.until("extension_ui_request");
    run.answer(true);
    run.until("agent_settled");
    run.expect(&[
        "bound",
        "sending allowed",
        "started allowed",
        "asks confirm",
        "closed allow",
        "completed 01a2b9b3-9b24-7751-90d2-69c3fbc81948",
    ]);

    run.input(says(
        "refused",
        "Run `echo refused-run` with bash once. If it fails, answer REFUSED.",
    ));
    run.until("extension_ui_request");
    run.answer(false);
    run.until("agent_settled");
    run.expect(&[
        "sending refused",
        "started refused",
        "asks confirm",
        "closed deny",
        "completed REFUSED",
    ]);

    run.input(says("first", "Run `sleep 5` with bash, then answer DONE."));
    run.until("extension_ui_request");
    run.answer(true);
    run.input(says("second", "Also put the word BANANA in your answer."));
    run.until("agent_settled");
    run.expect(&[
        "sending first",
        "started first",
        "asks confirm",
        "closed allow",
        "sending second",
        "joined second",
        "completed DONE BANANA",
    ]);

    run.input(says("long", "Run `sleep 40` with bash, then answer DONE."));
    run.until("extension_ui_request");
    run.answer(true);
    run.input(says("late", after));
    run.until("\"queued\"");
    run.input(interrupt(Some("long")));
    run.until(after);
    run.until("agent_settled");
    // The interrupt isn't over before Pi says so.
    run.expect(&[
        "sending long",
        "started long",
        "asks confirm",
        "closed allow",
        "sending late",
        "refused late",
        "cancelled the-interrupt",
    ]);
    run.until("agent_settled");
    run.expect(&["sending late", "started late", "completed AFTERWARDS"]);

    run.input(says("asks", "Run `echo never-run` with bash."));
    run.until("extension_ui_request");
    run.input(interrupt(Some("asks")));
    run.rest();
    run.expect(&[
        "sending asks",
        "started asks",
        "asks confirm",
        "closed withdrawn",
        "cancelled the-interrupt",
    ]);

    let recorded = include_str!("../fixtures/pi/conversation.txt").lines();
    let recorded = recorded.filter_map(|line| line.strip_prefix("> "));
    let recorded: Vec<Value> = recorded
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(run.written(), recorded);
}

#[test]
fn pi_resumes_and_forks_only_what_was_asked_for() {
    let parent = "01a2b9b3-9b24-7751-90d2-69c3fbc81948";
    let question = "What are both code words? Use no tool. Answer with them alone.";
    for (mode, recording, id, native_id) in [
        (
            SessionMode::Resume(parent.into()),
            "pi/resume.txt",
            "63a56666-137c-4000-8000-000000000002",
            parent,
        ),
        (
            SessionMode::Fork(parent.into()),
            "pi/fork.txt",
            "63a56676-5d2e-4000-8000-000000000004",
            "01a2b9b3-d55f-75fe-899f-7b947b9ef458",
        ),
    ] {
        let mut run = with_skill(mode, recording);
        run.input(says(id, question));
        run.rest();
        let native_id = native_id.to_owned();
        assert!(run.events.contains(&Event::NativeBound { native_id }));
        assert_eq!(run.usage().len(), 1);
        let last = brief(run.events.last().unwrap()).unwrap();
        assert!(
            last.starts_with("completed") && last.contains("WALNUT-7"),
            "{last}"
        );
    }

    for (mode, opened, expected) in [
        (SessionMode::Resume("s".into()), "new", "resume_failed: "),
        (SessionMode::Fork("s".into()), "s", "fork_failed: "),
    ] {
        let mut run = Run::new(HarnessKind::Pi, mode.clone(), false, "");
        run.input(message("a", true));
        run.feed(state(opened));
        failed_as(&run, expected);
        run.expect(&["failed a"]);
        assert_eq!(types(&run.written()), ["get_state"]);

        // Where there is no such session, or one of another directory, Pi just ends, also with 0.
        let mut run = Run::new(HarnessKind::Pi, mode, false, "");
        run.input(message("a", true));
        run.exit();
        failed_as(&run, expected);
        run.expect(&["failed a", "exited"]);
    }

    let mut run = Run::new(HarnessKind::Pi, SessionMode::Fresh, false, "");
    run.input(message("a", true));
    run.exit();
    run.expect(&["withdrawn a", "exited"]);
}

#[track_caller]
fn failed_as(run: &Run, expected: &str) {
    let failed = |event: &Event| matches!(event, Event::MessageFailed { reason, .. } if reason.starts_with(expected));
    assert!(run.events.iter().any(failed), "{:?}", run.events);
}

#[test]
fn pi_that_does_not_open_never_got_the_message() {
    // Pi doesn't read its input while an extension asks at the start.
    let mut run = Run::new(
        HarnessKind::Pi,
        SessionMode::Fresh,
        false,
        "pi/asks-at-start.txt",
    );
    run.input(message("a", true));
    run.rest();
    run.tick(0);
    run.tick(119_999);
    run.expect(&["asks confirm"]);
    run.tick(120_000);
    failed_as(&run, "protocol_changed: ");
    run.expect(&["closed withdrawn", "failed a"]);
    run.input(message("b", true));
    run.expect(&["failed b"]);

    let elsewhere =
        json!({ "source": "skill", "sourceInfo": { "path": "/skills/probe-skill-2/SKILL.md" } });
    let mut run = with_skill(SessionMode::Fresh, "");
    run.input(message("a", true));
    run.feed(state("s"));
    run.feed(reply("engine:commands", json!({ "commands": [elsewhere] })));
    failed_as(&run, "handshake_failed: ");
    run.expect(&["bound", "failed a"]);

    let mut run = Run::new(HarnessKind::Pi, SessionMode::Fresh, false, "");
    run.input(message("a", true));
    run.feed(reply("engine:state", json!({})));
    failed_as(&run, "protocol_changed: ");
}

#[test]
fn pi_is_done_only_after_its_retries_and_what_it_starts_by_itself_is_its_own() {
    let mut run = Run::new(HarnessKind::Pi, SessionMode::Fresh, false, "pi/retries.txt");
    run.input(says("m1", "hello"));
    run.feed(state("s"));
    run.rest();
    run.expect(&["bound", "sending m1", "started m1", "error api_error"]);

    let mut run = open("pi/wakes.txt");
    run.rest();
    run.expect(&[
        "bound",
        "sending m",
        "started m",
        "completed OK",
        "started ",
        "completed WOKE",
    ]);
}

#[test]
fn pi_message_is_settled_whatever_becomes_of_it() {
    // It came just after the execution's end, and begins the next.
    let mut run = execution();
    run.input(message("b", true));
    run.feed(ends("stop", None));
    run.feed(settled(false));
    run.feed(disposition("b", "started"));
    run.feed(starts("user", "text of b"));
    run.expect(&["sending b", "completed answer", "started b"]);

    // It is still in the queue at the end, and is fetched back.
    for (left, expected) in [
        (json!(["text of b"]), ["refused b", "sending b"].as_slice()),
        (json!([]), ["unknown b"].as_slice()),
    ] {
        let mut run = execution();
        run.input(message("b", true));
        run.feed(disposition("b", "queued"));
        run.feed(settled(true));
        run.expect(&["sending b", "cancelled by itself"]);
        assert_eq!(types(&run.written()), ["prompt", "clear_queue"]);
        run.feed(reply(
            "engine:clear",
            json!({ "steering": left, "followUp": [] }),
        ));
        run.expect(expected);
    }

    // Accepted, and the execution ended without it. Accepted, and nothing came.
    for silent in [false, true] {
        let mut run = open("");
        run.feed(disposition("m", "started"));
        if silent {
            run.tick(0);
            run.tick(120_000);
        } else {
            run.feed(settled(true));
        }
        run.expect(&["bound", "sending m", "unknown m"]);
    }

    let refusal = json!({ "type": "response", "id": "m", "success": false, "error": "No API key.\n/home/me" });
    for (answer, expected) in [
        (refusal, "No API key."),
        (
            disposition("m", "handled"),
            "an extension took it, and no execution follows",
        ),
    ] {
        let mut run = open("");
        run.feed(answer);
        failed_as(&run, expected);
        run.expect(&["bound", "sending m", "failed m"]);
    }

    let mut run = open("");
    run.feed(disposition("m", "brand_new"));
    run.expect(&["bound", "sending m", "unknown m"]);

    // A message of an extension's isn't ours.
    let mut run = execution();
    run.input(message("b", true));
    run.feed(starts("user", "an extension's"));
    run.expect(&["sending b"]);
}

#[test]
fn pi_interrupt_waits_for_the_message_before_it_and_never_hangs() {
    let mut run = execution();
    run.input(message("b", true));
    run.feed(asks("q", "confirm"));
    run.input(interrupt(Some("m")));
    // The question may be what holds the message up.
    assert_eq!(types(&run.written()), ["prompt", "extension_ui_response"]);
    run.feed(disposition("b", "queued"));
    let written = run.written();
    assert_eq!(types(&written), ["clear_queue", "abort"]);
    run.feed(asks("r", "select"));
    let answer = json!({ "type": "extension_ui_response", "id": "r", "cancelled": true });
    assert_eq!(run.written(), [answer]);
    run.events.clear();
    run.feed(reply(
        "engine:clear",
        json!({ "steering": ["text of b"], "followUp": [] }),
    ));
    run.feed(settled(true));
    // Pi would lose it before `abort` is answered.
    run.expect(&["refused b", "cancelled the-interrupt"]);
    assert_eq!(run.written(), Vec::<Value>::new());
    run.feed(reply("engine:abort", Value::Null));
    assert_eq!(run.written()[0]["id"], "b");

    let mut run = execution();
    run.input(interrupt(Some("m")));
    run.tick(0);
    run.tick(29_999);
    run.expect(&[]);
    let step = run.engine.tick(30_000);
    assert!(step.request_signal_interrupt);
    assert_eq!(briefs(&step.events), ["error protocol_changed"]);
}

/// Pi says that it began on the message before it answers to it.
#[test]
fn pi_interrupt_waits_for_a_reply_that_comes_late() {
    let mut run = execution();
    run.input(message("b", true));
    run.input(interrupt(Some("m")));
    run.feed(starts("user", "text of b"));
    run.expect(&["sending b", "joined b"]);
    assert_eq!(types(&run.written()), ["prompt"]);
    run.feed(disposition("b", "queued"));
    assert_eq!(types(&run.written()), ["clear_queue", "abort"]);
    run.feed(reply(
        "engine:clear",
        json!({ "steering": [], "followUp": [] }),
    ));
    run.feed(settled(true));
    run.expect(&["cancelled the-interrupt"]);

    // Without it nothing more is written, and the interrupt still ends.
    let mut run = execution();
    run.input(message("b", true));
    run.feed(starts("user", "text of b"));
    run.input(message("c", true));
    assert_eq!(types(&run.written()), ["prompt"]);
    run.input(interrupt(Some("m")));
    run.tick(0);
    run.tick(30_000);
    run.expect(&[
        "sending b",
        "joined b",
        "error protocol_changed",
        "failed c",
    ]);
}

fn ends(stop_reason: &str, error: Option<&str>) -> Value {
    let content = json!([
        { "type": "thinking", "thinking": "hm" },
        { "type": "text", "text": "answer" },
    ]);
    let message = json!({
        "role": "assistant",
        "content": content,
        "stopReason": stop_reason,
        "errorMessage": error,
    });
    json!({ "type": "message_end", "message": message })
}

#[test]
fn pi_ends_an_execution_as_what_it_says() {
    let quota = r#"429: {"message":"You exceeded your current quota","code":"insufficient_quota"}"#;
    for (stop_reason, error, expected) in [
        ("stop", None, "completed answer"),
        ("length", None, "error length"),
        ("toolUse", None, "error toolUse"),
        ("brand_new", None, "error protocol_changed"),
        ("error", Some(quota), "error out_of_quota"),
        ("error", Some("402 Payment Required"), "error out_of_quota"),
        ("error", Some("401: no"), "error api_error"),
    ] {
        let mut run = execution();
        run.feed(ends(stop_reason, error));
        run.feed(settled(false));
        run.expect(&[expected]);
    }

    let mut run = execution();
    run.feed(settled(false));
    run.feed(json!({ "type": "agent_settled" }));
    run.expect(&["error protocol_changed"]);

    let mut run = execution();
    run.feed(ends("stop", None));
    run.feed(json!({ "type": "agent_settled" }));
    run.expect(&["error protocol_changed"]);

    let mut run = execution();
    let mut wordless = ends("stop", None);
    wordless["message"]["content"][1] = json!({ "type": "text", "words": "answer" });
    run.feed(wordless);
    run.feed(settled(false));
    run.expect(&["error protocol_changed"]);

    let mut run = execution();
    let named = "429: limit for org-Ab12 (me@example.org), key sk-proj-1*2. Later";
    run.feed(ends("error", Some(named)));
    run.feed(settled(false));
    let Some(Event::ExecutionError { detail, .. }) = run.events.last() else {
        panic!("{:?}", run.events);
    };
    let left = "429: limit for org-Ab12 ([left out]), key [left out] Later";
    assert_eq!(detail.as_deref(), Some(left));
}

#[test]
fn pi_gets_an_answer_to_every_question() {
    let mut run = execution();
    for (method, allow, words, answer, decision) in [
        (
            "confirm",
            true,
            None,
            json!({ "confirmed": true }),
            "closed allow",
        ),
        (
            "confirm",
            false,
            None,
            json!({ "confirmed": false }),
            "closed deny",
        ),
        (
            "select",
            true,
            Some("Allow"),
            json!({ "value": "Allow" }),
            "closed allow",
        ),
        // Which choice would be a yes is only known to the extension.
        (
            "select",
            true,
            None,
            json!({ "cancelled": true }),
            "closed deny",
        ),
        (
            "select",
            true,
            Some("Else"),
            json!({ "cancelled": true }),
            "closed deny",
        ),
        (
            "select",
            false,
            Some("Allow"),
            json!({ "cancelled": true }),
            "closed deny",
        ),
        (
            "input",
            true,
            Some("Ada"),
            json!({ "value": "Ada" }),
            "closed allow",
        ),
        (
            "editor",
            false,
            None,
            json!({ "cancelled": true }),
            "closed deny",
        ),
    ] {
        let mut asked = asks("q", method);
        if method != "select" {
            asked.as_object_mut().unwrap().remove("options");
        }
        run.feed(asked);
        let (id, message) = ("q".into(), words.map(str::to_owned));
        run.input(Input::Answer { id, allow, message });
        let mut line = json!({ "type": "extension_ui_response", "id": "q" });
        let fields = line.as_object_mut().unwrap();
        fields.extend(answer.as_object().unwrap().clone());
        assert_eq!(run.written(), [line]);
        run.expect(&[&format!("asks {method}"), decision]);
    }

    run.feed(asks("n", "notify"));
    assert_eq!(run.written(), Vec::<Value>::new());
    run.feed(asks("new", "brand_new"));
    assert_eq!(run.written()[0]["cancelled"], true);
    run.expect(&["reported brand_new"]);
    run.feed(asks("open", "confirm"));
    run.feed(ends("stop", None));
    run.feed(settled(false));
    assert_eq!(run.written()[0]["cancelled"], true);
    run.expect(&["asks confirm", "closed withdrawn", "completed answer"]);

    // Pi gave up waiting, and doesn't say so.
    let mut run = open("pi/ask-timeout.txt");
    run.until("extension_ui_request");
    run.tick(0);
    run.tick(2_999);
    run.expect(&["bound", "sending m", "started m", "asks confirm"]);
    run.tick(3_000);
    run.expect(&["closed withdrawn"]);

    // A message may wait for a question of an extension's, and a person takes their time.
    let mut run = open("");
    run.feed(asks("q", "confirm"));
    run.tick(0);
    run.tick(1_000_000);
    run.expect(&["bound", "sending m", "asks confirm"]);
    run.answer(true);
    run.tick(1_000_001);
    run.tick(1_120_001);
    run.expect(&["closed allow", "unknown m"]);
}

#[test]
fn pi_messages_that_are_new_are_reported_and_passed_over() {
    let mut run = execution();
    run.feed(json!({ "type": "brand_new" }));
    let update = json!({ "type": "brand_new_delta" });
    run.feed(json!({ "type": "message_update", "assistantMessageEvent": update }));
    run.feed(json!({ "type": "extension_error", "error": "boom" }));
    let unread = "Failed to parse command";
    run.feed(json!({ "type": "response", "command": "parse", "success": false, "error": unread }));
    run.feed(ends("stop", None));
    run.feed(settled(false));
    run.expect(&[
        "reported brand_new",
        "reported brand_new_delta",
        "reported extension_error",
        "reported response",
        "completed answer",
    ]);

    let mut run = execution();
    run.feed(json!({ "type": "message_start", "message": {} }));
    run.expect(&["error protocol_changed"]);
}

#[test]
fn pi_compaction_is_counted_and_may_take_long() {
    let mut run = open("");
    run.tick(0);
    run.feed(json!({ "type": "compaction_start", "reason": "threshold" }));
    run.tick(1);
    run.tick(600_000);
    run.feed(json!({ "type": "compaction_end", "reason": "threshold" }));
    run.feed(disposition("m", "started"));
    run.feed(starts("user", "text"));
    let usage = json!({ "input": 60, "output": 7, "cacheRead": 40, "cacheWrite": 0 });
    run.feed(json!({ "type": "compaction_start", "reason": "overflow" }));
    assert_eq!(phase(&run), Some("compacting"));
    run.feed(json!({ "type": "compaction_end", "result": { "usage": usage } }));
    assert_eq!(phase(&run), Some("generating"));
    assert_eq!(run.usage(), [(60, 7)]);
}

fn phase(run: &Run) -> Option<&str> {
    run.events.iter().rev().find_map(|event| match event {
        Event::Phase { phase } => Some(phase.as_str()),
        _ => None,
    })
}

#[test]
fn pi_launch_says_all_that_pi_would_not_miss() {
    let native = "2b1c8a90-5f0e-4c1d-9a77-0d5a3f1e6b42";
    let mode = SessionMode::Resume(native.into());
    let mut request = LaunchRequest::new(HarnessKind::Pi, mode, "/work".into());
    request.model = Some("deepseek/deepseek-flash".into());
    request.effort = Some("low".into());
    request.account_dir = Some("/accounts/work".into());
    request.system_prompt = Some("Be brief.".into());
    request.system_prompt_file = Some("/prompt.md".into());
    request.skills = vec!["/a/skill".into()];
    request.extensions = vec!["/a/gate.ts".into()];
    request.sandbox = Some(SandboxPolicy::read_and_ask());
    let line = |request: &LaunchRequest| {
        let args = plan_launch(request).unwrap().args;
        let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        args.join(" ")
    };
    let args = line(&request);
    assert_eq!(
        args,
        format!("--mode rpc --no-extensions --no-skills --session {native} ")
            + "--model deepseek/deepseek-flash --thinking low --append-system-prompt /prompt.md --skill /a/skill --extension /a/gate.ts"
    );
    let account = [("PI_CODING_AGENT_DIR".into(), "/accounts/work".into())];
    assert_eq!(plan_launch(&request).unwrap().env, account);
    request.mode = SessionMode::Fork(native.into());
    assert_eq!(line(&request), args.replace("--session", "--fork"));
    let fresh = LaunchRequest::new(HarnessKind::Pi, SessionMode::Fresh, "/work".into());
    assert_eq!(line(&fresh), "--mode rpc --no-extensions");

    let refusal = |change: &dyn Fn(&mut LaunchRequest)| {
        let mut request = request.clone();
        change(&mut request);
        plan_launch(&request).unwrap_err().to_string()
    };
    assert_eq!(
        refusal(&|it| it.effort = Some("huge".into())),
        "pi can't take an effort other than off, minimal, low, medium, high, xhigh or max"
    );
    assert_eq!(
        refusal(&|it| it.system_prompt = None),
        "pi can't take a system prompt file that wasn't read before the launch"
    );
    assert_eq!(
        refusal(&|it| it.extensions = Vec::<PathBuf>::new()),
        "pi can't take a policy that asks the host, without an extension that asks"
    );
}
