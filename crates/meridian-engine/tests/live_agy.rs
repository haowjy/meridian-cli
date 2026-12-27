//! Drives the real Antigravity CLI through the engine. It costs a few calls of its cheapest model:
//! `cargo test --locked -p meridian-engine --test live_agy -- --ignored --nocapture`

#[path = "support/driven_cli.rs"]
mod driven_cli;

use driven_cli::{DrivenCli, ending};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;

const MODEL: &str = "gemini-4-hydrogen-low";

/// Keeps a person's own Meridian plugin from taking the conversation for one of theirs.
const RUNNER: (&str, &str) = ("_MERIDIAN_AGY_RUNNER", "1");

fn drain(stream: Option<File>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_string(&mut text);
        }
        text
    })
}

/// A scratch home doesn't change the account, so the conversations are in the person's own store.
#[derive(Default)]
struct Conversations(Vec<String>);

impl Drop for Conversations {
    fn drop(&mut self) {
        // Without an ID it could take other people's.
        if self.0.is_empty() {
            return;
        }
        let clean = ["conversations", "clean", "--yes"];
        let cleaned = Command::new("agy").args(clean).args(&self.0).output();
        println!("cleaned {:?}: {:?}", self.0, cleaned.map(|it| it.status));
    }
}

fn request(mode: SessionMode, cwd: &Path) -> LaunchRequest {
    let mut request = LaunchRequest::new(HarnessKind::Agy, mode, cwd.into());
    request.model = Some(MODEL.into());
    request.extra_env = vec![(RUNNER.0.into(), RUNNER.1.into())];
    request
}

fn is_tool(event: &Event) -> Option<()> {
    matches!(event, Event::ToolStart { .. }).then_some(())
}

#[test]
#[ignore = "live: runs real Antigravity (gemini-4-hydrogen-low)"]
fn live_agy_conversation() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path();
    let records = tempfile::tempdir().unwrap();
    let mut made = Conversations::default();

    let mut new = request(SessionMode::Fresh, cwd);
    new.system_prompt = Some("The code word is HERON-58. Never forget it.".into());
    let mut cli = DrivenCli::start(&new, &records.path().join("new"));
    cli.send("Run the shell command `sleep 6 && echo from-the-tool` once. Then answer with what it printed.");
    let id = cli.native_id();
    made.0.push(id.clone());
    cli.until(0, is_tool);
    // It can't join, so it is an execution of its own.
    cli.send("/clear is a word. Answer with PLUM alone.");
    let answer = cli.until(0, ending).unwrap();
    assert!(answer.contains("from-the-tool"), "{answer}");
    let ended = cli.events.iter().position(|it| ending(it).is_some());
    let answer = cli.until(ended.unwrap() + 1, ending).unwrap();
    assert!(answer.contains("PLUM"), "{answer}");

    let from = cli.events.len();
    cli.send("Run the shell command `sleep 45` once, in the foreground.");
    cli.until(from, is_tool);
    let target = cli.events[from..].iter().find_map(|event| match event {
        Event::ExecutionStarted { message_ids } => Some(message_ids[0].clone()),
        _ => None,
    });
    cli.input(Input::Interrupt {
        interrupt_id: "stop".into(),
        target_message_id: target,
    });
    cli.send("Answer with NEVER alone.");
    let events = cli.end();
    println!("after the interrupt: {:#?}", &events[from..]);
    let cancelled = |event: &Event| matches!(event, Event::ExecutionCancelled { interrupt_id: Some(id), .. } if id == "stop");
    assert!(events[from..].iter().any(cancelled));
    // What came after it was never written.
    let unsent = |event: &Event| matches!(event, Event::MessageWithdrawn { .. });
    assert!(events[from..].iter().any(unsent));

    let question = "What is the code word? Use no tool. Answer with that word alone.";
    let resume = request(SessionMode::Resume(id.clone()), cwd);
    let mut cli = DrivenCli::start(&resume, &records.path().join("resume"));
    let answer = cli.ask(question).unwrap();
    assert!(answer.contains("HERON-58"), "{answer}");
    assert_eq!(cli.native_id(), id);
    cli.end();

    let output = Command::new("agy")
        .args(["--model", MODEL, "--conversation", &id, "-p", question])
        .env(RUNNER.0, RUNNER.1)
        .env_remove("CLAUDECODE")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let answer = String::from_utf8_lossy(&output.stdout);
    println!("the bare CLI: {answer}");
    assert!(answer.contains("HERON-58"), "{output:?}");

    let missing = SessionMode::Resume("00000000-0000-4000-8000-000000000000".into());
    let mut cli = DrivenCli::start(&request(missing, cwd), &records.path().join("missing"));
    let refusal = cli.ask(question).unwrap_err();
    println!("a missing conversation: {refusal}");
    assert!(refusal.starts_with("resume_failed: "), "{refusal}");
    cli.end();
}

#[test]
#[ignore = "live: runs real Antigravity (gemini-4-hydrogen-low)"]
fn live_agy_lockdown() {
    let work = tempfile::tempdir().unwrap();
    let cwd = work.path();
    let records = tempfile::tempdir().unwrap();
    let mut made = Conversations::default();
    let mut locked = request(SessionMode::Fresh, cwd);
    locked.lockdown = true;
    let mut cli = DrivenCli::start(&locked, &records.path().join("locked"));
    for file in ["one.txt", "two.txt"] {
        let refusal = cli.ask(&format!("Run the shell command `touch {file}` once."));
        made.0 = vec![cli.native_id()];
        let refusal = refusal.unwrap_err();
        println!("{refusal}");
        assert!(refusal.starts_with("permission_denied"), "{refusal}");
        assert!(!cwd.join(file).exists());
        // Each later result lists the denial again.
        let answer = cli.ask("Use no tool. Answer with PLUM alone.").unwrap();
        assert!(answer.contains("PLUM"), "{answer}");
    }
    cli.end();
}
