use crate::replay::*;
use meridian_engine::adapter::{
    Approvals, HarnessKind, LaunchRequest, SandboxPolicy, SessionMode, System, plan_launch,
};
use meridian_engine::core::{Engine, Input};
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};
use std::path::Path;

fn agy(recording: &str) -> Run {
    Run::new(HarnessKind::Agy, SessionMode::Fresh, false, recording)
}

fn init() -> Value {
    json!({ "event": "init", "conversation_id": "native", "init": {} })
}

fn step(kind: &str, state: &str) -> Value {
    let step = json!({ "conversation_id": "native", "step_index": 1, "step_type": kind,
        "state": state });
    json!({ "event": "step_update", "step_update": step })
}

fn result(changes: Value) -> Value {
    let mut result = json!({ "conversation_id": "native", "status": "SUCCESS", "response": "ok" });
    let changes = changes.as_object().unwrap().clone();
    result.as_object_mut().unwrap().extend(changes);
    json!({ "event": "result", "result": result })
}

/// In the middle of an execution that carries `a`.
fn agy_execution() -> Run {
    let mut run = agy("");
    run.feed(init());
    run.input(message("a", true));
    run.feed(step("user_input", "DONE"));
    run.expect(&["bound", "sending a", "started a"]);
    run.written();
    run
}

#[test]
fn agy_is_launched_so_that_it_alone_writes_and_reads_no_commands() {
    let mode = SessionMode::Resume("native".into());
    let mut request = LaunchRequest::new(HarnessKind::Agy, mode, "/work".into());
    request.model = Some("gemini-4-hydrogen-low".into());
    ask_first(&mut request);
    request.cli_version = Some("1.6.5".into());
    let plan = plan_launch(&request).unwrap();
    let args: Vec<_> = plan.args.iter().map(|arg| arg.to_str().unwrap()).collect();
    assert_eq!(args[..2], ["-p", ""]);
    assert_eq!(
        args[2..].join(" "),
        "--input-format stream-json --output-format stream-json --no-server \
         --disable-slash-commands --conversation native --model gemini-4-hydrogen-low \
         --settings {\"toolPermission\":\"strict\"}"
    );
    request.account_dir = Some("/accounts/work".into());
    let refusal = plan_launch(&request).unwrap_err().to_string();
    assert_eq!(refusal, "agy can't take an account directory");

    // What makes a fork is given nothing that is for the one that goes on with it. What holds is said of that one.
    request.account_dir = None;
    request
        .extra_env
        .push(("BASH_ENV".into(), "/work/env".into()));
    for system in [System::Linux, System::MacOs, System::Windows] {
        request.system = system;
        request.mode = SessionMode::Resume("native".into());
        let goes_on = plan_launch(&request).unwrap();
        request.mode = SessionMode::Fork("native".into());
        let plan = plan_launch(&request).unwrap();
        assert!(plan.enforcement.is_some());
        assert_eq!(plan.enforcement, goes_on.enforcement);
        assert_eq!(plan.env_remove, goes_on.env_remove);
        assert_eq!(plan.program, Path::new("agy"));
        assert_eq!(plan.args, ["acp"]);
        assert_eq!(plan.env, [("_MERIDIAN_AGY_RUNNER".into(), "1".into())]);
    }
}

#[test]
fn agy_forks_through_its_server_without_a_message() {
    let parent = "ad525944-67df-48e6-9a0e-74ac34a853d5";
    let mode = SessionMode::Fork(parent.into());
    let mut request = LaunchRequest::new(HarnessKind::Agy, mode, "/work".into());
    ask_first(&mut request);
    let mut engine = Engine::new(&request, None);
    let mut written = engine.open_conversation().lines_to_write;
    let mut events = Vec::new();
    for line in lines("agy/fork-acp.txt") {
        if let Some(line) = line.strip_prefix("< ") {
            let step = engine.stdout_line(line);
            written.extend(step.lines_to_write);
            events.extend(step.events);
        }
    }
    let native_id = "c9b99a22-7860-47f7-97cc-140aee00fc9a".into();
    assert_eq!(events, [Event::NativeBound { native_id }]);
    let fork: Value = serde_json::from_str(&written[1]).unwrap();
    assert_eq!(fork["method"], "session/fork");
    assert_eq!(fork["params"]["sessionId"], parent);

    // Nobody is there to be asked meanwhile, also under a policy that asks.
    let options = json!([{ "optionId": "yes", "name": "Yes", "kind": "allow_once" },
        { "optionId": "no", "name": "No", "kind": "reject_once" }]);
    let params = json!({ "sessionId": "c9b99a22-7860-47f7-97cc-140aee00fc9a",
        "toolCall": { "toolCallId": "1", "title": "write" }, "options": options });
    let asked = json!({ "jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
        "params": params });
    let step = engine.stdout_line(&asked.to_string());
    let answer: Value = serde_json::from_str(&step.lines_to_write[0]).unwrap();
    assert_eq!(answer["result"]["outcome"]["optionId"], "no");
    assert!(
        !step
            .events
            .iter()
            .any(|it| matches!(it, Event::PermissionOpened { .. }))
    );
}

#[test]
fn agy_answers_with_a_tool_and_takes_the_next_message_after() {
    let mut run = agy("agy/reply-tool.txt");
    run.input(message("a", true));
    assert_eq!(run.written(), [] as [Value; 0]);
    run.until("\"ACTIVE\"");
    let content = json!({ "role": "user", "content": "text of a" });
    let line = json!({ "event": "user", "message": content });
    assert_eq!(run.written(), [line]);
    // It can't join, so it waits for the end.
    run.input(message("b", true));
    assert_eq!(run.written(), [] as [Value; 0]);
    run.rest();
    assert_eq!(run.usage(), [(12309, 80), (2328, 22), (2148, 8)]);
    let tools: Vec<_> = run
        .events
        .iter()
        .filter(|event| matches!(event, Event::ToolStart { .. } | Event::ToolEnd { .. }))
        .cloned()
        .collect();
    let (id, name) = ("2".to_owned(), "run_command".to_owned());
    let start = Event::ToolStart {
        id: id.clone(),
        name: name.clone(),
    };
    let is_error = false;
    assert_eq!(tools, [start, Event::ToolEnd { id, name, is_error }]);
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "completed hi-from-tool\n",
        "sending b",
        "started b",
        "completed two\n",
    ]);
}

#[test]
fn agy_background_work_is_inside_the_execution() {
    let mut run = agy("agy/background-subagent.txt");
    run.input(message("a", true));
    run.until("\"result\"");
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "completed started\nThe subagent has finished and reported: `SUBDONE`.\n",
    ]);
}

#[test]
fn agy_resumes_and_counts_only_its_own_calls() {
    let id = "2adbdcc2-bb41-4fb6-8fbb-56cbdf53987a";
    let mode = SessionMode::Resume(id.into());
    let mut run = Run::new(HarnessKind::Agy, mode, false, "agy/resume.txt");
    run.input(message("a", true));
    run.rest();
    assert_eq!(run.usage(), [(2452, 23)]);
    run.expect(&["bound", "sending a", "started a", "completed ZEBRA-41\n"]);

    let mode = SessionMode::Resume("another".into());
    let mut run = Run::new(HarnessKind::Agy, mode, false, "agy/resume.txt");
    run.input(message("a", true));
    run.rest();
    assert_eq!(run.written(), [] as [Value; 0]);
    run.expect(&["failed a"]);
}

#[test]
fn agy_gets_the_system_prompt_from_a_directory_and_not_in_a_message() {
    let planned = |mode: SessionMode, prompt: Option<String>| {
        let mut request = LaunchRequest::new(HarnessKind::Agy, mode, "/work".into());
        request.system_prompt = prompt;
        request.own_dir = Some("/own".into());
        let plan = plan_launch(&request).unwrap();
        let is_named = plan.args.ends_with(&["--add-dir".into(), "/own".into()]);
        let own = plan.own_files.unwrap();
        assert_eq!(own.directory, Path::new("/own"));
        (request, is_named, own.files)
    };
    for mode in [SessionMode::Fresh, SessionMode::Resume("native".into())] {
        let (request, is_named, files) = planned(mode.clone(), Some("Be brief.".into()));
        assert!(is_named);
        let rule = "---\ntrigger: always_on\n---\nBe brief.".to_owned();
        assert_eq!(files, [(".agents/rules/1.md".into(), rule)]);
        let mut engine = Engine::new(&request, None);
        engine.input(Input::Opened);
        engine.stdout_line(&init().to_string());
        let step = engine.input(message("a", true));
        let line: Value = serde_json::from_str(&step.lines_to_write[0]).unwrap();
        assert_eq!(line["message"]["content"], "text of a");
        // What an earlier launch left is gone, and nothing leads there.
        let (_, is_named, files) = planned(mode, None);
        assert!(!is_named && files.is_empty());
    }

    // Too much for the room that the person's own rules leave.
    let long: String = (1..=2_000).map(|at| format!("line {at} of é\n")).collect();
    let (_, _, files) = planned(SessionMode::Fresh, Some(long.clone() + "Works in /tree"));
    let [whole, first, last] = &files[..] else {
        panic!("{} files", files.len());
    };
    assert_eq!(whole.1, long.clone() + "Works in /tree");
    assert!(first.1.len() <= 24_000 && first.1.contains("\nline 1 of é\n"));
    assert!(last.1.len() <= 5_000 && last.1.ends_with("\nline 2000 of é\nWorks in /tree"));
    let kept = first.1.lines().last().unwrap();
    let kept: usize = kept.split(' ').nth(1).unwrap().parse().unwrap();
    let next = last.1.lines().nth(5).unwrap();
    let next: usize = next.split(' ').nth(1).unwrap().parse().unwrap();
    let left_out = format!("[Lines {} to {} of these", kept + 1, next - 1);
    assert!(last.1.contains(&left_out), "{left_out}: {}", last.1);
    assert!(
        last.1
            .contains(Path::new("/own").join("whole.md").to_str().unwrap())
    );

    // Under a policy it lies where the agent can read it, and else both are told that it is nowhere.
    let (mut request, ..) = planned(SessionMode::Fresh, Some(long));
    request.system = System::Linux;
    request.sandbox = Some(SandboxPolicy {
        approvals: Approvals::Deny,
        ..SandboxPolicy::read_and_ask()
    });
    request.ledger = std::env::temp_dir().join("ledger");
    let place = match cfg!(windows) {
        true => "C:\\t",
        false => "/t",
    };
    for (temp_dir, is_there) in [(Some(place.into()), true), (None, false)] {
        request.temp_dir = temp_dir;
        let plan = plan_launch(&request).unwrap();
        let files = plan.own_files.unwrap().files;
        let whole = Path::new(place).join("whole.md");
        assert_eq!(files.iter().any(|(path, _)| *path == whole), is_there);
        assert_eq!(files.len(), 2 + usize::from(is_there));
        let last = &files.last().unwrap().1;
        assert_eq!(last.contains("are left out"), !is_there, "{last}");
        let notes = plan.enforcement.unwrap().notes;
        assert_eq!(notes.is_empty(), is_there, "{notes:?}");
    }

    let mut request = LaunchRequest::new(HarnessKind::Agy, SessionMode::Fresh, "/work".into());
    request.system_prompt = Some("Be brief.".into());
    assert!(plan_launch(&request).is_err());
}

#[test]
fn agy_interrupt_is_a_signal_and_what_comes_after_it_is_never_written() {
    let mut run = agy("agy/interrupt-tool.txt");
    run.input(message("a", true));
    run.until("\"tool\"");
    run.written();
    let step = run.engine.input(interrupt(Some("a")));
    assert!(step.request_signal_interrupt);
    run.rest();
    run.input(message("b", true));
    assert_eq!(run.written(), [] as [Value; 0]);
    run.exit();
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "cancelled the-interrupt",
        "withdrawn b",
        "exited",
    ]);

    // Its result was on the way, or its end leaves none, as on Windows.
    for (last, ending) in [
        (Some(result(json!({}))), "completed ok"),
        (None, "cancelled the-interrupt"),
    ] {
        let mut run = agy_execution();
        run.input(interrupt(Some("a")));
        run.input(message("b", true));
        if let Some(line) = last {
            run.feed(line);
        }
        run.exit();
        assert_eq!(run.written(), [] as [Value; 0]);
        let events = briefs(&run.events);
        assert!(events.contains(&ending.to_owned()), "{events:?}");
        assert!(!events.contains(&"unknown b".to_owned()), "{events:?}");
    }
}

#[test]
fn agy_exits_after_a_failure_and_never_gets_what_came_since() {
    let mut run = agy("agy/model-failure.txt");
    run.input(message("a", true));
    run.input(message("b", true));
    run.rest();
    run.written();
    run.input(message("c", true));
    assert_eq!(run.written(), [] as [Value; 0]);
    run.exit();
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "completed ok.\n",
        "sending b",
        "started b",
        "error error",
        "withdrawn c",
        "exited",
    ]);
}

#[test]
fn agy_second_result_ends_no_execution() {
    let mut run = agy("agy/broken-line.txt");
    run.input(message("a", true));
    run.input(message("b", true));
    run.rest();
    run.exit();
    // It was written before the second result came, so it may have been read.
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "completed alpha\n",
        "sending b",
        "reported result/no_execution",
        "unknown b",
        "exited",
    ]);
}

#[test]
fn agy_denies_and_repeats_it_in_every_later_result() {
    let mut run = agy("agy/denied.txt");
    for id in ["a", "b", "c", "d"] {
        run.input(message(id, true));
        run.until("\"result\"");
    }
    let endings: Vec<_> = briefs(&run.events)
        .into_iter()
        .filter(|event| event.starts_with("completed") || event.starts_with("error"))
        .collect();
    let denied = "error permission_denied";
    let expected = [denied, "completed one.\n", denied, "completed two.\n"];
    assert_eq!(endings, expected);
}

#[test]
fn agy_results_end_an_execution_as_what_they_say() {
    let mut run = agy("agy/print-timeout.txt");
    run.input(message("a", true));
    run.rest();
    assert_eq!(briefs(&run.events).last().unwrap(), "error print_timeout");

    let quota = "Individual quota reached. Resets in 3h.";
    for (changes, expected) in [
        (json!({ "status": "PARTIAL" }), "error protocol_changed"),
        (json!({ "status": null }), "error protocol_changed"),
        (json!({ "response": null }), "error protocol_changed"),
        (json!({ "finished_reason": "novel" }), "error novel"),
        // Of another kind than before isn't the same as absent.
        (json!({ "finished_reason": {} }), "error protocol_changed"),
        (json!({ "denied_actions": {} }), "error protocol_changed"),
        (
            json!({ "finished_reason": null, "denied_actions": null }),
            "completed ok",
        ),
        (
            json!({ "status": "ERROR", "error": quota, "finished_reason": "error" }),
            "error out_of_quota",
        ),
        (
            json!({ "status": "ERROR", "finished_reason": "interrupted" }),
            "cancelled by itself",
        ),
    ] {
        let mut run = agy_execution();
        run.feed(result(changes));
        run.expect(&[expected]);
    }
}

#[test]
fn agy_lines_that_are_not_known_are_reported_and_those_that_changed_end_it() {
    let mut run = agy_execution();
    run.feed(json!({ "event": "novelty", "email": "someone@example.com" }));
    run.feed(json!({ "type": "no_event" }));
    run.feed(step("novel_step", "DONE"));
    let mut others = result(json!({}));
    others["result"]["conversation_id"] = json!("a-subagent");
    run.feed(others);
    assert!(!format!("{:?}", run.events).contains("example.com"));
    run.feed(result(json!({})));
    run.expect(&[
        "reported novelty",
        "reported untyped",
        "reported step_update/novel_step",
        "reported result/another_conversation",
        "completed ok",
    ]);

    let mut run = agy_execution();
    run.feed(json!({ "event": "step_update", "step_update": { "step_index": 4 } }));
    run.expect(&["error protocol_changed"]);

    // It would wait for an answer, and none is known that it reads.
    let mut run = agy_execution();
    run.feed(json!({ "event": "control_request", "request_id": "1" }));
    run.expect(&["reported control_request", "error protocol_changed"]);

    let mut run = agy("");
    run.input(message("a", true));
    run.feed(json!({ "event": "init", "init": {} }));
    run.expect(&["failed a"]);
}

#[test]
fn agy_silent_at_any_point_is_given_up() {
    let give_up = |run: &mut Run| {
        run.tick(0);
        let step = run.engine.tick(120_000);
        assert!(step.request_signal_interrupt);
        run.take(step);
    };
    let mut run = agy("");
    run.input(message("a", true));
    give_up(&mut run);
    run.expect(&["failed a"]);

    let mut run = agy("");
    run.feed(init());
    run.input(message("a", true));
    give_up(&mut run);
    run.input(message("b", true));
    run.expect(&["bound", "sending a", "unknown a", "failed b"]);

    let mut run = agy_execution();
    run.input(interrupt(Some("a")));
    give_up(&mut run);
    run.expect(&["error protocol_changed"]);

    let mut run = agy_execution();
    run.feed(result(json!({ "status": "ERROR" })));
    run.input(message("b", true));
    give_up(&mut run);
    run.expect(&["error error", "failed b"]);

    // An execution may be silent for as long as its tool runs.
    let mut run = agy_execution();
    run.tick(0);
    run.tick(10_000_000);
    run.expect(&[]);
}
