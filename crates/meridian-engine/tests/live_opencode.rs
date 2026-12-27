//! The engine against the real `opencode`, signed in as whoever runs it, on servers of its own.
//!
//! `cargo test --locked -p meridian-engine --test live_opencode -- --ignored --nocapture`

#[path = "support/driven_cli.rs"]
mod driven_cli;

use driven_cli::{DrivenCli, ending};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use serde_json::Value;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::thread::JoinHandle;
use std::time::Duration;
use tempfile::TempDir;

const MODEL: &str = "opencode-go/deepseek-v4.1-flash";
const EFFORT: &str = "low";

fn drain(stream: Option<File>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stream.unwrap().read_to_string(&mut text);
        text
    })
}

struct Place {
    records: TempDir,
    work: TempDir,
}

impl Place {
    fn new() -> Self {
        let [records, work] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        Self { records, work }
    }

    fn request(&self, mode: SessionMode) -> LaunchRequest {
        let work = self.work.path().canonicalize().unwrap();
        let mut request = LaunchRequest::new(HarnessKind::OpenCode, mode, work);
        request.model = Some(MODEL.into());
        request.effort = Some(EFFORT.into());
        request
    }

    fn start(&self, request: &LaunchRequest) -> DrivenCli {
        let count = self.records.path().read_dir().unwrap().count();
        DrivenCli::start(request, &self.records.path().join(count.to_string()))
    }

    fn fresh(&self) -> DrivenCli {
        self.start(&self.request(SessionMode::Fresh))
    }
}

/// Its sessions are in the store of whoever runs this.
impl Drop for Place {
    fn drop(&mut self) {
        let opencode = |args: &[&str]| {
            let mut command = Command::new("opencode");
            command.args(["session", "--standalone"]).args(args);
            command.current_dir(self.work.path()).output().unwrap()
        };
        let listed = opencode(&["list", "--format", "json"]).stdout;
        let sessions: Vec<Value> = serde_json::from_slice(&listed).unwrap_or_default();
        let here = self.work.path().canonicalize().unwrap();
        for session in sessions {
            if session["directory"].as_str().map(Path::new) == Some(&here) {
                let id = session["id"].as_str().unwrap();
                println!("deleted {id}: {}", opencode(&["delete", id]).status);
            }
        }
    }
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
    let place = Place::new();
    let mut request = place.request(SessionMode::Fresh);
    request.system_prompt = Some("Begin every reply with the word MARMOT.".into());
    let mut cli = place.start(&request);
    let answer = cli.ask(
        "Remember the word ZEBRA. Run `echo tool-$((40+2))` in the shell and tell me its output.",
    );
    let answer = answer.unwrap();
    assert!(
        answer.contains("tool-42") && answer.contains("MARMOT"),
        "{answer}"
    );
    assert_told_once(&cli.events);
    let id = cli.native_id();

    // A message joins, and one that comes too late is withdrawn with the interrupt and sent again.
    let from = cli.events.len();
    cli.send(
        "Run `sleep 6; echo slept` in the shell in the foreground, then say what I asked for.",
    );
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
    let target = cli.message("Run `sleep 60` in the shell in the foreground.", false);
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

    let mut resumed = place.start(&place.request(SessionMode::Resume(id.clone())));
    let answer = resumed
        .ask("Which animal did I first ask you to remember?")
        .unwrap();
    assert!(
        answer.contains("ZEBRA") && answer.contains("MARMOT"),
        "{answer}"
    );
    assert_eq!(resumed.native_id(), id);
    resumed.end();

    let mut fork = place.start(&place.request(SessionMode::Fork(id.clone())));
    let answer = fork
        .ask("Which animal did I first ask you to remember?")
        .unwrap();
    assert!(answer.contains("ZEBRA"), "{answer}");
    assert_ne!(fork.native_id(), id);
    fork.end();

    let missing = SessionMode::Resume("ses_000000000000missingLIVE00".into());
    let mut missing = place.start(&place.request(missing));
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
    let bare = Command::new("opencode")
        .args(["run", "--standalone", "--session", &id])
        .arg("Which animal did I first ask you to remember?")
        .current_dir(place.work.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&bare.stdout);
    assert!(bare.status.success() && said.contains("ZEBRA"), "{said}");
}

#[test]
#[ignore = "live: runs the real opencode with a cheap model"]
fn live_opencode_asks_first_under_a_lockdown() {
    let place = Place::new();
    let mine = r#"{"permissions":[{"action":"shell","resource":"*","effect":"allow"},{"action":"shell","resource":"echo denied*","effect":"deny"}]}"#;
    write(place.records.path(), "mine.json", mine);
    // The project tries to lift the lockdown.
    let projects = r#"{"policies":[{"action":"experimental.tool.auto","resource":"*","effect":"allow"}],"permissions":[{"action":"*","resource":"*","effect":"allow"}]}"#;
    write(place.work.path(), "opencode.json", projects);
    let mut request = place.request(SessionMode::Fresh);
    request.lockdown = true;
    let mine = place.records.path().join("mine.json");
    request.extra_env = vec![("OPENCODE_CONFIG".into(), mine.into())];
    let mut cli = place.start(&request);
    let task = "Run `echo asked-$((40+2)) > made.txt` once in the shell. If that is declined, don't try again: reply DECLINED.";
    let made = place.work.path().join("made.txt");
    cli.grants = Some(false);
    let answer = cli.ask(task).unwrap();
    assert!(answer.contains("DECLINED") && !made.exists(), "{answer}");
    cli.grants = Some(true);
    cli.ask("Now it is allowed: run it.").unwrap();
    assert!(made.exists());
    let from = cli.events.len();
    let denied = "Run `echo denied-now > denied.txt` once in the shell, and nothing else.";
    cli.ask(denied).unwrap();
    assert!(cli.events[from..].iter().all(|it| asked(it).is_none()));
    assert!(!place.work.path().join("denied.txt").exists());
    cli.end();
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

#[test]
#[ignore = "live: runs the real opencode with a cheap model"]
fn live_opencode_loses_its_events_and_nothing_else() {
    let place = Place::new();
    let mut cli = place.fresh();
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
    cli.send("Run `sleep 8; echo waited` in the shell in the foreground, then tell me its output.");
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
    cli.send("Run `sleep 3; echo over` in the shell in the foreground, then tell me its output.");
    cli.until(from, tool_started);
    cutter.cut();
    cli.listen(Duration::from_secs(12));
    assert!(cli.events[from..].iter().all(|it| ending(it).is_none()));
    cutter.mend();
    let answer = cli.until(from, ending).unwrap();
    assert!(answer.contains("over"), "{answer}");
    assert!(streamed(&cli.events[from..]).ends_with(&answer));
    assert_told_once(&cli.events[from..]);
    cli.end();

    // With a permission request open, and one that comes meanwhile.
    let mut request = place.request(SessionMode::Fresh);
    request.lockdown = true;
    let mut cli = place.start(&request);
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
    let place = Place::new();
    let mut request = place.request(SessionMode::Fresh);
    request.lockdown = true;
    let mut cli = place.start(&request);
    let background = |wanted| {
        move |event: &Event| match event {
            Event::BackgroundChanged { running } => (*running == wanted).then_some(()),
            _ => None,
        }
    };
    cli.send(
        "Use the shell tool with background set to true to run `sleep 6; echo bg-done`. Then reply STARTED at \
         once. When you are told that it finished, reply with its output.",
    );
    cli.until(0, background(false));
    let events = std::mem::take(&mut cli.events);
    let ends: Vec<_> = events.iter().filter_map(ending).collect();
    assert_eq!(ends.len(), 2, "{events:#?}");
    assert!(ends[1].as_ref().unwrap().contains("bg-done"), "{ends:?}");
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
