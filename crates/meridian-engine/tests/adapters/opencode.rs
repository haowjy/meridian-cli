use crate::replay::*;
use meridian_engine::adapter::{Connection, HarnessKind, LaunchRequest, SessionMode, plan_launch};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU32, Ordering};

fn request(mode: SessionMode) -> LaunchRequest {
    let mut request = LaunchRequest::new(HarnessKind::OpenCode, mode, "/work".into());
    request.model = Some("opencode-go/deepseek-v4.1-flash".into());
    request.effort = Some("low".into());
    request
}

fn recorded(mode: SessionMode, name: &str) -> Run {
    let mut request = request(mode);
    if name == "join-and-interrupt" {
        request.system_prompt = Some("Answer in as few words as you can.".into());
    }
    Run::of(&request, &format!("opencode/{name}.txt"))
}

/// An open session `s` with nothing in it. No model is named, so a message is one request.
fn ready() -> Run {
    let mut run = Run::new(HarnessKind::OpenCode, SessionMode::Fresh, false, "");
    run.input(message("a", true));
    run.feed(json!({ "stream": "open" }));
    connect(&mut run);
    reply(&mut run, "open", 200, json!({ "data": { "id": "s" } }));
    run.expect(&["bound", "sending a"]);
    run
}

/// The same, and it works on message `a`.
fn working() -> Run {
    let mut run = ready();
    accept(&mut run, "a");
    event(&mut run, "session.execution.started", json!({}));
    event(
        &mut run,
        "session.inbox.delivered",
        json!({ "inboxID": "msg_meridian_a" }),
    );
    run.expect(&["started a"]);
    run.written();
    run
}

fn connect(run: &mut Run) {
    run.feed(json!({ "event": { "type": "server.connected" } }));
}

fn lose(run: &mut Run) {
    run.feed(json!({ "stream": "lost", "detail": "cut" }));
}

fn reply(run: &mut Run, id: &str, status: u16, body: Value) {
    run.feed(json!({ "reply": id, "status": status, "body": body }));
}

fn accept(run: &mut Run, id: &str) {
    let native_id = format!("msg_meridian_{id}");
    reply(
        run,
        &format!("prompt:{id}"),
        200,
        json!({ "data": { "id": native_id } }),
    );
}

/// Under an ID that comes after all before, as OpenCode's do.
fn event(run: &mut Run, kind: &str, data: Value) {
    static LAST: AtomicU32 = AtomicU32::new(0);
    let id = LAST.fetch_add(1, Ordering::Relaxed);
    event_as(run, &format!("evt_5{id:07}"), kind, data);
}

fn event_as(run: &mut Run, id: &str, kind: &str, mut data: Value) {
    if data["sessionID"].is_null() {
        data["sessionID"] = json!("s");
    }
    run.feed(json!({ "event": { "id": id, "type": kind, "data": data } }));
}

/// Answers a whole look, whichever it is. What `found` leaves out is empty.
fn look(run: &mut Run, active: bool, mut found: Value) {
    let first = run.written().pop().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let round = first.strip_suffix(":active").unwrap();
    found["active"] = if active {
        json!({ "s": {} })
    } else {
        json!({})
    };
    for what in [
        "active",
        "inbox",
        "jobs",
        "permissions",
        "forms",
        "transcript",
    ] {
        let data = match &found[what] {
            Value::Null => json!([]),
            data => data.clone(),
        };
        reply(
            run,
            &format!("{round}:{what}"),
            200,
            json!({ "data": data }),
        );
    }
}

fn paths(run: &mut Run) -> Vec<String> {
    let line = |line: &Value| {
        let part = |name: &str| line[name].as_str().unwrap().to_owned();
        format!("{} {}", part("method"), part("path"))
    };
    run.written().iter().map(line).collect()
}

fn tools(run: &Run) -> Vec<String> {
    let tool = |event: &Event| match event {
        Event::ToolStart { name, .. } => Some(format!("{name} starts")),
        Event::ToolEnd { name, is_error, .. } => Some(format!("{name} ends, error {is_error}")),
        _ => None,
    };
    run.events.iter().filter_map(tool).collect()
}

fn failure(run: &Run) -> String {
    let detail = run.events.iter().find_map(|event| match event {
        Event::ExecutionError { reason, detail, .. } => {
            Some(format!("{reason}: {}", detail.clone().unwrap_or_default()))
        }
        Event::MessageFailed { reason, .. } => Some(reason.clone()),
        _ => None,
    });
    detail.unwrap()
}

#[test]
fn opencode_joins_and_takes_a_message_back_from_an_interrupted_execution() {
    let mut run = recorded(SessionMode::Fresh, "join-and-interrupt");
    run.input(message("a", true));
    run.until("session.tool.input.started");
    let written = run.written();
    assert_eq!(
        written[1]["body"]["value"],
        "Answer in as few words as you can."
    );
    let model =
        json!({ "providerID": "opencode-go", "id": "deepseek-v4.1-flash", "variant": "low" });
    assert_eq!(written[2]["body"]["model"], model);
    assert_eq!(
        written[3]["body"],
        json!({ "id": "msg_meridian_a", "text": "text of a" })
    );
    // The reply says only that it is in the inbox.
    run.input(message("b", true));
    run.until("\"prompt:b\"");
    run.expect(&["bound", "sending a", "started a", "sending b"]);
    // A joining message doesn't touch the model.
    assert_eq!(run.written().len(), 1);
    run.until("session.execution.succeeded");
    assert_eq!(run.usage(), [(3526, 75), (168, 9)]);
    assert_eq!(tools(&run), ["shell ends, error false"]);
    run.expect(&["joined b", "completed pear\n\nGIRAFFE"]);

    run.input(message("c", true));
    run.until("session.tool.input.started");
    run.input(message("d", true));
    run.until("session.inbox.enqueued");
    run.input(interrupt(Some("c")));
    run.rest();
    run.expect(&[
        "sending c",
        "started c",
        "sending d",
        "cancelled the-interrupt",
        "refused d",
        "sending d",
        "started d",
        "completed OKAPI",
    ]);
    let withdrawals = paths(&mut run);
    let withdrawals = withdrawals.iter().filter(|it| it.starts_with("DELETE"));
    assert_eq!(withdrawals.count(), 1);
}

#[test]
fn opencode_resumes_without_what_an_earlier_process_left() {
    let mode = SessionMode::Resume("ses_d4637a2a0ffeO4738vsNmHaLEA".into());
    let mut run = recorded(mode, "resume");
    run.input(message("b", true));
    run.rest();
    // Its message is withdrawn, and its job, which reads as running for good, isn't background work.
    run.expect(&["bound", "sending b", "started b", "completed FRESH"]);
    let paths = paths(&mut run);
    assert!(paths[2].starts_with("DELETE") && paths[2].ends_with("/inbox/msg_meridian_a"));
    assert!(!paths.contains(&"POST /api/session".to_owned()));
}

#[test]
fn opencode_leaves_the_notice_of_a_fork_and_fails_with_a_message_that_stays() {
    let mut run = recorded(SessionMode::Fork("parent".into()), "fork");
    run.input(message("a", true));
    run.rest();
    run.expect(&["bound", "sending a", "started a", "completed FORKED"]);
    assert!(
        !paths(&mut run)
            .iter()
            .any(|path| path.starts_with("DELETE"))
    );

    let mode = SessionMode::Resume("s".into());
    let mut run = Run::new(HarnessKind::OpenCode, mode, false, "");
    run.input(message("b", true));
    connect(&mut run);
    reply(&mut run, "open", 200, json!({ "data": { "id": "s" } }));
    let left = json!({ "data": [{ "id": "msg_meridian_a" }] });
    reply(&mut run, "open:leftovers", 200, left.clone());
    reply(&mut run, "open:leftovers-again", 200, left);
    run.expect(&["failed b"]);
}

#[test]
fn opencode_asks_and_takes_both_answers() {
    let mut run = recorded(SessionMode::Fresh, "permissions");
    run.input(message("a", true));
    run.until("permission.asked");
    run.written();
    run.answer(true);
    let answer = run.written().remove(0);
    assert_eq!(answer["body"], json!({ "decision": "once" }));
    run.until("session.execution.succeeded");
    run.input(message("b", true));
    run.until("permission.asked");
    run.written();
    run.answer(false);
    // Without a message it would end the execution.
    let body = json!({ "decision": "reject", "message": "The request was declined." });
    assert_eq!(run.written().remove(0)["body"], body);
    run.until("session.execution.succeeded");
    run.input(message("c", true));
    run.until("permission.asked");
    run.answer(true);
    run.until("form.created");
    run.written();
    let id = run.engine.core.permissions.first().unwrap().clone();
    let words = Some("Turquoise".to_owned());
    run.input(Input::Answer {
        id: id.clone(),
        allow: true,
        message: words,
    });
    let answer = run.written().remove(0);
    assert_eq!(answer["body"], json!({ "answer": { "q0": "Turquoise" } }));
    // A question that OpenCode finds wrongly answered would wait on.
    let wrong = json!({ "_tag": "FormInvalidAnswerError" });
    reply(&mut run, answer["id"].as_str().unwrap(), 400, wrong);
    let dismissal = paths(&mut run).remove(0);
    assert!(
        dismissal.starts_with("DELETE") && dismissal.ends_with(&id),
        "{dismissal}"
    );
    run.rest();
    let asked = ["asks shell", "closed allow", "closed deny", "asks question"];
    let briefs = briefs(&run.events);
    for brief in asked {
        assert!(briefs.contains(&brief.to_owned()), "{brief}: {briefs:?}");
    }
    assert_eq!(
        briefs.iter().filter(|it| *it == "closed withdrawn").count(),
        0
    );
}

#[test]
fn opencode_tells_text_once_when_its_events_are_cut() {
    let mut run = recorded(SessionMode::Fresh, "lost-text");
    run.input(message("a", true));
    run.rest();
    let text = streamed(&run.events);
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        &format!("completed {text}"),
    ]);
    assert!(text.split_whitespace().count() > 100);
}

#[test]
fn opencode_finds_an_ending_that_no_event_told() {
    let mut run = recorded(SessionMode::Fresh, "lost-over-end");
    run.input(message("a", true));
    run.rest();
    assert_eq!(tools(&run), ["shell starts", "shell ends, error false"]);
    assert_eq!(run.usage().len(), 2);
    let text = streamed(&run.events);
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        &format!("completed {text}"),
    ]);
    assert!(text.contains("over"));
}

#[test]
fn opencode_finds_a_request_that_no_event_told() {
    let mut run = recorded(SessionMode::Fresh, "lost-permission");
    run.input(message("a", true));
    run.until("\"lost\"");
    run.answer(true);
    run.until("\"look:1:transcript\"");
    run.expect(&[
        "bound",
        "sending a",
        "started a",
        "asks shell",
        "closed allow",
        "asks shell",
    ]);
    run.answer(true);
    run.rest();
    run.expect(&["closed allow", "completed DONE"]);
}

#[test]
fn opencode_counts_a_subagent_as_background_and_asks_for_it() {
    let mut run = recorded(SessionMode::Fresh, "subagent");
    run.input(message("a", true));
    run.until("permission.asked");
    run.answer(true);
    run.until("permission.asked");
    let child = run.events.iter().rev().find_map(|event| match event {
        Event::PermissionOpened { detail, .. } => detail["sessionID"].as_str(),
        _ => None,
    });
    let child = child.unwrap().to_owned();
    run.written();
    run.answer(true);
    assert!(paths(&mut run)[0].contains(&child));
    run.rest();
    let briefs = briefs(&run.events);
    let place = |brief: &str| briefs.iter().position(|it| it.starts_with(brief)).unwrap();
    assert!(place("background true") < place("completed"), "{briefs:?}");
    assert_eq!(briefs[briefs.len() - 3], "started ");
    assert!(briefs[briefs.len() - 2].contains("from-child"));
    assert_eq!(briefs[briefs.len() - 1], "background false");
}

/// Two streams overlap in what they say of one part of the answer.
#[test]
fn opencode_joins_what_a_look_found_to_the_pieces_that_came_meanwhile() {
    let mut run = working();
    let piece = |run: &mut Run, message: &str, kind: &str, words: &str| {
        let mut data = json!({ "assistantMessageID": message, "ordinal": 0 });
        data[if kind == "delta" { "delta" } else { "text" }] = json!(words);
        event(run, &format!("session.text.{kind}"), data);
    };
    let step = |run: &mut Run, message: &str| {
        let data = json!({ "assistantMessageID": message });
        event(run, "session.step.started", data);
    };
    step(&mut run, "m");
    piece(&mut run, "m", "started", "");
    piece(&mut run, "m", "delta", "one ");
    lose(&mut run);
    connect(&mut run);
    piece(&mut run, "m", "delta", "three ");
    piece(&mut run, "m", "ended", "one two three ");
    step(&mut run, "n");
    piece(&mut run, "n", "started", "");
    piece(&mut run, "n", "delta", "four ");
    piece(&mut run, "n", "delta", "five ");
    let said = |id: &str, text: &str| {
        let content = json!([{ "type": "text", "text": text }]);
        json!({ "id": id, "type": "assistant", "content": content })
    };
    let user = json!({ "id": "msg_meridian_a", "type": "user" });
    let transcript = json!([said("n", "four fi"), said("m", "one two three "), user]);
    look(&mut run, true, json!({ "transcript": transcript }));
    assert_eq!(streamed(&run.events), "one two three four five ");
    piece(&mut run, "n", "delta", "six");
    piece(&mut run, "n", "ended", "four five six");
    assert_eq!(streamed(&run.events), "one two three four five six");
    event(&mut run, "session.execution.succeeded", json!({}));
    run.expect(&["completed four five six"]);
}

#[test]
fn opencode_never_tells_an_execution_twice_that_ended_during_a_look() {
    let mut run = working();
    lose(&mut run);
    connect(&mut run);
    let (ended, started) = ("session.execution.succeeded", "session.execution.started");
    event_as(&mut run, "evt_61", ended, json!({}));
    event_as(&mut run, "evt_62", started, json!({}));
    let transcript = json!([
        { "id": "n", "type": "assistant", "content": [{ "type": "text", "text": "more" }] },
        { "id": "msg_61", "type": "idle", "outcome": "succeeded" },
        { "id": "m", "type": "assistant", "content": [{ "type": "text", "text": "yes" }] },
        { "id": "msg_meridian_a", "type": "user" },
    ]);
    look(&mut run, false, json!({ "transcript": transcript }));
    run.expect(&["completed yes", "started "]);
    event_as(&mut run, "evt_63", ended, json!({}));
    run.expect(&["completed more"]);
}

/// What OpenCode did in a session, one event after the other, and what it would have said at any moment.
struct Session {
    events: Vec<(&'static str, Value)>,
}

impl Session {
    /// `a` with a text, a tool and `b` that joins, then an execution of OpenCode's own, then one that fails.
    fn new() -> Self {
        let step = |kind: &str, message: &str, data: Value| {
            let mut data = data;
            data["assistantMessageID"] = json!(message);
            let kind: &'static str = format!("session.{kind}").leak();
            (kind, data)
        };
        let began = || ("session.execution.started", json!({}));
        let took = |id: &str| ("session.inbox.delivered", json!({ "inboxID": id }));
        let says = |message: &str, words: [&str; 2]| {
            let whole = json!({ "ordinal": 0, "text": words.concat() });
            vec![
                step("step.started", message, json!({})),
                step("text.started", message, json!({ "ordinal": 0 })),
                step(
                    "text.delta",
                    message,
                    json!({ "ordinal": 0, "delta": words[0] }),
                ),
                step("text.ended", message, whole),
            ]
        };
        let tokens = || json!({ "tokens": { "input": 1, "output": 2 } });
        let events = [
            vec![began(), took("msg_meridian_a")],
            says("msg_a", ["one ", "two "]),
            vec![
                step(
                    "tool.input.started",
                    "msg_a",
                    json!({ "id": "call", "name": "shell" }),
                ),
                step("tool.success", "msg_a", json!({ "id": "call" })),
                step("step.ended", "msg_a", tokens()),
                took("msg_meridian_b"),
            ],
            says("msg_b", ["three ", "four "]),
            vec![
                step("step.ended", "msg_b", tokens()),
                ("session.execution.succeeded", json!({})),
                began(),
                took("msg_by_itself"),
            ],
            says("msg_c", ["five ", "six "]),
            vec![
                step("step.ended", "msg_c", tokens()),
                ("session.execution.succeeded", json!({})),
                began(),
                took("msg_by_itself_2"),
                step("step.started", "msg_d", json!({})),
                step("step.failed", "msg_d", json!({})),
                (
                    "session.execution.failed",
                    json!({ "error": { "type": "provider.auth", "message": "no" } }),
                ),
            ],
        ];
        Self {
            events: events.concat(),
        }
    }

    /// Whether it worked after this many events, and its transcript, newest first.
    fn at(&self, events: usize) -> (bool, Vec<Value>) {
        let (mut active, mut rows) = (false, Vec::<Value>::new());
        for (at, (kind, data)) in self.events[..events].iter().enumerate() {
            let message = data["assistantMessageID"].clone();
            let row = rows.iter_mut().find(|row| row["id"] == message);
            let content = row.map(|row| &mut row["content"]);
            let mut idle = |outcome: &str| {
                active = false;
                json!({ "id": format!("msg_{at:02}"), "type": "idle", "outcome": outcome,
                    "error": data["error"] })
            };
            match *kind {
                "session.execution.started" => active = true,
                "session.execution.succeeded" => rows.push(idle("succeeded")),
                "session.execution.failed" => rows.push(idle("failed")),
                "session.inbox.delivered" => {
                    rows.push(json!({ "id": data["inboxID"], "type": "user" }));
                }
                "session.step.started" => {
                    rows.push(json!({ "id": message, "type": "assistant", "content": [] }));
                }
                "session.text.started" => {
                    let content = content.unwrap().as_array_mut().unwrap();
                    content.push(json!({ "type": "text", "text": "" }));
                }
                "session.text.delta" => content.unwrap()[0]["text"] = data["delta"].clone(),
                "session.text.ended" => content.unwrap()[0]["text"] = data["text"].clone(),
                "session.tool.input.started" => {
                    let content = content.unwrap().as_array_mut().unwrap();
                    let state = json!({ "status": "running" });
                    content.push(
                        json!({ "type": "tool", "id": "call", "name": "shell", "state": state }),
                    );
                }
                "session.tool.success" => {
                    content.unwrap()[1]["state"]["status"] = json!("completed");
                }
                "session.step.ended" => {
                    let row = rows.iter_mut().find(|row| row["id"] == message);
                    row.unwrap()["tokens"] = data["tokens"].clone();
                }
                _ => {}
            }
        }
        rows.reverse();
        (active, rows)
    }

    fn say(&self, run: &mut Run, events: std::ops::Range<usize>) {
        for at in events {
            let (kind, data) = &self.events[at];
            event_as(run, &format!("evt_{at:02}"), kind, data.clone());
        }
    }
}

/// The stream and a reply come over two connections, so any part of what a transcript holds may still come as an
/// event, or have come before it.
#[test]
fn opencode_tells_the_same_wherever_its_events_are_cut() {
    let session = Session::new();
    let all = session.events.len();
    let told = |run: &Run| {
        let usage = run.usage().len();
        (
            briefs(&run.events),
            streamed(&run.events),
            tools(run),
            usage,
        )
    };
    let begun = || {
        let mut run = ready();
        accept(&mut run, "a");
        session.say(&mut run, 0..2);
        run.input(message("b", true));
        accept(&mut run, "b");
        run
    };
    let mut whole = begun();
    session.say(&mut whole, 2..all);
    let whole = told(&whole);
    assert_eq!(whole.1, "one two three four five six ");
    assert_eq!(whole.0.len(), 8, "{:?}", whole.0);

    for lost in (2..=all).step_by(2) {
        // Some are heard by nobody.
        let connected = (lost + lost % 4).min(all);
        for (read, replied) in
            (connected..=all).flat_map(|it| (connected..=all).map(move |to| (it, to)))
        {
            let mut run = begun();
            session.say(&mut run, 2..lost);
            lose(&mut run);
            connect(&mut run);
            let asked = run.written().pop().unwrap();
            session.say(&mut run, connected..replied);
            run.written.push(asked);
            // Both are asked before the transcript.
            let (active, earlier) = session.at(connected);
            let inbox = match earlier.iter().any(|it| it["id"] == "msg_meridian_b") {
                true => json!([]),
                false => json!([{ "id": "msg_meridian_b" }]),
            };
            let transcript = session.at(read).1;
            look(
                &mut run,
                active,
                json!({ "transcript": transcript, "inbox": inbox }),
            );
            session.say(&mut run, replied..all);
            let cut = format!("lost {lost}, connected {connected}, read {read}, replied {replied}");
            assert_eq!(told(&run), whole, "{cut}");
        }
    }
}

#[test]
fn opencode_event_that_it_cannot_read_is_a_gap() {
    let ending = json!([{ "id": "msg_9", "type": "idle", "outcome": "succeeded" }]);
    let broken = json!({ "event": "10 bytes of broken JSON" });
    for unread in [
        broken.clone(),
        json!({ "event": { "id": "evt_1", "data": {} } }),
    ] {
        let mut run = working();
        run.feed(unread);
        look(&mut run, false, json!({ "transcript": ending }));
        run.expect(&["reported unreadable", "completed "]);
    }

    // A piece of text was missed.
    let mut run = working();
    let text = |run: &mut Run, kind: &str, more: Value| {
        let mut data = json!({ "assistantMessageID": "m", "ordinal": 0 });
        data.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        event(run, kind, data);
    };
    text(&mut run, "session.text.started", json!({}));
    text(&mut run, "session.text.delta", json!({ "delta": "one " }));
    run.feed(broken.clone());
    let content = json!([{ "type": "text", "text": "" }]);
    let row = json!({ "id": "m", "type": "assistant", "content": content });
    look(&mut run, true, json!({ "transcript": [row] }));
    text(&mut run, "session.text.delta", json!({ "delta": "three" }));
    text(
        &mut run,
        "session.text.ended",
        json!({ "text": "one two three" }),
    );
    assert_eq!(streamed(&run.events), "one two three");

    // Again, and nothing between that could be read.
    let mut run = working();
    for again in [false, true] {
        run.feed(broken.clone());
        if !again {
            look(&mut run, true, json!({}));
        }
    }
    let unread = "reported unreadable";
    run.expect(&[unread, unread, "error protocol_changed"]);
    let mut run = working();
    for _ in 0..3 {
        run.feed(broken.clone());
        look(&mut run, true, json!({}));
        event(
            &mut run,
            "session.step.started",
            json!({ "assistantMessageID": "m" }),
        );
    }
    run.expect(&[unread, unread, unread]);
}

#[test]
fn opencode_look_that_fails_is_asked_again_and_loses_nothing() {
    let failed = |run: &mut Run, id: &str| {
        run.feed(json!({ "reply": id, "failed": "unanswered", "detail": "cut" }));
    };
    let mut run = working();
    lose(&mut run);
    connect(&mut run);
    failed(&mut run, "look:1:active");
    event_as(&mut run, "evt_61", "session.execution.succeeded", json!({}));
    run.input(message("b", true));
    run.expect(&[]);
    run.written();
    run.tick(0);
    let ending = json!([{ "id": "msg_61", "type": "idle", "outcome": "succeeded" }]);
    look(&mut run, false, json!({ "transcript": ending }));
    run.expect(&["completed ", "sending b"]);

    // Nor does it go on for good.
    let mut run = working();
    lose(&mut run);
    connect(&mut run);
    for at in 0..=120 {
        failed(&mut run, "look:1:active");
        run.tick(at * 1000);
    }
    let why = failure(&run);
    assert!(
        why.starts_with("protocol_changed: ") && why.ends_with("cut"),
        "{why}"
    );
}

#[test]
fn opencode_late_reply_to_an_old_look_moves_nothing() {
    for reply_to_old in [
        json!({ "reply": "look:1:active", "status": 200, "body": { "data": {} } }),
        json!({ "reply": "look:1:active", "status": 500, "body": "broke" }),
        json!({ "reply": "look:1:active", "failed": "unanswered", "detail": "cut" }),
    ] {
        let mut run = working();
        for _ in 0..2 {
            lose(&mut run);
            connect(&mut run);
        }
        let asked = run.written();
        assert_eq!(asked.last().unwrap()["id"], "look:2:active");
        run.feed(reply_to_old);
        assert_eq!(run.written(), [json!(null); 0]);
        run.tick(0);
        run.expect(&[]);
        assert_eq!(run.written(), [json!(null); 0]);
        run.written = asked;
        look(&mut run, true, json!({}));
        event(&mut run, "session.execution.succeeded", json!({}));
        run.expect(&["completed "]);
    }
}

/// A look found it withdrawn, and it was sent again under the same ID.
#[test]
fn opencode_late_word_of_a_withdrawal_is_not_of_the_message_sent_again() {
    let mut run = working();
    run.input(message("b", true));
    accept(&mut run, "b");
    event_as(
        &mut run,
        "evt_61",
        "session.execution.interrupted",
        json!({ "reason": "user" }),
    );
    lose(&mut run);
    connect(&mut run);
    look(
        &mut run,
        false,
        json!({ "transcript": [{ "id": "msg_61", "type": "idle" }] }),
    );
    accept(&mut run, "b");
    run.expect(&["sending b", "cancelled by itself", "refused b", "sending b"]);
    run.written();
    let waits = json!({ "inboxID": "msg_meridian_b" });
    event_as(&mut run, "evt_62", "session.inbox.cancelled", waits.clone());
    run.expect(&[]);
    look(
        &mut run,
        false,
        json!({ "inbox": [{ "id": "msg_meridian_b" }],
        "transcript": [{ "id": "msg_61", "type": "idle" }] }),
    );
    event_as(&mut run, "evt_63", "session.execution.started", json!({}));
    event_as(&mut run, "evt_64", "session.inbox.delivered", waits);
    run.expect(&["started b"]);
}

/// What was wanted of the first execution, and is known only once the second runs.
#[test]
fn opencode_interrupt_never_reaches_a_later_execution() {
    let mut run = ready();
    accept(&mut run, "a");
    run.input(interrupt(Some("a")));
    lose(&mut run);
    connect(&mut run);
    let transcript = json!([
        { "id": "msg_3", "type": "assistant", "content": [{ "type": "text", "text": "more" }] },
        { "id": "msg_2", "type": "idle", "outcome": "succeeded" },
        { "id": "msg_meridian_a", "type": "user" },
    ]);
    look(&mut run, true, json!({ "transcript": transcript }));
    run.expect(&["started a", "completed ", "started "]);
    let paths = paths(&mut run);
    assert!(
        !paths.iter().any(|it| it.contains("interrupt")),
        "{paths:?}"
    );
}

#[test]
fn opencode_look_closes_and_opens_requests_and_knows_its_jobs() {
    let mode = SessionMode::Resume("s".into());
    let mut run = Run::new(HarnessKind::OpenCode, mode, false, "");
    run.input(message("a", true));
    connect(&mut run);
    reply(&mut run, "open", 200, json!({ "data": { "id": "s" } }));
    reply(&mut run, "open:leftovers", 200, json!({ "data": [] }));
    let job = |id: &str| json!({ "id": id, "sessionID": "s", "status": "running" });
    reply(&mut run, "open:jobs", 200, json!({ "data": [job("old")] }));
    reply(&mut run, "open:newest", 200, json!({ "data": [] }));
    accept(&mut run, "a");
    event(&mut run, "session.execution.started", json!({}));
    event(
        &mut run,
        "session.inbox.delivered",
        json!({ "inboxID": "msg_meridian_a" }),
    );
    let ask = |id: &str| json!({ "id": id, "sessionID": "s", "action": "shell" });
    event(&mut run, "permission.asked", ask("1"));
    run.answer(true);
    event(&mut run, "permission.asked", ask("2"));
    run.events.clear();

    lose(&mut run);
    connect(&mut run);
    // The first is answered, and OpenCode just hasn't taken it in.
    let permissions = json!([ask("1"), ask("3")]);
    let found = json!({ "permissions": permissions, "jobs": [job("old")] });
    look(&mut run, true, found);
    run.expect(&["closed withdrawn", "asks shell"]);
    let open: Vec<_> = run.engine.core.permissions.iter().collect();
    assert_eq!(open, ["3"]);
    lose(&mut run);
    connect(&mut run);
    look(
        &mut run,
        true,
        json!({ "jobs": [job("old"), job("new")], "permissions": [ask("3")] }),
    );
    run.expect(&["background true"]);
}

#[test]
fn opencode_message_without_a_reply_is_looked_for_and_never_sent_again() {
    let unanswered = |run: &mut Run| {
        run.written();
        run.feed(json!({ "reply": "prompt:a", "failed": "unanswered", "detail": "cut" }));
    };
    let mut run = ready();
    unanswered(&mut run);
    look(
        &mut run,
        false,
        json!({ "inbox": [{ "id": "msg_meridian_a", "type": "user" }] }),
    );
    run.expect(&[]);
    event(&mut run, "session.execution.started", json!({}));
    event(
        &mut run,
        "session.inbox.delivered",
        json!({ "inboxID": "msg_meridian_a" }),
    );
    run.expect(&["started a"]);

    let mut run = ready();
    unanswered(&mut run);
    look(&mut run, false, json!({}));
    run.expect(&["unknown a"]);
    assert!(!paths(&mut run).iter().any(|path| path.ends_with("/prompt")));

    let mut run = ready();
    run.feed(json!({ "reply": "prompt:a", "failed": "unsent", "detail": "refused" }));
    run.expect(&["failed a"]);
    let mut run = ready();
    reply(&mut run, "prompt:a", 400, json!({ "message": "no" }));
    assert_eq!(failure(&run), "no (HTTP 400)");
    // It gave up waiting for it, and says nothing of what it had.
    let mut run = ready();
    reply(&mut run, "prompt:a", 408, json!({ "message": "too slow" }));
    look(&mut run, false, json!({}));
    run.expect(&["unknown a"]);
}

#[test]
fn opencode_row_that_it_cannot_read_is_no_row_that_is_missing() {
    let idle = |id: &str| json!({ "id": id, "type": "idle", "outcome": "succeeded" });
    let ends = |run: &mut Run| {
        let data = json!({ "reason": "user" });
        event_as(run, "evt_1", "session.execution.interrupted", data);
    };
    let user = |id: &str| json!({ "id": id, "type": "user" });
    // `b` was in the inbox, is there no more, and may be the row without an ID.
    for (row, expected) in [
        (json!({ "type": "user" }), &["unknown b"][..]),
        (json!({ "id": "msg_2" }), &["unknown b"]),
        (
            user("msg_2"),
            &["started ", "completed ", "refused b", "sending b"],
        ),
    ] {
        let mut run = working();
        run.input(message("b", true));
        accept(&mut run, "b");
        ends(&mut run);
        run.expect(&["sending b", "cancelled by itself"]);
        lose(&mut run);
        connect(&mut run);
        let answer = json!({ "id": "msg_3", "type": "assistant", "content": [] });
        let transcript = json!([idle("msg_4"), answer, row, idle("msg_1")]);
        look(&mut run, false, json!({ "transcript": transcript }));
        run.expect(expected);
    }

    // The text of a row is checked as that of an event is.
    for content in [
        json!([{ "type": "text" }]),
        json!([{}]),
        json!("yes"),
        json!(null),
    ] {
        let mut run = working();
        lose(&mut run);
        connect(&mut run);
        let answer = json!({ "id": "msg_1", "type": "assistant", "content": content });
        let transcript = json!([idle("msg_2"), answer, user("msg_meridian_a")]);
        look(&mut run, false, json!({ "transcript": transcript }));
        run.expect(&["error protocol_changed"]);
    }
}

#[test]
fn opencode_model_that_is_refused_fails_a_message_that_was_never_sent() {
    let mut run = Run::of(&request(SessionMode::Fresh), "");
    run.input(message("a", true));
    connect(&mut run);
    reply(&mut run, "open", 200, json!({ "data": { "id": "s" } }));
    run.input(message("b", true));
    reply(
        &mut run,
        "model:a",
        400,
        json!({ "message": "no such model" }),
    );
    run.expect(&["bound", "failed a"]);
    let asked = paths(&mut run);
    assert_eq!(asked.last().unwrap(), "POST /api/session/s/model");
    assert_eq!(asked.iter().filter(|it| it.ends_with("/model")).count(), 2);

    // The one that asked for it is withdrawn, and another took its place.
    run.input(interrupt(Some("b")));
    run.input(message("c", true));
    reply(
        &mut run,
        "model:b",
        400,
        json!({ "message": "no such model" }),
    );
    run.expect(&["withdrawn b", "failed c"]);
}

#[test]
fn opencode_message_that_failed_its_execution_is_taken_out_of_the_inbox() {
    let mut run = ready();
    accept(&mut run, "a");
    run.written();
    event(&mut run, "session.execution.started", json!({}));
    let error = json!({ "type": "unknown", "message": "Agent not found" });
    event(
        &mut run,
        "session.execution.failed",
        json!({ "error": error }),
    );
    run.expect(&[]);
    assert_eq!(
        paths(&mut run),
        ["DELETE /api/session/s/inbox/msg_meridian_a"]
    );
    // Its 204 says nothing.
    reply(&mut run, "noted:withdraw", 204, Value::Null);
    run.expect(&[]);
    event(
        &mut run,
        "session.inbox.cancelled",
        json!({ "inboxID": "msg_meridian_a" }),
    );
    assert_eq!(failure(&run), "unknown: Agent not found");

    // Without the event, a look finds it gone.
    let mut run = working();
    run.input(message("b", true));
    accept(&mut run, "b");
    event_as(
        &mut run,
        "evt_61",
        "session.execution.interrupted",
        json!({ "reason": "user" }),
    );
    run.expect(&["sending b", "cancelled by itself"]);
    lose(&mut run);
    connect(&mut run);
    look(
        &mut run,
        false,
        json!({ "transcript": [{ "id": "msg_61", "type": "idle" }] }),
    );
    run.expect(&["refused b", "sending b"]);
}

#[test]
fn opencode_repeated_model_call_tells_its_text_again() {
    let mut run = working();
    for words in ["half", "whole"] {
        event(
            &mut run,
            "session.step.started",
            json!({ "assistantMessageID": "m" }),
        );
        let text = json!({ "assistantMessageID": "m", "ordinal": 0, "text": words });
        event(&mut run, "session.text.ended", text);
        let tokens = json!({ "assistantMessageID": "m", "tokens": { "input": 1, "output": 2 } });
        event(&mut run, "session.step.failed", tokens);
    }
    assert_eq!(streamed(&run.events), "halfwhole");
    assert_eq!(run.usage(), [(1, 2), (1, 2)]);
    event(&mut run, "session.execution.succeeded", json!({}));
    run.expect(&["completed whole"]);
}

#[test]
fn opencode_says_why_an_execution_failed() {
    for (kind, data, reason) in [
        (
            "failed",
            json!({ "error": { "type": "provider.free-limit" } }),
            "out_of_quota: ",
        ),
        (
            "failed",
            json!({ "error": { "type": "provider.auth", "message": "no" } }),
            "provider.auth: no",
        ),
        ("failed", json!({}), "unknown: "),
        ("interrupted", json!({ "reason": "shutdown" }), "shutdown: "),
    ] {
        let mut run = working();
        event(&mut run, &format!("session.execution.{kind}"), data);
        assert_eq!(failure(&run), reason);
    }
}

#[test]
fn opencode_change_that_matters_not_is_reported_and_passed_over() {
    let mut run = working();
    let secret = json!({ "credentialID": "cred_1", "accountEmail": "a@b.c", "seen": 1 });
    event(&mut run, "session.novelty", secret);
    run.feed(json!({ "novelty": true }));
    let Some(Event::UnknownMessage { raw_preview, .. }) = run.events.first() else {
        panic!("{:?}", run.events);
    };
    assert!(raw_preview.contains("seen"));
    assert!(
        !raw_preview.contains("cred_1") && !raw_preview.contains("a@b.c"),
        "{raw_preview}"
    );
    event(&mut run, "session.execution.succeeded", json!({}));
    run.expect(&["reported session.novelty", "reported untyped", "completed "]);
}

#[test]
fn opencode_change_that_matters_ends_the_execution() {
    // A web page answers what isn't a route.
    let mut run = ready();
    reply(&mut run, "prompt:a", 200, json!("<!doctype html>"));
    run.expect(&["unknown a"]);

    let mut run = working();
    let text = json!({ "assistantMessageID": "m", "ordinal": 0, "words": "yes" });
    event(&mut run, "session.text.ended", text);
    event(&mut run, "session.execution.succeeded", json!({}));
    assert!(failure(&run).starts_with("protocol_changed: "));

    // An ending under a new name, told by the look that follows, or by nothing.
    let marker = json!([{ "id": "msg_1", "type": "idle", "outcome": "succeeded" }]);
    for (transcript, expected) in [
        (marker, "completed "),
        (json!([]), "error protocol_changed"),
    ] {
        let mut run = working();
        event(&mut run, "session.execution.finished", json!({}));
        look(&mut run, false, json!({ "transcript": transcript }));
        run.expect(&["reported session.execution.finished", expected]);
    }

    let mut run = working();
    event(&mut run, "session.execution.finished", json!({}));
    let page = json!("<!doctype html>");
    reply(&mut run, "look:1:active", 200, page);
    assert!(failure(&run).starts_with("protocol_changed: "));

    let mut run = working();
    event(&mut run, "session.execution.finished", json!({}));
    let outcome = json!([{ "id": "msg_1", "type": "idle", "outcome": "finished" }]);
    look(&mut run, false, json!({ "transcript": outcome }));
    assert!(failure(&run).starts_with("protocol_changed: "));
}

#[test]
fn opencode_never_waits_for_good() {
    let hour = 3_600_000;
    let wait = |run: &mut Run| {
        run.tick(1);
        run.tick(hour);
    };
    // For the stream, a new session, one to resume, a message's reply and its execution.
    for connected in [false, true] {
        for mode in [SessionMode::Fresh, SessionMode::Resume("s".into())] {
            let mut run = Run::new(HarnessKind::OpenCode, mode, false, "");
            run.input(message("a", true));
            if connected {
                connect(&mut run);
            }
            wait(&mut run);
            run.expect(&["failed a"]);
        }
    }
    let mut run = ready();
    wait(&mut run);
    run.expect(&["unknown a"]);
    let mut run = ready();
    accept(&mut run, "a");
    wait(&mut run);
    run.expect(&["unknown a"]);

    // For an interrupt, for the stream to come back, and for a look.
    let mut run = working();
    run.input(interrupt(Some("a")));
    reply(
        &mut run,
        "noted:interrupt",
        200,
        json!({ "interrupted": true }),
    );
    wait(&mut run);
    run.expect(&["error protocol_changed"]);
    let mut run = working();
    lose(&mut run);
    wait(&mut run);
    assert_eq!(
        failure(&run),
        "protocol_changed: OpenCode: its events are lost: cut"
    );
    let mut run = working();
    lose(&mut run);
    connect(&mut run);
    wait(&mut run);
    run.expect(&["error protocol_changed"]);

    // An interrupt's time doesn't begin anew with each request, nor a look's with each connection.
    let mut run = working();
    run.input(interrupt(Some("a")));
    run.tick(0);
    lose(&mut run);
    connect(&mut run);
    run.tick(29_999);
    run.expect(&[]);
    run.tick(30_000);
    run.expect(&["error protocol_changed"]);
    assert!(run.signalled);
    let mut run = working();
    for at in 0..6 {
        lose(&mut run);
        run.tick(at * 20_000);
        connect(&mut run);
    }
    run.expect(&[]);
    run.tick(120_000);
    run.expect(&["error protocol_changed"]);

    // For an answer to be taken.
    let mut run = working();
    let ask = json!({ "id": "1", "sessionID": "s", "action": "shell" });
    event(&mut run, "permission.asked", ask);
    run.answer(true);
    run.tick(0);
    event(
        &mut run,
        "session.step.started",
        json!({ "assistantMessageID": "m" }),
    );
    run.tick(120_000);
    run.expect(&["asks shell", "closed allow", "error protocol_changed"]);

    // An execution may take as long as it wants, with a message that waits for its next step.
    let mut run = working();
    run.input(message("b", true));
    accept(&mut run, "b");
    wait(&mut run);
    run.expect(&["sending b"]);
}

#[test]
fn opencode_launch_is_a_server_of_its_own_that_keeps_what_the_user_denied() {
    let mut asked = request(SessionMode::Fresh);
    asked.cli_version = Some("opencode v2.6.7".into());
    asked.lockdown = true;
    let plan = plan_launch(&asked).unwrap();
    assert_eq!(plan.args, ["serve", "--stdio", "--port", "0"]);
    assert!(matches!(plan.connection, Connection::Http(_)));
    let config = plan.env[0].1.to_str().unwrap();
    // A session's permissions, or an `ask` in here, would override a `deny` of the user's.
    let config: Value = serde_json::from_str(config).unwrap();
    assert_eq!(
        config.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["policies"]
    );
    let no_project = ("OPENCODE_CONFIG_PROJECT_DISABLE".into(), "true".into());
    assert!(plan.env.contains(&no_project));
    let refusal = |request: &LaunchRequest| plan_launch(request).unwrap_err().to_string();
    let inherited = ("OPENCODE_CONFIG_CONTENT".into(), "{}".into());
    asked.extra_env.push(inherited);
    assert!(refusal(&asked).contains("lockdown"));
    asked.lockdown = false;
    asked.cli_version = Some("opencode v2.6.6".into());
    assert!(refusal(&asked).contains("too old"));
    asked.cli_version = None;
    asked.model = Some("flash".into());
    assert!(refusal(&asked).contains("provider/model"));
    asked.model = None;
    assert!(refusal(&asked).contains("effort"));
}
