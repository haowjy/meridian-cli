//! The engine without a CLI: its core by itself, and with each adapter over recorded and made-up lines.

use meridian_engine::adapter::{
    HarnessKind, LaunchRequest, SessionMode, adapter, capabilities, plan_launch,
};
use meridian_engine::core::{
    Action, CoreStep, Engine, EngineCore, EngineStep, Input, MessageState, ProcessState,
};
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};
use std::path::Path;

fn message(id: &str, may_join: bool) -> Input {
    Input::Message {
        id: id.into(),
        text: format!("text of {id}"),
        may_join,
    }
}

fn stop(target: Option<&str>) -> Input {
    Input::Stop {
        stop_id: "the-stop".into(),
        target_message_id: target.map(str::to_owned),
    }
}

/// One short line for an event, and none for those that only show progress.
fn brief(event: &Event) -> Option<String> {
    let ids = |ids: &[String]| ids.join("+");
    Some(match event {
        Event::Phase { .. } | Event::Stream { .. } | Event::ResponseCompleted { .. } => {
            return None;
        }
        Event::ToolStart { .. } | Event::ToolEnd { .. } => return None,
        Event::NativeBound { .. } => "bound".into(),
        Event::TurnStarted { message_ids } => format!("started {}", ids(message_ids)),
        Event::TurnJoined { message_ids } => format!("joined {}", ids(message_ids)),
        Event::MessageSending { id } => format!("sending {id}"),
        Event::MessageRefused { id } => format!("refused {id}"),
        Event::MessageFailed { id, .. } => format!("failed {id}"),
        Event::MessageUnknown { id } => format!("unknown {id}"),
        Event::MessageWithdrawn { id } => format!("withdrawn {id}"),
        Event::PermissionOpened { tool, .. } => format!("asks {tool}"),
        Event::PermissionClosed { decision, .. } => format!("closed {decision}"),
        Event::NativeWorkChanged { running } => format!("native work {running}"),
        Event::TurnCompleted { text } => format!("completed {text}"),
        Event::TurnCancelled { stop_id, .. } => {
            format!("cancelled {}", stop_id.as_deref().unwrap_or("by itself"))
        }
        Event::TurnError { reason, .. } => format!("error {reason}"),
        Event::HarnessExited { .. } => "exited".into(),
        Event::UnknownMessage { kind, .. } => format!("reported {kind}"),
    })
}

fn briefs(events: &[Event]) -> Vec<String> {
    events.iter().filter_map(brief).collect()
}

// ---- The core by itself ----

fn open_core() -> EngineCore {
    let mut core = EngineCore::new(true, None);
    core.step(Input::Opened);
    core
}

fn started(ids: &[&str]) -> Input {
    let message_ids = ids.iter().map(|id| id.to_string()).collect();
    Input::Events(vec![Event::TurnStarted { message_ids }])
}

fn completed() -> Input {
    let text = "answer".into();
    Input::Events(vec![Event::TurnCompleted { text }])
}

fn sent(step: &CoreStep) -> Option<(&str, bool)> {
    step.actions.iter().find_map(|action| match action {
        Action::Send {
            id, join_active, ..
        } => Some((id.as_str(), *join_active)),
        _ => None,
    })
}

fn state(core: &EngineCore, id: &str) -> MessageState {
    core.message(id).unwrap().state
}

#[test]
fn stopping_a_waiting_message_leaves_the_next_to_run() {
    let mut core = open_core();
    assert_eq!(sent(&core.step(message("a", true))), Some(("a", false)));
    core.step(started(&["a"]));
    let stopped = core.step(stop(Some("a")));
    assert_eq!(stopped.actions, [Action::Stop]);
    // Neither goes into a turn that is being stopped.
    assert_eq!(sent(&core.step(message("b", true))), None);
    assert_eq!(sent(&core.step(message("c", true))), None);
    let withdrawn = core.step(stop(Some("b")));
    assert_eq!(briefs(&withdrawn.events), ["withdrawn b"]);
    let ended = core.step(Input::Events(vec![Event::TurnCancelled {
        stop_id: None,
        text: String::new(),
    }]));
    assert_eq!(briefs(&ended.events), ["cancelled the-stop", "sending c"]);
    assert_eq!(sent(&ended), Some(("c", false)));
}

#[test]
fn a_message_that_may_not_join_waits_and_can_be_overtaken() {
    let mut core = open_core();
    core.step(started(&[]));
    assert_eq!(sent(&core.step(message("alone", false))), None);
    assert_eq!(
        sent(&core.step(message("late", true))),
        Some(("late", true))
    );
    core.step(Input::Events(vec![Event::TurnJoined {
        message_ids: vec!["late".into()],
    }]));
    assert_eq!(state(&core, "alone"), MessageState::Waiting);
    assert_eq!(sent(&core.step(completed())), Some(("alone", false)));
    core.step(started(&["alone"]));
    // Once it runs, one that may join its turn does.
    assert_eq!(
        sent(&core.step(message("more", true))),
        Some(("more", true))
    );
}

#[test]
fn a_stop_while_sending_takes_effect_when_the_turn_starts() {
    let mut core = open_core();
    core.step(message("a", true));
    assert_eq!(core.step(stop(Some("a"))), CoreStep::default());
    assert_eq!(core.step(started(&["a"])).actions, [Action::Stop]);

    let mut core = open_core();
    core.step(message("a", true));
    core.step(stop(Some("a")));
    let refused = core.step(Input::Events(vec![Event::MessageRefused {
        id: "a".into(),
    }]));
    assert_eq!(briefs(&refused.events), ["refused a", "withdrawn a"]);
    assert_eq!(sent(&refused), None);
}

#[test]
fn a_refused_message_waits_for_the_turn_that_refused_it() {
    let mut core = open_core();
    core.step(started(&[]));
    core.step(message("a", true));
    let refused = core.step(Input::Events(vec![Event::MessageRefused {
        id: "a".into(),
    }]));
    assert_eq!(sent(&refused), None);
    assert_eq!(sent(&core.step(completed())), Some(("a", false)));
}

#[test]
fn a_stop_names_its_turn_and_a_late_one_does_nothing() {
    let mut core = open_core();
    core.step(started(&[]));
    assert_eq!(core.step(stop(None)).actions, [Action::Stop]);
    assert_eq!(core.step(stop(None)).actions, []);
    core.step(completed());
    core.step(message("a", true));
    core.step(started(&["a"]));
    assert_eq!(core.step(stop(None)), CoreStep::default());
    core.step(completed());
    assert_eq!(core.step(stop(Some("a"))), CoreStep::default());
    assert_eq!(core.step(message("a", true)), CoreStep::default());
}

#[test]
fn a_stop_ends_a_turn_the_cli_began_even_when_a_message_has_just_joined_it() {
    let mut core = open_core();
    core.step(started(&[]));
    core.step(message("a", true));
    core.step(Input::Events(vec![Event::TurnJoined {
        message_ids: vec!["a".into()],
    }]));
    assert_eq!(core.step(stop(None)).actions, [Action::Stop]);
    let ended = core.step(Input::Events(vec![Event::TurnCancelled {
        stop_id: None,
        text: String::new(),
    }]));
    assert_eq!(briefs(&ended.events), ["cancelled the-stop"]);
    assert_eq!(state(&core, "a"), MessageState::Ended);
}

#[test]
fn a_dead_cli_settles_everything() {
    let mut core = open_core();
    core.step(message("a", true));
    core.step(started(&["a"]));
    core.step(Input::Events(vec![Event::Stream {
        text: "so far".into(),
        reasoning: false,
    }]));
    core.step(message("b", true));
    core.step(message("c", true));
    let exited = core.step(Input::Events(vec![Event::HarnessExited {
        code: None,
        signal: Some(9),
        killed: 0,
        error: None,
    }]));
    let expected = ["unknown b", "withdrawn c", "error interrupted", "exited"];
    assert_eq!(briefs(&exited.events), expected);
    assert!(exited.actions.is_empty());
    assert!(matches!(&exited.events[2], Event::TurnError { text, .. } if text == "so far"));
    assert_eq!(core.process, ProcessState::None);
    assert!(core.is_idle());
}

// ---- With an adapter ----

struct Run {
    engine: Engine,
    recording: std::vec::IntoIter<String>,
    events: Vec<Event>,
    /// What was written to the CLI and not looked at yet.
    written: Vec<Value>,
}

impl Run {
    fn new(kind: HarnessKind, mode: SessionMode, lockdown: bool, recording: &str) -> Self {
        let mut request = LaunchRequest::new(kind, mode, "/work".into());
        request.lockdown = lockdown;
        let recording = match recording {
            "" => String::new(),
            name => {
                let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
                std::fs::read_to_string(fixtures.join(name)).unwrap()
            }
        };
        let lines: Vec<_> = recording
            .lines()
            .filter_map(|line| line.strip_prefix("< "))
            .map(str::to_owned)
            .collect();
        let mut run = Self {
            engine: Engine::new(adapter(&request), None),
            recording: lines.into_iter(),
            events: Vec::new(),
            written: Vec::new(),
        };
        run.input(Input::Opened);
        run
    }

    fn claude(recording: &str) -> Self {
        Self::new(HarnessKind::Claude, SessionMode::Fresh, false, recording)
    }

    fn codex(recording: &str) -> Self {
        Self::new(HarnessKind::Codex, SessionMode::Fresh, false, recording)
    }

    fn take(&mut self, step: EngineStep) {
        self.events.extend(step.events);
        let lines = step.lines_to_write.iter();
        self.written
            .extend(lines.map(|line| serde_json::from_str::<Value>(line).unwrap()));
    }

    fn input(&mut self, input: Input) {
        let step = self.engine.input(input);
        self.take(step);
    }

    fn feed(&mut self, line: Value) {
        let step = self.engine.stdout_line(&line.to_string());
        self.take(step);
    }

    fn tick(&mut self, now_ms: u64) {
        let step = self.engine.tick(now_ms);
        self.take(step);
    }

    fn exit(&mut self) {
        let step = self.engine.exited(Some(0), None, 0, None);
        self.take(step);
    }

    /// Play the recording up to and including the next line with this text in it.
    fn until(&mut self, text: &str) {
        loop {
            let line = self.recording.next().expect(text);
            let step = self.engine.stdout_line(&line);
            self.take(step);
            if line.contains(text) {
                return;
            }
        }
    }

    fn rest(&mut self) {
        while let Some(line) = self.recording.next() {
            let step = self.engine.stdout_line(&line);
            self.take(step);
        }
    }

    fn answer(&mut self, allow: bool) {
        let id = self.engine.core.permissions.first().unwrap().clone();
        let message = None;
        self.input(Input::Answer { id, allow, message });
    }

    #[track_caller]
    fn expect(&mut self, expected: &[&str]) {
        assert_eq!(briefs(&std::mem::take(&mut self.events)), expected);
    }

    fn written(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.written)
    }

    /// Input and output tokens of each model call so far.
    fn usage(&self) -> Vec<(u64, u64)> {
        let usage = self.events.iter().filter_map(|event| match event {
            Event::ResponseCompleted {
                input_tokens,
                output_tokens,
                ..
            } => Some((*input_tokens, *output_tokens)),
            _ => None,
        });
        usage.collect()
    }
}

#[test]
fn claude_joins_a_message_into_the_running_turn() {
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
    run.expect(&[&format!("joined {b}"), "completed pear"]);
}

#[test]
fn claude_asks_and_a_stop_withdraws_the_request() {
    let mut run = Run::claude("claude/interrupt.txt");
    run.input(message("u-turn-1", true));
    run.until("can_use_tool");
    let id = run.engine.core.permissions.first().unwrap().clone();
    run.written();
    run.input(stop(Some("u-turn-1")));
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
        "cancelled the-stop",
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

    let mut run = Run::claude("claude/join-and-stop.txt");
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
fn claude_starts_the_message_a_stopped_turn_never_read() {
    let ids = ["1", "2", "3", "4"].map(|n| n.repeat(8) + "-1111-4111-8111-111111111111");
    let mut run = Run::claude("claude/join-and-stop.txt");
    run.input(message(&ids[0], true));
    run.until("can_use_tool");
    run.answer(true);
    run.input(message(&ids[1], true));
    run.until("\"terminal_reason\"");
    run.events.clear();
    run.input(message(&ids[2], false));
    run.until("\"started\"");
    run.input(message(&ids[3], true));
    run.input(stop(Some(&ids[2])));
    run.rest();
    run.expect(&[
        &format!("sending {}", ids[2]),
        &format!("started {}", ids[2]),
        &format!("sending {}", ids[3]),
        "cancelled the-stop",
        &format!("started {}", ids[3]),
        "completed joined-late",
    ]);
}

#[test]
fn claude_background_work_ends_with_the_turn_that_answers_it() {
    let mut run = Run::claude("claude/background.txt");
    run.input(message("11111111-2222-4111-8111-111111111111", true));
    run.until("\"terminal_reason\"");
    assert!(!run.engine.core.is_idle());
    run.rest();
    assert!(run.engine.core.is_idle());
    let events = briefs(&run.events);
    let expected = [
        "native work true",
        "completed INTERIM",
        "started ",
        "completed FINISHED-77",
        "native work false",
    ];
    assert_eq!(events[events.len() - 5..], expected);
}

/// A Claude process with a turn that carries `a`.
fn claude_turn() -> Run {
    let mut run = Run::claude("");
    run.input(message("a", true));
    run.feed(json!({ "type": "command_lifecycle", "command_uuid": "a", "state": "started" }));
    run.feed(json!({ "type": "system", "subtype": "init", "session_id": "s" }));
    run.expect(&["sending a", "started a", "bound"]);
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
    let mut run = claude_turn();
    run.feed(background(json!([{ "task_id": "t", "ambient": true }])));
    run.expect(&[]);
    run.feed(background(json!([{ "task_id": "t" }])));
    run.feed(claude_result(json!({})));
    run.tick(1_000);
    run.tick(60_000);
    run.expect(&["native work true", "completed report"]);
    run.feed(background(json!([])));
    run.tick(61_000);
    run.tick(65_900);
    run.expect(&[]);
    run.tick(66_000);
    run.expect(&["native work false"]);
}

#[test]
fn claude_gets_an_answer_to_a_request_it_is_not_known_to_make() {
    let mut run = claude_turn();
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
fn claude_results_end_a_turn_as_what_they_say() {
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
        (
            json!({ "terminal_reason": "prompt_too_long" }),
            vec!["error prompt_too_long"],
        ),
        (
            json!({ "subtype": "error_max_turns", "result": null, "errors": [long] }),
            vec!["error error_max_turns"],
        ),
    ] {
        let mut run = claude_turn();
        run.feed(claude_result(changes));
        run.expect(&expected);
    }
}

#[test]
fn claude_out_of_quota_says_when_it_resets() {
    let mut run = claude_turn();
    let window = json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1797 });
    run.feed(json!({ "type": "rate_limit_event", "rate_limit_info": window }));
    let content = json!([{ "type": "text", "text": "You've hit your limit" }]);
    let message = json!({ "id": "m", "content": content });
    run.feed(json!({ "type": "assistant", "error": "rate_limit", "message": message }));
    run.feed(claude_result(
        json!({ "is_error": true, "stop_reason": "stop_sequence" }),
    ));
    let Event::TurnError { reason, detail, .. } = run.events.last().unwrap() else {
        panic!("{:?}", run.events);
    };
    assert_eq!(reason, "out_of_quota");
    assert_eq!(
        detail.as_deref(),
        Some("You've hit your limit (resets at Unix time 1797)")
    );
}

#[test]
fn a_stop_claude_never_answers_fails_the_turn() {
    let mut run = claude_turn();
    run.input(stop(Some("a")));
    run.tick(0);
    run.tick(29_999);
    run.expect(&[]);
    let step = run.engine.tick(30_000);
    assert!(step.request_signal_stop);
    assert_eq!(briefs(&step.events), ["error protocol_changed"]);
    run.input(message("b", true));
    run.expect(&["sending b", "failed b"]);
}

#[test]
fn a_failed_resume_is_an_error_and_never_a_fresh_start() {
    for (kind, recording, id) in [
        (
            HarnessKind::Claude,
            "claude/bad-resume.txt",
            "11111111-3333-4111-8111-111111111111",
        ),
        (
            HarnessKind::Codex,
            "codex/bad-resume.txt",
            "aaaaaaaa-2222-4111-8111-111111111111",
        ),
    ] {
        let mut run = Run::new(kind, SessionMode::Resume("gone".into()), false, recording);
        run.input(message(id, true));
        run.rest();
        let started = |line: &Value| line["method"] == "thread/start";
        assert!(!run.written().iter().any(started));
        let failure = run.events.last().unwrap();
        assert!(
            matches!(failure, Event::MessageFailed { reason, .. } if reason.starts_with("resume_failed: ")),
            "{failure:?}"
        );
        run.exit();
        run.expect(&[&format!("sending {id}"), &format!("failed {id}"), "exited"]);
    }

    let mode = SessionMode::Resume("wanted".into());
    let mut run = Run::new(HarnessKind::Claude, mode, false, "");
    run.input(message("a", true));
    run.feed(json!({ "type": "command_lifecycle", "command_uuid": "a", "state": "started" }));
    run.feed(json!({ "type": "system", "subtype": "init", "session_id": "another" }));
    run.expect(&["sending a", "started a", "error resume_failed"]);
}

const CODEX_IDS: [&str; 5] = [
    "aaaaaaaa-1111-4111-8111-111111111111",
    "bbbbbbbb-1111-4111-8111-111111111111",
    "cccccccc-1111-4111-8111-111111111111",
    "dddddddd-1111-4111-8111-111111111111",
    "eeeeeeee-1111-4111-8111-111111111111",
];

#[test]
fn codex_opens_joins_and_loses_a_message_accepted_just_before_a_stop() {
    let [a, b, c, d, e] = CODEX_IDS;
    let recording = "codex/join-and-stop.txt";
    let mut run = Run::new(HarnessKind::Codex, SessionMode::Fresh, true, recording);
    run.input(message(a, true));
    run.until("requestApproval");
    run.expect(&[
        &format!("sending {a}"),
        "bound",
        &format!("started {a}"),
        "asks commandExecution",
    ]);
    let written = run.written();
    let methods: Vec<_> = written.iter().map(|line| &line["method"]).collect();
    let handshake = ["initialize", "initialized", "config/read", "thread/start"];
    assert_eq!(methods[..4], handshake);
    assert_eq!(written[4]["id"], a);
    let thread = &written[3]["params"];
    assert_eq!(thread["approvalsReviewer"], "user");
    assert_eq!(thread["sandbox"], "read-only");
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
    // Codex's answer to it isn't yet proof that the turn read it.
    run.until(&format!("\"id\": \"{b}\""));
    run.expect(&["closed allow", &format!("sending {b}")]);
    run.until("turn/completed");
    run.expect(&[&format!("joined {b}"), "completed done pear"]);

    run.input(message(c, true));
    run.until(&format!("\"id\": \"{c}\", \"result\""));
    run.input(message(d, true));
    run.input(stop(Some(c)));
    assert_eq!(run.written().pop().unwrap()["method"], "turn/interrupt");
    run.until("turn/completed");
    run.input(message(e, true));
    run.rest();
    run.expect(&[
        &format!("sending {c}"),
        &format!("started {c}"),
        &format!("sending {d}"),
        &format!("unknown {d}"),
        "cancelled the-stop",
        &format!("sending {e}"),
        &format!("started {e}"),
        "completed after",
    ]);
}

#[test]
fn codex_message_refused_at_a_turns_end_starts_the_next() {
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
    // Codex says so only after the turn's end.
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
    let mut run = Run::codex("codex/join-and-stop.txt");
    // Without the lockdown there is no `config/read`, and its recorded reply changes nothing.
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
fn codex_turn() -> Run {
    let mut run = Run::codex("");
    run.input(message("a", true));
    run.feed(json!({ "id": "engine:initialize", "result": {} }));
    run.feed(json!({ "id": "engine:thread", "result": { "thread": { "id": "th" } } }));
    run.feed(json!({ "id": "a", "result": { "turn": { "id": "t" } } }));
    run.expect(&["sending a", "bound", "started a"]);
    run.written();
    run
}

fn codex_end(turn: Value) -> Value {
    json!({ "method": "turn/completed", "params": { "threadId": "th", "turn": turn } })
}

#[test]
fn codex_gets_an_answer_to_every_request() {
    let mut run = codex_turn();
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
    // One Codex takes back, and one its turn leaves behind.
    run.feed(json!({ "id": 8, "method": "item/fileChange/requestApproval", "params": { "turnId": "t" } }));
    let resolved = json!({ "threadId": "th", "requestId": 8 });
    run.feed(json!({ "method": "serverRequest/resolved", "params": resolved }));
    run.feed(json!({ "id": 9, "method": "item/fileChange/requestApproval", "params": { "turnId": "t" } }));
    run.feed(codex_end(json!({ "id": "t", "status": "completed" })));
    let [asks, gone] = ["asks fileChange", "closed withdrawn"];
    run.expect(&[asks, gone, asks, gone, "completed "]);
}

#[test]
fn codex_ends_a_turn_as_what_it_says() {
    let spent = json!({ "message": "limit", "codexErrorInfo": "usageLimitExceeded" });
    let dropped = json!({ "message": "gone", "codexErrorInfo": { "httpConnectionFailed": {} } });
    for (turn, expected) in [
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
        let mut run = codex_turn();
        // A subagent's thread, on the same connection.
        let other = json!({ "id": "u", "status": "completed" });
        let params = json!({ "threadId": "other", "turn": other });
        run.feed(json!({ "method": "turn/completed", "params": params }));
        run.feed(codex_end(turn));
        run.expect(&[expected]);
    }
}

#[test]
fn codex_dead_or_silent_before_a_message_was_written_never_sent_it() {
    let mut run = Run::codex("");
    run.input(message("a", true));
    run.exit();
    run.expect(&["sending a", "refused a", "withdrawn a", "exited"]);

    let mut run = Run::codex("");
    run.input(message("a", true));
    run.tick(0);
    run.tick(120_000);
    run.expect(&["sending a", "failed a"]);
}

#[test]
fn launches_say_what_was_asked() {
    let mode = SessionMode::Resume("native".into());
    let mut request = LaunchRequest::new(HarnessKind::Claude, mode, "/work".into());
    request.model = Some("haiku".into());
    request.account_dir = Some("/accounts/work".into());
    request.cli_version = Some("2.1.358 (Claude Code)".into());
    let line = |request: &LaunchRequest| {
        let plan = plan_launch(request).unwrap();
        let args: Vec<_> = plan.args.iter().map(|arg| arg.to_str().unwrap()).collect();
        (args.join(" "), plan.env)
    };
    let (args, env) = line(&request);
    assert_eq!(
        args,
        "-p --input-format stream-json --output-format stream-json --verbose \
         --include-partial-messages --permission-prompt-tool stdio --resume native --model haiku"
    );
    assert_eq!(env, [("CLAUDE_CONFIG_DIR".into(), "/accounts/work".into())]);
    request.cli_version = Some("2.1.99 (Claude Code)".into());
    let oldest = capabilities(HarnessKind::Claude).min_version;
    assert_eq!(plan_launch(&request).unwrap_err().oldest, oldest);

    let mut request = LaunchRequest::new(HarnessKind::Codex, SessionMode::Fresh, "/work".into());
    request.cli_version = Some("codex-cli 0.180.0".into());
    assert_eq!(line(&request).0, "app-server --stdio");
    request.lockdown = true;
    let (args, _) = line(&request);
    for setting in [
        r#"-c sandbox_mode="read-only""#,
        r#"-c approvals_reviewer="user""#,
        r#"-c web_search="disabled""#,
        "--disable apps",
    ] {
        assert!(args.contains(setting), "{setting}");
    }
}
