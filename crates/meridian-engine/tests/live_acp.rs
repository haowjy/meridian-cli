//! Drives real programs that speak ACP. Skipped by default, since it needs each one installed and signed in,
//! and uses its cheapest model: `cargo test --locked --test live_acp -- --ignored --nocapture`

#[path = "support/driven_cli.rs"]
mod driven_cli;

use driven_cli::{DrivenCli, ending};
use meridian_engine::adapter::{AcpProgram, HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

fn drain(stream: Option<File>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut text);
        }
        String::from_utf8_lossy(&text).into_owned()
    })
}

struct Agent {
    name: &'static str,
    args: &'static [&'static str],
    model: &'static str,
    /// Beside the test's own environment.
    env: Vec<(OsString, OsString)>,
    account: Option<(&'static str, PathBuf)>,
    /// Ask in this session without the engine, as a person would. The session's ID and the question follow.
    bare: &'static [&'static str],
    /// Delete this session, where it isn't in a scratch directory. Its ID follows.
    delete: &'static [&'static str],
    /// Where it keeps a directory for each one that it worked in, there too.
    projects: Option<PathBuf>,
}

/// Deletes the sessions that a test saved in the person's own account.
struct Sessions<'a> {
    agent: &'a Agent,
    cwd: PathBuf,
    ids: Vec<String>,
}

impl Agent {
    fn command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(self.name);
        command.args(args).current_dir(cwd).stdin(Stdio::null());
        command.envs(self.env.iter().map(|(name, value)| (name, value)));
        command.envs(self.account.iter().map(|(name, value)| (name, value)));
        command
    }
}

impl Drop for Sessions<'_> {
    fn drop(&mut self) {
        for id in self.ids.iter().filter(|_| !self.agent.delete.is_empty()) {
            let args = [self.agent.delete, &[id]].concat();
            let deleted = self.agent.command(&self.cwd, &args).output();
            println!("{}: deleted {id}: {deleted:?}", self.agent.name);
        }
        if let Some(projects) = &self.agent.projects {
            let project = self.cwd.to_string_lossy().replace('/', "%2F");
            let _ = fs::remove_dir_all(projects.join(project));
        }
    }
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

fn drive(agent: &Agent) {
    let name = agent.name;
    if Command::new(name).arg("--version").output().is_err() {
        println!("{name} isn't installed, skipping");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let cwd = scratch.path().join("work");
    fs::create_dir(&cwd).unwrap();
    let cwd = fs::canonicalize(cwd).unwrap();
    let mut sessions = Sessions {
        agent,
        cwd: cwd.clone(),
        ids: Vec::new(),
    };

    let start = |mode, record: &str, model: &str| {
        let mut request = LaunchRequest::new(HarnessKind::Acp, mode, cwd.clone());
        request.model = Some(model.into());
        request.effort = Some("low".into());
        request.system_prompt = Some("The code word is HERON-58. Remember it.".into());
        request.extra_env = agent.env.clone();
        request.account_dir = agent.account.as_ref().map(|(_, dir)| dir.clone());
        request.cli_path = Some(name.into());
        request.acp = Some(AcpProgram {
            args: agent.args.iter().map(OsString::from).collect(),
            account_variable: agent.account.as_ref().map(|(name, _)| (*name).into()),
        });
        DrivenCli::start(&request, &scratch.path().join(record))
    };

    // A reply with a tool call, whose permission is given.
    let mut cli = start(SessionMode::Fresh, "fresh", agent.model);
    cli.send("Run the shell command `echo ran-$((40+2))` and answer with its output alone.");
    sessions.ids.push(cli.native_id());
    let answer = cli.until(0, ending).unwrap();
    assert!(answer.contains("ran-42"), "{name}: {answer}");
    for kind in ["asks", "tool ends", "counts"] {
        let seen = cli.events.iter().any(|event| match event {
            Event::PermissionOpened { .. } => kind == "asks",
            Event::ToolEnd { is_error, .. } => kind == "tool ends" && !is_error,
            Event::ResponseCompleted { .. } => kind == "counts",
            _ => false,
        });
        println!("[LIVE] {name}: {kind}: {seen}");
        assert!(seen || kind == "counts", "{name}: no {kind}");
    }

    // A second message while it works waits for the end.
    let from = cli.events.len();
    cli.send("Run the shell command `sleep 5; echo first-$((1+1))`, wait for it, and answer with its output alone.");
    cli.until(from, is_tool_start);
    cli.send("Answer with the word SECOND alone.");
    let mut endings = Vec::new();
    let mut at = from;
    while endings.len() < 2 {
        endings.push(cli.until(at, ending).unwrap());
        at += cli.events[at..]
            .iter()
            .position(|it| ending(it).is_some())
            .unwrap()
            + 1;
    }
    println!("[LIVE] {name}: one after the other: {endings:?}");
    assert!(endings[0].contains("first-2"), "{name}: {endings:?}");
    assert!(endings[1].contains("SECOND"), "{name}: {endings:?}");

    // An interrupt of a tool, and one that comes right after the message.
    for wait in [true, false] {
        let from = cli.events.len();
        cli.send("Run the shell command `sleep 90`, wait for it, and answer with DONE alone.");
        if wait {
            cli.until(from, is_tool_start);
            cli.listen(Duration::from_secs(1));
        }
        let asked = Instant::now();
        interrupt_last(&mut cli);
        let ended = cli.until(from, ending);
        println!(
            "[LIVE] {name}: interrupted: {ended:?} after {:?}",
            asked.elapsed()
        );
        assert_eq!(ended, Err("cancelled".into()), "{name}");
    }

    // A refusal, after which the conversation goes on. The command must not have run.
    cli.grants = Some(false);
    let refused = cli.ask(
        "Run the shell command `echo x > refused.txt`. If you may not, answer with REFUSED alone.",
    );
    println!("[LIVE] {name}: refused: {refused:?}");
    let denied =
        |it: &Event| matches!(it, Event::PermissionClosed { decision, .. } if decision == "deny");
    assert!(cli.events.iter().any(denied), "{name}: it didn't ask");
    assert!(!cwd.join("refused.txt").exists(), "{name}");
    let answer = cli.ask("Use no tool. Answer with the word ALIVE alone.");
    assert!(answer.unwrap().contains("ALIVE"), "{name}");
    let unknown = cli.events.iter().filter_map(|event| match event {
        Event::UnknownMessage { kind, .. } => Some(kind),
        _ => None,
    });
    println!("[LIVE] {name}: unknown: {:?}", unknown.collect::<Vec<_>>());
    cli.end();

    let question = "What is the code word? Use no tool. Answer with that word alone.";
    let id = sessions.ids[0].clone();
    let mut cli = start(SessionMode::Resume(id.clone()), "resumed", agent.model);
    let answer = cli.ask(question).unwrap();
    println!("[LIVE] {name}: resumed: {answer:?}");
    assert!(answer.contains("HERON-58"), "{name}: {answer}");
    assert_eq!(cli.native_id(), id);
    cli.end();

    let args = agent.bare.iter().map(|it| match *it {
        "ID" => id.as_str(),
        "QUESTION" => question,
        other => other,
    });
    let bare = agent.command(&cwd, &args.collect::<Vec<_>>());
    let output = { bare }.output().unwrap();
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
        let mut cli = start(mode, expected.trim_end_matches(": "), model);
        let refusal = cli.ask(question).unwrap_err();
        println!("[LIVE] {name}: {refusal}");
        assert!(refusal.starts_with(expected), "{name}: {refusal}");
        cli.end();
    }
}

#[test]
#[ignore = "live: drives real OpenCode (deepseek-v4.1-flash)"]
fn live_acp_opencode() {
    // Its sign-in is in the database that holds its sessions too. Its settings aren't.
    let config = tempfile::tempdir().unwrap();
    fs::create_dir(config.path().join("opencode")).unwrap();
    let settings = config.path().join("opencode/opencode.json");
    fs::write(settings, r#"{"permission":{"*":"ask"}}"#).unwrap();
    drive(&Agent {
        name: "opencode",
        args: &["acp"],
        model: "opencode-go/deepseek-v4.1-flash",
        env: vec![("XDG_CONFIG_HOME".into(), config.path().into())],
        account: None,
        bare: &["run", "--standalone", "--session", "ID", "QUESTION"],
        delete: &["session", "delete", "--standalone"],
        projects: None,
    });
}

#[test]
#[ignore = "live: drives real Antigravity (gemini-4-hydrogen, low)"]
fn live_acp_agy() {
    // Its sign-in is in the system's keyring.
    let home = tempfile::tempdir().unwrap();
    drive(&Agent {
        name: "agy",
        args: &["acp"],
        model: "gemini-4-hydrogen",
        env: vec![("HOME".into(), home.path().into())],
        account: None,
        bare: &[
            "-p",
            "QUESTION",
            "--model",
            "gemini-4-hydrogen-low",
            "--conversation",
            "ID",
        ],
        delete: &[],
        projects: None,
    });
}

#[test]
#[ignore = "live: drives real Grok (low reasoning)"]
fn live_acp_grok() {
    // With the person's own home it takes Claude Code's permissions and hooks from there. Its sign-in is
    // renewed by replacing the file, so its own directory stays the person's.
    let own = std::env::var_os("GROK_HOME").map(PathBuf::from);
    let own = own.unwrap_or_else(|| std::env::home_dir().unwrap().join(".grok"));
    let home = tempfile::tempdir().unwrap();
    drive(&Agent {
        name: "grok",
        args: &["agent", "--no-leader", "stdio"],
        model: "grok-4.7",
        env: vec![("HOME".into(), home.path().into())],
        projects: Some(own.join("sessions")),
        account: Some(("GROK_HOME", own)),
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
        delete: &["sessions", "delete"],
    });
}
