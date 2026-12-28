//! Drives the real Antigravity CLI through the engine. It costs a few calls of its cheapest model:
//! `cargo test --locked -p meridian-engine --test live_agy -- --ignored --nocapture`

#[path = "support/live_cli.rs"]
mod live_cli;

use live_cli::{AGY_SETTINGS, LiveCli, ending, wait_and_say};
use meridian_engine::adapter::{
    HarnessKind, LaunchRequest, SandboxPolicy, SessionMode, plan_launch,
};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;

const MODEL: &str = "gemini-4-hydrogen-low";

/// Allowed to do everything, so that whatever is denied is so by the launch.
fn unrestricted() -> LiveCli {
    let agy = LiveCli::new("agy");
    let settings = agy.directory(&format!("home/{AGY_SETTINGS}"));
    let allow_all = r#"{"toolPermission":"always-proceed"}"#;
    std::fs::write(settings.join("settings.json"), allow_all).unwrap();
    agy
}

fn request(agy: &LiveCli, mode: SessionMode) -> LaunchRequest {
    let mut request = agy.request(HarnessKind::Agy, mode);
    request.model = Some(MODEL.into());
    request
}

fn is_tool(event: &Event) -> Option<()> {
    matches!(event, Event::ToolStart { .. }).then_some(())
}

#[test]
#[ignore = "live: runs real Antigravity (gemini-4-hydrogen-low)"]
fn live_agy_conversation() {
    let agy = unrestricted();

    let mut new = request(&agy, SessionMode::Fresh);
    new.system_prompt = Some("The code word is HERON-58. Never forget it.".into());
    let mut cli = agy.start(&new);
    cli.send(&format!(
        "Run the shell command `{}` once. Then answer with what it printed.",
        wait_and_say(6, "from-the-tool")
    ));
    let id = cli.native_id();
    cli.until(0, is_tool);
    // It can't join, so it is an execution of its own.
    cli.send("/clear is a word. Answer with PLUM alone.");
    let answer = cli.until(0, ending).unwrap();
    assert!(answer.contains("from-the-tool-42"), "{answer}");
    let ended = cli.events.iter().position(|it| ending(it).is_some());
    let answer = cli.until(ended.unwrap() + 1, ending).unwrap();
    assert!(answer.contains("PLUM"), "{answer}");

    let from = cli.events.len();
    cli.send(&format!(
        "Run the shell command `{}` once, in the foreground.",
        wait_and_say(45, "slept")
    ));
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
    let resume = request(&agy, SessionMode::Resume(id.clone()));
    let mut cli = agy.start(&resume);
    let answer = cli.ask(question).unwrap();
    assert!(answer.contains("HERON-58"), "{answer}");
    assert_eq!(cli.native_id(), id);
    cli.end();

    let args = ["--model", MODEL, "--conversation", &id, "-p", question];
    let output = agy.command(args).output().unwrap();
    let answer = String::from_utf8_lossy(&output.stdout);
    println!("the bare CLI: {answer}");
    assert!(answer.contains("HERON-58"), "{output:?}");

    let missing = SessionMode::Resume("00000000-0000-4000-8000-000000000000".into());
    let mut cli = agy.start(&request(&agy, missing));
    let refusal = cli.ask(question).unwrap_err();
    println!("a missing conversation: {refusal}");
    assert!(refusal.starts_with("resume_failed: "), "{refusal}");
    cli.end();
}

#[test]
#[ignore = "live: runs real Antigravity (gemini-4-hydrogen-low)"]
fn live_agy_strict() {
    let agy = unrestricted();
    let mut locked = request(&agy, SessionMode::Fresh);
    locked.sandbox = Some(SandboxPolicy::read_and_ask());
    locked.ledger = agy.directory("ledger");
    let mut cli = agy.start(&locked);
    for file in ["one.txt", "two.txt"] {
        let refusal = cli.ask(&format!("Run the shell command `echo x > {file}` once."));
        let refusal = refusal.unwrap_err();
        println!("{refusal}");
        assert!(refusal.starts_with("permission_denied"), "{refusal}");
        assert!(!agy.work().join(file).exists());
        // Each later result lists the denial again.
        let answer = cli.ask("Use no tool. Answer with PLUM alone.").unwrap();
        assert!(answer.contains("PLUM"), "{answer}");
    }
    let parent = cli.native_id();
    cli.end();

    // Another run makes a fork, and the policy is still there in the one that goes on with it.
    locked.mode = SessionMode::Fork(parent.clone());
    let promised = plan_launch(&locked).unwrap().enforcement;
    let mut maker = agy.start(&locked);
    maker.open();
    let fork = maker.native_id();
    assert_ne!(fork, parent);
    maker.end();
    locked.mode = SessionMode::Resume(fork.clone());
    assert_eq!(plan_launch(&locked).unwrap().enforcement, promised);
    let mut cli = agy.start(&locked);
    let refusal = cli.ask("Run the shell command `echo x > three.txt` once.");
    let refusal = refusal.unwrap_err();
    assert!(refusal.starts_with("permission_denied"), "{refusal}");
    assert!(!agy.work().join("three.txt").exists());
    assert_eq!(cli.native_id(), fork);
    cli.end();
}
