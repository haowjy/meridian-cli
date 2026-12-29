//! `spawn --fork` of real coding CLIs, through a daemon of its own.
//!
//! Run with: `cargo test --locked -p meridian --test live_forks -- --ignored --nocapture --test-threads 1`

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "../../meridian-engine/tests/support/live_cli.rs"]
mod live_cli;

use home::Home;
use live_cli::LiveCli;
use meridian::wire::{LogEvent, LogLine, Status, ThreadState};
use meridian_engine::events::HarnessEvent;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(240);
const QUESTION: &str = "What is the code word that you know from the conversation? Use no tool. Answer with that word alone.";

struct Forks {
    live: LiveCli,
    home: Home,
}

impl Forks {
    fn run(&self, args: &[&str]) -> String {
        let mut command = self.home.command(args);
        // The CLI that these tests run in may be one of them.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("CLAUDE_CODE_") {
                command.env_remove(name);
            }
        }
        command.envs(self.live.env.iter().cloned());
        command.envs(self.live.account.iter().cloned());
        let output = command.current_dir(self.live.work()).output().unwrap();
        let (said, problem) = (home::text(&output.stdout), home::text(&output.stderr));
        assert!(output.status.success(), "{args:?}: {problem}\n{said}");
        if problem.contains("Warning") {
            println!("[LIVE] {}: {problem}", self.live.name);
        }
        said
    }

    fn end(&self, handle: &str) -> ThreadState {
        let begun = Instant::now();
        loop {
            let state = self.home.show(handle);
            if state.ended {
                assert_eq!(state.status, Status::Ok, "{state:?}");
                return state;
            }
            assert!(begun.elapsed() < LIMIT, "{state:?}");
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    fn events(&self, handle: &str, process: u32) -> Vec<HarnessEvent> {
        let projects = fs::read_dir(self.home.state().join("projects")).unwrap();
        let log = |project: PathBuf| {
            let log = format!("threads/{handle}/procs/{process}.log");
            fs::read_to_string(project.join(log)).ok()
        };
        let log = projects.flatten().find_map(|it| log(it.path())).unwrap();
        let events = log.lines().map(|line| serde_json::from_str(line).unwrap());
        let events = events.filter_map(|line: LogLine| match line.event {
            LogEvent::Harness(event) => Some(event),
            _ => None,
        });
        events.collect()
    }

    /// Input, cache read and cache write of each model call.
    fn usage(&self, handle: &str, process: u32) -> Vec<[u64; 3]> {
        let events = self.events(handle, process).into_iter();
        let usage = events.filter_map(|event| match event {
            HarnessEvent::ResponseCompleted {
                input_tokens,
                cache_read_tokens,
                cache_write_tokens,
                ..
            } => Some([input_tokens, cache_read_tokens, cache_write_tokens]),
            _ => None,
        });
        usage.collect()
    }
}

/// `bare` resumes the session `ID` without Meridian to ask it `QUESTION`.
fn check(live: LiveCli, agent: &[&str], bare: &[&str]) {
    let name = live.name;
    let mut home = Home::new();
    // `agy` runs commands in a sandbox of its own, which shows them nothing of the person's home but where it works.
    let program = home
        .root
        .path()
        .join(format!("meridian-next{}", std::env::consts::EXE_SUFFIX));
    fs::copy(&home.program, &program).unwrap();
    home.program = program;
    let forks = Forks { live, home };
    let salt = forks.home.root.path().display().to_string();
    let facts = (0..400).map(|it| format!("Record {it} of {salt} holds {}.", it * 7919 % 1009));
    let facts = facts.collect::<Vec<_>>().join("\n");
    let prompt = format!("{facts}\nThe code word is HERON-58. Remember it. Answer with OK alone.");
    let begin = ["spawn", "--bg", "--harness", name, "--prompt", &prompt];
    let parent = forks.run(&[&begin[..], agent].concat());
    let before = forks.end(&parent);
    println!(
        "[LIVE] {name} parent: input, cache read, cache write {:?}",
        forks.usage(&parent, 1)
    );

    let fork = |prompt: &str| {
        let handle = forks.run(&["spawn", "--bg", "--fork", &parent, "--prompt", prompt]);
        let state = forks.end(&handle);
        let usage = forks.usage(&handle, 1);
        println!("[LIVE] {name} {handle}: {:?}, {usage:?}", state.report);
        assert_ne!(state.native_id, before.native_id);
        state
    };
    let idle = fork(QUESTION);
    assert!(idle.report.contains("HERON-58"), "{idle:?}");

    // One that the agent makes of itself, while its command goes on.
    let asks = "Use no tool. First answer with one word: has the tool call that you were copied in FAILED, or is it \
        still RUNNING in the original? Then write the code word that you know from the conversation.";
    let (name_of_it, command, script) = match cfg!(windows) {
        true => (
            "fork.ps1",
            "powershell -NoProfile -ExecutionPolicy Bypass -File fork.ps1",
            format!(
                "meridian spawn --fork --bg --prompt '{asks}'\nStart-Sleep 25\necho FINISHED-$(40+2)\n"
            ),
        ),
        false => (
            "fork.sh",
            "sh fork.sh",
            format!(
                "meridian spawn --fork --bg --prompt '{asks}'\nsleep 25\necho FINISHED-$((40+2))\n"
            ),
        ),
    };
    fs::write(forks.live.work().join(name_of_it), script).unwrap();
    let task = format!(
        "Run this exact shell command once, in the foreground, with a time limit of 120 seconds, and wait for it: \
         {command}\nThen answer with the last line that it printed."
    );
    forks.run(&["message", &parent, &task]);
    let after = forks.end(&parent);
    println!(
        "[LIVE] {name} parent: {:?}, {:?}",
        after.report,
        forks.usage(&parent, 2)
    );
    // Not its last reply where the fork's report came after it.
    let has_waited = forks.events(&parent, 2).into_iter().any(|event| {
        matches!(event, HarnessEvent::ExecutionCompleted { text } if text.contains("FINISHED-42"))
    });
    assert!(has_waited, "{after:?}");
    assert_eq!(after.native_id, before.native_id);
    let own = forks.end("p3");
    println!(
        "[LIVE] {name} p3 of itself: {:?}, {:?}",
        own.report,
        forks.usage("p3", 1)
    );
    assert_eq!(own.forked_from.as_ref(), Some(&parent));
    assert!(
        own.report.contains("RUNNING") && !own.report.contains("FAILED"),
        "{own:?}"
    );
    assert!(own.report.contains("HERON-58"), "{own:?}");

    for state in [&idle, &own] {
        let native_id = state.native_id.as_deref().unwrap();
        let asked = bare.iter().map(|it| match *it {
            "ID" => native_id,
            "QUESTION" => QUESTION,
            other => other,
        });
        let output = forks.live.command(asked).output().unwrap();
        let answer = home::text(&output.stdout);
        println!("[LIVE] {name} bare resume of {native_id}: {answer:?}");
        assert!(answer.contains("HERON-58"), "{output:?}");
    }
}

#[test]
#[ignore = "live: forks real Claude (haiku) spawns"]
fn live_claude_forks() {
    let agent = [
        "--model",
        "haiku",
        "--arg",
        "--allowedTools",
        "--arg",
        "Bash",
    ];
    check(
        LiveCli::new("claude"),
        &agent,
        &["-p", "--model", "haiku", "--resume", "ID", "QUESTION"],
    );
}

#[test]
#[ignore = "live: forks real Codex spawns"]
fn live_codex_forks() {
    let live = LiveCli::new("codex");
    let (_, account) = live.account.as_ref().unwrap();
    let config = "model = \"gpt-5.6-luna\"\nmodel_reasoning_effort = \"low\"\napproval_policy = \"never\"\n\
        sandbox_mode = \"danger-full-access\"\n";
    fs::write(account.join("config.toml"), config).unwrap();
    check(
        live,
        &[],
        &["exec", "resume", "--skip-git-repo-check", "ID", "QUESTION"],
    );
}

#[test]
#[ignore = "live: forks real Pi spawns"]
fn live_pi_forks() {
    let model = "deepseek/deepseek-flash";
    check(
        LiveCli::new("pi"),
        &["--model", model],
        &["-p", "--model", model, "--session", "ID", "QUESTION"],
    );
}

#[test]
#[ignore = "live: forks real OpenCode spawns"]
fn live_opencode_forks() {
    let model = "opencode-go/deepseek-v4.1-flash";
    let bare = [
        "run",
        "--standalone",
        "--model",
        model,
        "--session",
        "ID",
        "QUESTION",
    ];
    check(LiveCli::new("opencode"), &["--model", model], &bare);
}

#[test]
#[ignore = "live: forks real Antigravity spawns"]
fn live_agy_forks() {
    let model = "gemini-4-hydrogen-low";
    let bare = ["--model", model, "--conversation", "ID", "-p", "QUESTION"];
    check(LiveCli::new("agy"), &["--model", model], &bare);
}
