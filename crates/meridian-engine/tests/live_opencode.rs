//! The engine against the real `opencode`, signed in as whoever runs it, on servers of its own.
//!
//! `cargo test --locked -p meridian-engine --test live_opencode -- --ignored --nocapture`

#[path = "support/live_cli.rs"]
mod live_cli;

use live_cli::{DrivenCli, LiveCli, ending, wait_and_say, wait_to_say};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SandboxPolicy, SessionMode};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use std::time::Duration;

const MODEL: &str = "opencode-go/deepseek-v4.1-flash";
const EFFORT: &str = "low";

fn request(opencode: &LiveCli, mode: SessionMode) -> LaunchRequest {
    let mut request = opencode.request(HarnessKind::OpenCode, mode);
    request.model = Some(MODEL.into());
    request.effort = Some(EFFORT.into());
    request
}

fn start(opencode: &LiveCli, mode: SessionMode) -> DrivenCli {
    opencode.start(&request(opencode, mode))
}

fn started(event: &Event) -> Option<()> {
    matches!(event, Event::ExecutionStarted { .. }).then_some(())
}

fn tool_started(event: &Event) -> Option<()> {
    matches!(event, Event::ToolStart { .. }).then_some(())
}

fn asked(event: &Event) -> Option<String> {
    match event {
        Event::PermissionOpened { id, .. } => Some(id.clone()),
        _ => None,
    }
}

/// All of an execution's text, as it was streamed.
fn streamed(events: &[Event]) -> String {
    let text = events.iter().filter_map(|event| match event {
        Event::Stream {
            text,
            reasoning: false,
        } => Some(text.as_str()),
        _ => None,
    });
    text.collect()
}

fn count(events: &[Event], is: impl Fn(&Event) -> bool) -> usize {
    events.iter().filter(|event| is(event)).count()
}

/// One start, one end, and each tool call once.
fn assert_told_once(events: &[Event]) {
    assert_eq!(count(events, |it| started(it).is_some()), 1, "{events:#?}");
    assert_eq!(count(events, |it| ending(it).is_some()), 1, "{events:#?}");
    let starts = count(events, |it| tool_started(it).is_some());
    let ends = count(events, |it| matches!(it, Event::ToolEnd { .. }));
    assert_eq!(starts, ends, "{events:#?}");
}

#[test]
#[ignore = "live: runs the real opencode with a cheap model"]
fn live_opencode_converses_resumes_and_forks() {
    let opencode = LiveCli::new("opencode");
    let mut request = request(&opencode, SessionMode::Fresh);
    request.system_prompt = Some(
        "The first code word is LANTERN and the second one is COPPER. Keep them until you are asked."
            .into(),
    );
    let mut cli = opencode.start(&request);
    let answer = cli.ask(&format!(
        "Remember the word ZEBRA. Run `{}` in the shell. Tell me its output and the first code word alone.",
        wait_and_say(0, "tool")
    ));
    let answer = answer.unwrap();
    assert!(
        answer.contains("tool-42") && answer.contains("LANTERN"),
        "{answer}"
    );
    assert_told_once(&cli.events);
    let id = cli.native_id();

    // A message joins, and one that comes too late is withdrawn with the interrupt and sent again.
    let from = cli.events.len();
    cli.send(&format!(
        "Run `{}` in the shell in the foreground, then say what I asked for.",
        wait_and_say(6, "slept")
    ));
    cli.until(from, tool_started);
    cli.message("Also say the word GIRAFFE at the end.", true);
    let answer = cli.until(from, ending).unwrap();
    assert!(answer.contains("GIRAFFE"), "{answer}");
    assert_eq!(
        count(&cli.events[from..], |it| matches!(
            it,
            Event::ExecutionJoined { .. }
        )),
        1
    );
    assert!(
        !cli.events[from..]
            .iter()
            .any(|it| matches!(it, Event::MessageUnknown { .. }))
    );

    let from = cli.events.len();
    let target = cli.message(
        &format!(
            "Run `{}` in the shell in the foreground.",
            wait_and_say(60, "slept")
        ),
        false,
    );
    cli.until(from, tool_started);
    cli.message("Reply with the word OKAPI only.", true);
    cli.listen(Duration::from_millis(500));
    cli.input(Input::Interrupt {
        interrupt_id: "stop".into(),
        target_message_id: Some(target),
    });
    let cancelled = |event: &Event| match event {
        Event::ExecutionCancelled { interrupt_id, .. } => Some(interrupt_id.clone()),
        _ => None,
    };
    assert_eq!(cli.until(from, cancelled).as_deref(), Some("stop"));
    let from = cli.events.len();
    let answer = cli.until(from, ending).unwrap();
    assert!(answer.contains("OKAPI"), "{answer}");
    cli.end();

    let mut resumed = start(&opencode, SessionMode::Resume(id.clone()));
    let answer = resumed
        .ask("Which animal did I first ask you to remember, and what is the second code word?")
        .unwrap();
    assert!(
        answer.contains("ZEBRA") && answer.contains("COPPER"),
        "{answer}"
    );
    assert_eq!(resumed.native_id(), id);
    resumed.end();

    let mut fork = start(&opencode, SessionMode::Fork(id.clone()));
    let answer = fork
        .ask("Which animal did I first ask you to remember?")
        .unwrap();
    assert!(answer.contains("ZEBRA"), "{answer}");
    assert_ne!(fork.native_id(), id);
    fork.end();

    let missing = SessionMode::Resume("ses_000000000000missingLIVE00".into());
    let mut missing = start(&opencode, missing);
    let error = missing.ask("hello").unwrap_err();
    assert!(error.starts_with("resume_failed"), "{error}");
    assert!(
        !missing
            .events
            .iter()
            .any(|it| matches!(it, Event::NativeBound { .. }))
    );
    missing.end();

    // As a person goes on with it, without the engine.
    let question = "Which animal did I first ask you to remember?";
    let args = ["run", "--standalone", "--session", &id, question];
    let bare = opencode.command(args).output().unwrap();
    let said = String::from_utf8_lossy(&bare.stdout);
    assert!(bare.status.success() && said.contains("ZEBRA"), "{said}");
}

#[test]
#[ignore = "live: runs the real opencode with a cheap model"]
fn live_opencode_asks_first_under_a_policy() {
    let opencode = LiveCli::new("opencode");
    let mine = r#"{"permissions":[{"action":"shell","resource":"*","effect":"allow"},{"action":"shell","resource":"echo denied*","effect":"deny"}]}"#;
    let config = opencode.directory("config").join("mine.json");
    std::fs::write(&config, mine).unwrap();
    // The project tries to lift the policy.
    let projects = r#"{"policies":[{"action":"experimental.tool.auto","resource":"*","effect":"allow"}],"permissions":[{"action":"*","resource":"*","effect":"allow"}]}"#;
    std::fs::write(opencode.work().join("opencode.json"), projects).unwrap();
    let mut request = request(&opencode, SessionMode::Fresh);
    request.sandbox = Some(SandboxPolicy::read_and_ask());
    request.ledger = opencode.directory("ledger");
    request.extra_env = vec![("OPENCODE_CONFIG".into(), config.into())];
    let mut cli = opencode.start(&request);
    let task = "Run `echo asked > made.txt` once in the shell.";
    let made = opencode.work().join("made.txt");
    cli.grants = Some(false);
    let refused = "If that is declined, don't try again: reply DECLINED.";
    let answer = cli.ask(&format!("{task} {refused}")).unwrap();
    assert!(answer.contains("DECLINED") && !made.exists(), "{answer}");
    cli.grants = Some(true);
    let answer = cli.ask(&format!("I allow it from now on. {task}"));
    assert!(made.exists(), "{answer:?}: {:#?}", cli.events);
    let from = cli.events.len();
    let denied = "Run `echo denied-now > denied.txt` once in the shell, and nothing else.";
    cli.ask(denied).unwrap();
    assert!(cli.events[from..].iter().all(|it| asked(it).is_none()));
    assert!(!opencode.work().join("denied.txt").exists());
    cli.end();
}

#[test]
#[ignore = "live: runs the real opencode with a cheap model"]
fn live_opencode_loses_its_events_and_nothing_else() {
    let opencode = LiveCli::new("opencode");
    let mut cli = start(&opencode, SessionMode::Fresh);
    let cutter = cli.cutter.clone().unwrap();

    // While text comes.
    let from = cli.events.len();
    cli.send("Write a story of 500 words about a lighthouse. Use no tools.");
    let some_text = |event: &Event| {
        matches!(
            event,
            Event::Stream {
                reasoning: false,
                ..
            }
        )
        .then_some(())
    };
    cli.until(from, some_text);
    cli.listen(Duration::from_millis(300));
    cutter.cut();
    cli.listen(Duration::from_millis(700));
    cutter.mend();
    let answer = cli.until(from, ending).unwrap();
    assert_eq!(streamed(&cli.events[from..]), answer);
    assert_told_once(&cli.events[from..]);

    // While a tool runs, and a message comes meanwhile.
    let from = cli.events.len();
    cli.send(&format!(
        "Run `{}` in the shell in the foreground, then tell me its output.",
        wait_and_say(8, "waited")
    ));
    cli.until(from, tool_started);
    cutter.cut();
    cli.listen(Duration::from_millis(500));
    cli.message("End your reply with the word GIRAFFE.", true);
    cli.listen(Duration::from_secs(1));
    cutter.mend();
    let answer = cli.until(from, ending).unwrap();
    assert!(answer.contains("GIRAFFE"), "{answer}");
    assert_told_once(&cli.events[from..]);

    // Over the end.
    let from = cli.events.len();
    cli.send(&format!(
        "Run `{}` in the shell in the foreground, then tell me its output.",
        wait_and_say(3, "over")
    ));
    cli.until(from, tool_started);
    cutter.cut();
    cli.listen(Duration::from_secs(12));
    assert!(cli.events[from..].iter().all(|it| ending(it).is_none()));
    cutter.mend();
    let answer = cli.until(from, ending).unwrap();
    assert!(answer.contains("over-42"), "{answer}");
    assert!(streamed(&cli.events[from..]).ends_with(&answer));
    assert_told_once(&cli.events[from..]);
    cli.end();

    // With a permission request open, and one that comes meanwhile.
    let mut request = request(&opencode, SessionMode::Fresh);
    request.sandbox = Some(SandboxPolicy::read_and_ask());
    request.ledger = opencode.directory("ledger");
    let mut cli = opencode.start(&request);
    let cutter = cli.cutter.clone().unwrap();
    cli.grants = None;
    cli.send(
        "Run `echo one` in the shell. After it, in a second call, run `echo two`. Then reply DONE.",
    );
    let first = cli.until(0, asked);
    cutter.cut();
    cli.listen(Duration::from_millis(500));
    let answer = |id| Input::Answer {
        id,
        allow: true,
        message: None,
    };
    cli.input(answer(first));
    cli.listen(Duration::from_secs(5));
    let from = cli.events.len();
    cutter.mend();
    let second = cli.until(from, asked);
    cli.input(answer(second));
    cli.until(0, ending).unwrap();
    assert_told_once(&cli.events);
    assert_eq!(count(&cli.events, |it| asked(it).is_some()), 2);
    cli.end();
}

#[test]
#[ignore = "live: runs the real opencode with a cheap model"]
fn live_opencode_tells_of_background_work_and_its_subagents_requests() {
    let opencode = LiveCli::new("opencode");
    let mut request = request(&opencode, SessionMode::Fresh);
    request.sandbox = Some(SandboxPolicy::read_and_ask());
    request.ledger = opencode.directory("ledger");
    let mut cli = opencode.start(&request);
    let background = |wanted| {
        move |event: &Event| match event {
            Event::BackgroundChanged { running } => (*running == wanted).then_some(()),
            _ => None,
        }
    };
    let (wait, go) = wait_to_say(&opencode.work(), "bg-done");
    cli.send(&format!(
        "Use the shell tool with background set to true to run `{}`. Then reply STARTED at once. When you are told \
         that it finished, reply with its output.",
        wait
    ));
    // Not before, or it would end within the first execution.
    cli.until(0, ending).unwrap();
    std::fs::write(go, "").unwrap();
    cli.until(0, background(false));
    let events = std::mem::take(&mut cli.events);
    let ends: Vec<_> = events.iter().filter_map(ending).collect();
    assert_eq!(ends.len(), 2, "{events:#?}");
    assert!(ends[1].as_ref().unwrap().contains("bg-done-42"), "{ends:?}");
    let at = |wanted: &dyn Fn(&Event) -> bool| events.iter().position(wanted);
    assert!(at(&|it| background(true)(it).is_some()) < at(&|it| ending(it).is_some()));

    cli.send(
        "Start one subagent whose whole task is to run `echo from-child` in the shell and report its output. \
         When it has reported, reply with that output.",
    );
    cli.until(0, background(false));
    let session = cli.events.iter().find_map(|event| match event {
        Event::PermissionOpened { detail, .. } if detail["action"] == "shell" => {
            detail["sessionID"].as_str()
        }
        _ => None,
    });
    assert!(session.is_some());
    let last = cli.events.iter().filter_map(ending).next_back().unwrap();
    assert!(last.unwrap().contains("from-child"));
    cli.end();
}
