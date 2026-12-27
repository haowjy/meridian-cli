//! A real Pi, driven by the engine. It costs a fraction of a cent on DeepSeek's cheapest model, and needs that
//! key in the person's own Pi: `cargo test --locked --test live_pi -- --ignored --nocapture`

#[path = "support/driven_cli.rs"]
mod driven_cli;

use driven_cli::{DrivenCli, ending};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use std::fs::{self, File};
use std::io::Read;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::Duration;

const MODEL: &str = "deepseek/deepseek-flash";

/// It asks before every command.
const GATE: &str = r#"export default function (pi) {
  pi.on("tool_call", async (event, ctx) => {
    if (event.toolName !== "bash") return;
    const allowed = await ctx.ui.confirm("Allow bash?", String(event.input.command));
    if (!allowed) return { block: true, reason: "The user refused this command" };
  });
}
"#;

const SKILL: &str = "---\nname: probe-skill\ndescription: Says what a probe is.\n---\n\nA probe.\n";

fn drain(stream: Option<File>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_string(&mut text);
        }
        text
    })
}

fn message(id: &str, text: &str) -> Input {
    Input::Message {
        id: id.into(),
        text: text.into(),
        may_join: true,
    }
}

fn started_tool(event: &Event) -> Option<()> {
    matches!(event, Event::ToolStart { .. }).then_some(())
}

#[test]
#[ignore = "live: runs real Pi sessions on DeepSeek"]
fn live_pi() {
    let own = std::env::home_dir().unwrap().join(".pi/agent/auth.json");
    let program = if cfg!(windows) { "pi.cmd" } else { "pi" };
    let installed = Command::new(program).arg("--version").output();
    if installed.is_err() || !own.exists() {
        println!("[LIVE] pi isn't installed or not signed in, skipping");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let directory = |name: &str| {
        let path = root.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    };
    let (account, work, elsewhere) = (directory("pi"), directory("work"), directory("elsewhere"));
    let skill = directory("probe-skill");
    fs::write(skill.join("SKILL.md"), SKILL).unwrap();
    fs::write(root.join("gate.ts"), GATE).unwrap();
    // A copy, since only API keys are used, which Pi doesn't renew.
    fs::copy(own, account.join("auth.json")).unwrap();

    let mut request = LaunchRequest::new(HarnessKind::Pi, SessionMode::Fresh, work.clone());
    request.model = Some(MODEL.into());
    request.effort = Some("off".into());
    request.account_dir = Some(account.clone());
    request.system_prompt = Some("The first code word is HERON-58.".into());
    request.skills = vec![skill];
    request.extensions = vec![root.join("gate.ts")];
    request.lockdown = true;
    let records = directory("records");
    let start =
        |request: &LaunchRequest, record: &str| DrivenCli::start(request, &records.join(record));

    let mut pi = start(&request, "fresh");
    pi.input(message(
        "allowed",
        "The second code word is WALNUT-7. Run `echo $PI_SESSION_ID` with bash. Answer with its output alone.",
    ));
    let answer = pi.until(0, ending).unwrap();
    let native_id = pi.native_id();
    assert!(answer.contains(&native_id), "{answer}");

    let from = pi.events.len();
    pi.grants = Some(false);
    pi.input(message(
        "refused",
        "Run `echo refused-run` with bash once. If it fails, answer REFUSED.",
    ));
    let answer = pi.until(from, ending).unwrap();
    assert!(answer.contains("REFUSED"), "{answer}");
    let blocked = |event: &Event| matches!(event, Event::ToolEnd { is_error: true, .. });
    assert!(pi.events[from..].iter().any(blocked));
    pi.grants = Some(true);

    let from = pi.events.len();
    pi.input(message(
        "first",
        "Run `sleep 5` with bash, then answer DONE.",
    ));
    pi.until(from, started_tool);
    pi.input(message(
        "second",
        "Also put the word BANANA in your answer.",
    ));
    let answer = pi.until(from, ending).unwrap();
    let message_ids = vec!["second".to_owned()];
    assert!(pi.events[from..].contains(&Event::ExecutionJoined { message_ids }));
    assert!(answer.contains("BANANA"), "{answer}");

    let from = pi.events.len();
    pi.input(message(
        "long",
        "Run `sleep 40` with bash, then answer DONE.",
    ));
    pi.until(from, started_tool);
    pi.listen(Duration::from_secs(1));
    // It is in Pi's queue when the interrupt comes, and is sent again after it.
    pi.input(message(
        "late",
        "Answer with the word AFTERWARDS alone. Use no tool.",
    ));
    pi.input(Input::Interrupt {
        interrupt_id: "stop".into(),
        target_message_id: Some("long".into()),
    });
    let by = pi.until(from, |event| match event {
        Event::ExecutionCancelled { interrupt_id, .. } => Some(interrupt_id.clone()),
        _ => None,
    });
    assert_eq!(by.as_deref(), Some("stop"));
    let answer = pi.until(from, |event| match event {
        Event::ExecutionCompleted { text } => Some(text.clone()),
        _ => None,
    });
    assert!(answer.contains("AFTERWARDS"), "{answer}");

    // Pi would hold an interrupt until somebody answers its extension.
    let from = pi.events.len();
    pi.grants = None;
    pi.input(message("asks", "Run `echo never-run` with bash."));
    pi.until(from, |event| {
        matches!(event, Event::PermissionOpened { .. }).then_some(())
    });
    pi.input(Input::Interrupt {
        interrupt_id: "stop asking".into(),
        target_message_id: Some("asks".into()),
    });
    assert_eq!(pi.until(from, ending), Err("cancelled".into()));
    pi.end();

    // The first is in the system prompt, which Pi doesn't save, and the second in the conversation.
    let question = "What are both code words? Use no tool. Answer with them alone.";
    let knows_both = |answer: &str| answer.contains("HERON-58") && answer.contains("WALNUT-7");
    let resumed = LaunchRequest {
        mode: SessionMode::Resume(native_id.clone()),
        ..request.clone()
    };
    let mut pi = start(&resumed, "resumed");
    assert!(knows_both(&pi.ask(question).unwrap()));
    assert_eq!(pi.native_id(), native_id);
    pi.end();

    let forked = LaunchRequest {
        mode: SessionMode::Fork(native_id.clone()),
        ..request.clone()
    };
    let mut pi = start(&forked, "forked");
    assert!(knows_both(&pi.ask(question).unwrap()));
    assert_ne!(pi.native_id(), native_id);
    pi.end();

    let bare = Command::new(program)
        .env("PI_CODING_AGENT_DIR", &account)
        .current_dir(&work)
        .args([
            "-p",
            "--model",
            MODEL,
            "--thinking",
            "off",
            "--session",
            &native_id,
        ])
        .arg("What is the second code word? Use no tool. Answer with it alone.")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let answer = String::from_utf8_lossy(&bare.stdout);
    assert!(answer.contains("WALNUT-7"), "{bare:?}");

    let missing = "01a2b98e-0000-7000-8000-000000000000".to_owned();
    let mut lost_skill = request.clone();
    lost_skill.skills = vec![root.join("no-such-skill")];
    for (record, request, reason) in [
        (
            "resume-of-missing",
            LaunchRequest {
                mode: SessionMode::Resume(missing.clone()),
                ..request.clone()
            },
            "resume_failed: ",
        ),
        (
            "resume-from-elsewhere",
            LaunchRequest {
                cwd: elsewhere,
                ..resumed
            },
            "resume_failed: ",
        ),
        (
            "fork-of-missing",
            LaunchRequest {
                mode: SessionMode::Fork(missing),
                ..request.clone()
            },
            "fork_failed: ",
        ),
        ("missing-skill", lost_skill, "handshake_failed: "),
    ] {
        let mut pi = start(&request, record);
        let refusal = pi.ask(question).unwrap_err();
        println!("[LIVE] {record}: {refusal}");
        assert!(refusal.starts_with(reason), "{record}: {refusal}");
        pi.end();
    }
}
