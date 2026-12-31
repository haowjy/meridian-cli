//! Drives real programs that speak ACP. Skipped by default, since it needs each one installed and signed in,
//! and uses its cheapest model: `cargo test --locked --test live_acp -- --ignored --nocapture`

#[path = "support/live_cli.rs"]
mod live_cli;

use live_cli::{DrivenCli, LiveCli, ending, wait_and_say, wait_to_say};
use meridian_engine::adapter::{AcpProgram, HarnessKind, SessionMode};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use std::ffi::OsString;
use std::fs;
use std::time::{Duration, Instant};

struct Agent {
    name: &'static str,
    args: &'static [&'static str],
    model: &'static str,
    /// Ask in this session without the engine, as a person would. The session's ID and the question follow.
    bare: &'static [&'static str],
}

fn is_tool_start(event: &Event) -> Option<()> {
    matches!(event, Event::ToolStart { .. }).then_some(())
}

fn interrupt_last(cli: &mut DrivenCli) {
    let sent = cli.events.iter().rev().find_map(|event| match event {
        Event::MessageSending { id } => Some(id.clone()),
        _ => None,
    });
    cli.input(Input::Interrupt {
        interrupt_id: "the-interrupt".into(),
        target_message_id: sent,
    });
}

fn drive(agent: &Agent, cli: &LiveCli) {
    let name = agent.name;
    let start = |mode, model: &str| {
        let mut request = cli.request(HarnessKind::Acp, mode);
        request.model = Some(model.into());
        request.policy.effort = Some("low".into());
        request.system_prompt = Some("The code word is HERON-58. Remember it.".into());
        request.cli_path = Some(name.into());
        request.acp = Some(AcpProgram {
            args: agent.args.iter().map(OsString::from).collect(),
            account_variable: cli.account.as_ref().map(|(name, _)| (*name).into()),
        });
        cli.start(&request)
    };

    // A reply with a tool call, whose permission is given.
    let mut driven = start(SessionMode::Fresh, agent.model);
    // A model can work out what `wait_and_say` prints, and then runs nothing.
    let (command, go) = wait_to_say(&cli.work(), "ran");
    fs::write(go, "").unwrap();
    driven.send(&format!(
        "Run the shell command `{command}` and answer with its output alone."
    ));
    let id = driven.native_id();
    let answer = driven.until(0, ending).unwrap();
    assert!(answer.contains("ran-42"), "{name}: {answer}");
    for kind in ["asks", "tool ends", "counts"] {
        let seen = driven.events.iter().any(|event| match event {
            Event::PermissionOpened { .. } => kind == "asks",
            Event::ToolEnd { is_error, .. } => kind == "tool ends" && !is_error,
            Event::ResponseCompleted { .. } => kind == "counts",
            _ => false,
        });
        println!("[LIVE] {name}: {kind}: {seen}");
        let is_there = seen || kind == "counts";
        assert!(is_there, "{name}: no {kind}: {:?}", driven.events);
    }

    // A second message while it works waits for the end.
    let from = driven.events.len();
    driven.send(&format!(
        "Run the shell command `{}`, wait for it, and answer with its output alone.",
        wait_and_say(5, "first")
    ));
    driven.until(from, is_tool_start);
    driven.send("Answer with the word SECOND alone.");
    let mut endings = Vec::new();
    let mut at = from;
    while endings.len() < 2 {
        endings.push(driven.until(at, ending).unwrap());
        at += driven.events[at..]
            .iter()
            .position(|it| ending(it).is_some())
            .unwrap()
            + 1;
    }
    println!("[LIVE] {name}: one after the other: {endings:?}");
    assert!(endings[0].contains("first-42"), "{name}: {endings:?}");
    assert!(endings[1].contains("SECOND"), "{name}: {endings:?}");

    // An interrupt of a tool, and one that comes right after the message.
    for wait in [true, false] {
        let from = driven.events.len();
        driven.send(&format!(
            "Run the shell command `{}`, wait for it, and answer with DONE alone.",
            wait_and_say(90, "slept")
        ));
        if wait {
            driven.until(from, is_tool_start);
            driven.listen(Duration::from_secs(1));
        }
        let asked = Instant::now();
        interrupt_last(&mut driven);
        let ended = driven.until(from, ending);
        println!(
            "[LIVE] {name}: interrupted: {ended:?} after {:?}",
            asked.elapsed()
        );
        assert_eq!(ended, Err("cancelled".into()), "{name}");
    }

    // A refusal, after which the conversation goes on. The command must not have run.
    driven.grants = Some(false);
    let refused = driven.ask(
        "Run the shell command `echo x > refused.txt`. If you may not, answer with REFUSED alone.",
    );
    println!("[LIVE] {name}: refused: {refused:?}");
    let denied =
        |it: &Event| matches!(it, Event::PermissionClosed { decision, .. } if decision == "deny");
    assert!(driven.events.iter().any(denied), "{name}: it didn't ask");
    assert!(!cli.work().join("refused.txt").exists(), "{name}");
    let answer = driven.ask("Use no tool. Answer with the word ALIVE alone.");
    assert!(answer.unwrap().contains("ALIVE"), "{name}");
    let unknown = driven.events.iter().filter_map(|event| match event {
        Event::UnknownMessage { kind, .. } => Some(kind),
        _ => None,
    });
    println!("[LIVE] {name}: unknown: {:?}", unknown.collect::<Vec<_>>());
    driven.end();

    let question = "What is the code word? Use no tool. Answer with that word alone.";
    let mut driven = start(SessionMode::Resume(id.clone()), agent.model);
    let answer = driven.ask(question).unwrap();
    println!("[LIVE] {name}: resumed: {answer:?}");
    assert!(answer.contains("HERON-58"), "{name}: {answer}");
    assert_eq!(driven.native_id(), id);
    driven.end();

    let args = agent.bare.iter().map(|it| match *it {
        "ID" => id.as_str(),
        "QUESTION" => question,
        other => other,
    });
    let output = cli.command(args).output().unwrap();
    let answer = String::from_utf8_lossy(&output.stdout);
    println!("[LIVE] {name}: bare: {:?}", answer.trim());
    assert!(answer.contains("HERON-58"), "{name}: {output:?}");

    let missing = match id.split_once('_') {
        Some((prefix, rest)) => format!("{prefix}_{}", "0".repeat(rest.len())),
        None => "00000000-1111-4222-8333-444444444444".into(),
    };
    for (mode, model, expected) in [
        (SessionMode::Resume(missing), agent.model, "resume_failed: "),
        // Of a fresh one the engine tells no ID to delete it by.
        (
            SessionMode::Resume(id),
            "no-such-model",
            "setting_refused: ",
        ),
    ] {
        let mut driven = start(mode, model);
        let refusal = driven.ask(question).unwrap_err();
        println!("[LIVE] {name}: {refusal}");
        assert!(refusal.starts_with(expected), "{name}: {refusal}");
        driven.end();
    }
}

#[test]
#[ignore = "live: drives real OpenCode (deepseek-v4.1-flash)"]
fn live_acp_opencode() {
    let mut cli = LiveCli::new("opencode");
    // Without the person's own settings, which may allow what this has to be asked for.
    let config = cli.directory("config");
    fs::create_dir(config.join("opencode")).unwrap();
    let settings = config.join("opencode/opencode.json");
    fs::write(settings, r#"{"permission":{"*":"ask"}}"#).unwrap();
    cli.env.push(("XDG_CONFIG_HOME".into(), config.into()));
    let agent = Agent {
        name: "opencode",
        args: &["acp"],
        model: "opencode-go/deepseek-v4.1-flash",
        bare: &["run", "--standalone", "--session", "ID", "QUESTION"],
    };
    drive(&agent, &cli);
}

#[test]
#[ignore = "live: drives real Antigravity (gemini-4-hydrogen, low)"]
fn live_acp_agy() {
    let agent = Agent {
        name: "agy",
        args: &["acp"],
        model: "gemini-4-hydrogen",
        bare: &[
            "-p",
            "QUESTION",
            "--model",
            "gemini-4-hydrogen-low",
            "--conversation",
            "ID",
        ],
    };
    drive(&agent, &LiveCli::new("agy"));
}

#[test]
#[ignore = "live: drives real Grok (low reasoning)"]
fn live_acp_grok() {
    let agent = Agent {
        name: "grok",
        args: &["agent", "--no-leader", "stdio"],
        model: "grok-4.7",
        bare: &[
            "-m",
            "grok-4.7",
            "--reasoning-effort",
            "low",
            "-p",
            "QUESTION",
            "--resume",
            "ID",
        ],
    };
    drive(&agent, &LiveCli::new("grok"));
}
