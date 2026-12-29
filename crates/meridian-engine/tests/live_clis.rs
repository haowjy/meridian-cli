//! Live checks against real coding CLIs (`claude`, `codex`, `opencode`, `pi`, `agy`).
//!
//! Skipped by default so CI and normal `cargo test` never spend tokens or require installed CLIs.
//! Run with: `cargo test --locked --test live_clis -- --ignored --nocapture`

#[path = "support/live_cli.rs"]
mod live_cli;

use live_cli::{LiveCli, drain, ending};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SandboxPolicy, SessionMode};
use meridian_engine::events::HarnessEvent;
use meridian_engine::{
    AttemptSpec, CleanupOutcome, CliStdio, LaunchMode, RunningCli, cleanup_attempt,
    resolve_executable, start_cli,
};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const OS: &str = std::env::consts::OS;

fn wait_for_pid_file(path: &Path, timeout: Duration) -> Option<u32> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path)
            && let Ok(pid) = text.trim().parse::<u32>()
            && pid > 0
        {
            return Some(pid);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(handle, 0) != WAIT_OBJECT_0;
        CloseHandle(handle);
        alive
    }
}

fn wait_pid_gone(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    !pid_alive(pid)
}

#[test]
#[ignore = "live: runs installed CLIs with --version (zero tokens)"]
fn live_version_and_contain_all_clis() {
    let names = ["claude", "codex", "opencode", "pi", "agy", "grok"];
    let missing = names.iter().filter(|name| {
        let found = resolve_executable(Path::new(name), None);
        println!("[LIVE {OS}] {name}: {found:?}");
        found.is_err()
    });
    let missing: Vec<_> = missing.collect();
    for name in names.iter().filter(|name| !missing.contains(name)) {
        let dir = tempfile::tempdir().unwrap();
        let attempt_id = format!("live-ver-{name}");
        let record_path = dir.path().join("attempt.json");
        let (mut cli, stdio) = start_cli(AttemptSpec {
            attempt_id: attempt_id.clone(),
            record_path: record_path.clone(),
            program: name.into(),
            args: vec!["--version".into()],
            cwd: Some(dir.path().canonicalize().unwrap()),
            env: std::env::vars_os().collect(),
            mode: LaunchMode::Contained,
            mount_points: Default::default(),
            own_files: None,
            stdin_piped: false,
            stdout_piped: true,
            stderr_piped: true,
        })
        .unwrap();
        let mut out = String::new();
        if let Some(mut stdout) = stdio.stdout {
            let _ = stdout.read_to_string(&mut out);
        }
        let exit = cli.end(None, Duration::from_secs(10)).unwrap();
        assert_eq!(exit.code, Some(0), "{name} --version failed: {exit:?}");
        let cleanup = cleanup_attempt(&attempt_id, &record_path, Duration::from_secs(5)).unwrap();
        assert!(
            matches!(
                cleanup,
                CleanupOutcome::Clean {
                    cli_was_alive: false,
                    ..
                }
            ),
            "{name} cleanup unexpected: {cleanup:?}"
        );
        println!(
            "[LIVE {OS}] {name} --version ok: {} (pid={})",
            out.lines().next().unwrap_or("").trim(),
            cli.record().pid
        );
    }
    assert!(missing.is_empty(), "not found here: {missing:?}");
}

/// Launch inputs for a long-command live CLI scenario.
struct LiveCliLaunch {
    args: Vec<OsString>,
    stdin_line: Option<String>,
}

/// Start a CLI whose prompt makes it run a long command, and wait for that command's PID.
fn start_long_command(
    live: &LiveCli,
    attempt_id: &str,
    record_path: &Path,
    launch: LiveCliLaunch,
    pid_file: &Path,
) -> (RunningCli, u32) {
    let (mut cli, stdio) = start_cli(AttemptSpec {
        attempt_id: attempt_id.to_owned(),
        record_path: record_path.to_owned(),
        program: live.name.into(),
        args: launch.args,
        cwd: Some(live.work()),
        env: live.environment(),
        mode: LaunchMode::Contained,
        mount_points: Default::default(),
        own_files: None,
        stdin_piped: true,
        stdout_piped: true,
        stderr_piped: true,
    })
    .unwrap();
    let CliStdio {
        mut stdin,
        stdout,
        stderr,
    } = stdio;
    let (stdout, stderr) = (drain(stdout), drain(stderr));
    if let Some(line) = launch.stdin_line
        && let Some(mut s) = stdin.take()
    {
        let _ = s.write_all(line.as_bytes());
        let _ = s.flush();
    }
    // `claude -p`, `codex exec`, and `agy -p '' --input-format stream-json` proceed once stdin ends.
    drop(stdin);
    let Some(tool_pid) = wait_for_pid_file(pid_file, Duration::from_secs(45)) else {
        let _ = cli.end(None, Duration::from_secs(2));
        let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
        panic!("{attempt_id}: no tool PID file.\nstdout: {stdout}\nstderr: {stderr}");
    };
    assert!(pid_alive(tool_pid), "{attempt_id}: tool already dead");
    (cli, tool_pid)
}

/// A command that writes its PID and then runs until `release_file` exists, a minute at most, in
/// quotes every shell here reads alike: Bash, zsh and PowerShell.
fn long_command(pid_file: &Path, release_file: &Path) -> String {
    // Node takes forward slashes on Windows, where a shell may eat the others.
    let [pid_file, release_file] = [pid_file, release_file].map(|path| {
        let path = path.display().to_string();
        if cfg!(windows) {
            path.replace('\\', "/")
        } else {
            path
        }
    });
    format!(
        "node -e \"const fs=require('fs'); fs.writeFileSync(process.argv[1], String(process.pid)); \
         setInterval(()=>{{if(fs.existsSync(process.argv[2]))process.exit(0)}},100); \
         setTimeout(()=>process.exit(0),60000)\" \"{pid_file}\" \"{release_file}\""
    )
}

/// Let the tool end by itself. Its number came from a file a model's command wrote, so it is never
/// signalled.
fn release_tool(tool_pid: u32, release_file: &Path) -> bool {
    File::create(release_file).unwrap();
    wait_pid_gone(tool_pid, Duration::from_secs(5))
}

fn run_long_command_scenarios(label: &'static str, make_launch: impl Fn(&str) -> LiveCliLaunch) {
    let live = LiveCli::new(label);
    // Scenario A: Living CLI running a long tool -> cli.end(2s) kills BOTH CLI and tool.
    {
        let dir = live.directory("tool_end");
        let pid_file = dir.join("pid");
        let release_file = dir.join("release");
        let launch = make_launch(&long_command(&pid_file, &release_file));
        let attempt_id = format!("live-{label}-end");
        let (mut cli, tool_pid) =
            start_long_command(&live, &attempt_id, &live.record(), launch, &pid_file);
        let cli_pid = cli.record().pid;
        let exit = cli.end(None, Duration::from_secs(2)).unwrap();
        let cli_gone = wait_pid_gone(cli_pid, Duration::from_secs(5));
        let tool_gone = wait_pid_gone(tool_pid, Duration::from_secs(5));
        println!(
            "[LIVE {OS}] {label} Scenario A (end living CLI): cli_pid={cli_pid} gone={cli_gone}, tool_pid={tool_pid} gone={tool_gone}, exit={exit:?}"
        );
        if !tool_gone {
            release_tool(tool_pid, &release_file);
        }
        assert!(cli_gone, "{label} CLI survived end()");
        assert!(tool_gone, "{label} tool {tool_pid} survived end()");
    }

    // Scenario B (Windows): kill the program that holds the job -> the job takes CLI and tool along.
    #[cfg(windows)]
    {
        let dir = live.directory("tool_owner");
        let pid_file = dir.join("pid");
        let release_file = dir.join("release");
        let launch = make_launch(&long_command(&pid_file, &release_file));
        let attempt_id = format!("live-{label}-owner");
        let record_path = live.record();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_fake_cli"));
        cmd.arg("run-owner")
            .arg(&record_path)
            .arg(&attempt_id)
            .arg(live.name)
            .args(launch.args)
            .env_clear()
            .envs(live.environment())
            .current_dir(live.work());
        if let Some(line) = launch.stdin_line {
            cmd.env("FAKE_CLI_OWNER_STDIN", line);
        }
        let mut owner = cmd.spawn().unwrap();
        let tool_pid = wait_for_pid_file(&pid_file, Duration::from_secs(45));
        let record = meridian_engine::read_attempt(&record_path);
        let running = tool_pid.is_some_and(pid_alive);
        owner.kill().unwrap();
        owner.wait().unwrap();
        let tool_pid = tool_pid.expect("Scenario B: tool PID file never appeared");
        assert!(running, "{label} tool {tool_pid} already dead");
        let Ok(meridian_engine::AttemptFile::Started(record)) = record else {
            panic!("Scenario B: no record of the CLI: {record:?}");
        };
        let cli_gone = wait_pid_gone(record.pid, Duration::from_secs(5));
        let tool_gone = wait_pid_gone(tool_pid, Duration::from_secs(5));
        let outcome = cleanup_attempt(&attempt_id, &record_path, Duration::from_secs(5)).unwrap();
        println!(
            "[LIVE {OS}] {label} Scenario B (kill the job's owner): cli_pid={} gone={cli_gone}, tool_pid={tool_pid} gone={tool_gone}, cleanup={outcome:?}",
            record.pid
        );
        if !tool_gone {
            release_tool(tool_pid, &release_file);
        }
        assert!(cli_gone, "{label} CLI survived its job's owner");
        assert!(
            tool_gone,
            "{label} tool {tool_pid} survived its job's owner"
        );
        assert!(matches!(
            outcome,
            CleanupOutcome::Clean {
                cli_was_alive: false,
                ..
            }
        ));
    }

    // Scenario B (Unix): Hard-kill CLI alone while long tool runs -> tool keeps running,
    // cleanup_attempt returns Clean and lists tool via MERIDIAN_ATTEMPT_ID without killing it.
    #[cfg(unix)]
    {
        let dir = live.directory("tool_kill");
        let pid_file = dir.join("pid");
        let release_file = dir.join("release");
        let launch = make_launch(&long_command(&pid_file, &release_file));
        let attempt_id = format!("live-{label}-hardkill");
        let record_path = live.record();
        let (cli, tool_pid) =
            start_long_command(&live, &attempt_id, &record_path, launch, &pid_file);
        let cli_pid = cli.record().pid;
        // Hard-kill ONLY the CLI process itself and reap it directly (without running end(),
        // which would kill its descendants). Forget `cli` so Drop doesn't waitpid/kill again.
        // SAFETY: it is this program's own child and not collected yet, so the number is still its.
        unsafe { libc::kill(cli_pid as libc::pid_t, libc::SIGKILL) };
        let mut status: libc::c_int = 0;
        let reaped = unsafe { libc::waitpid(cli_pid as libc::pid_t, &mut status, 0) };
        assert_eq!(
            reaped, cli_pid as libc::pid_t,
            "failed to reap CLI {cli_pid}"
        );
        std::mem::forget(cli);
        assert!(wait_pid_gone(cli_pid, Duration::from_secs(5)));

        let tool_alive_after_cli_kill = pid_alive(tool_pid);
        let outcome = cleanup_attempt(&attempt_id, &record_path, Duration::from_secs(5)).unwrap();
        // Some CLIs' tools die with them, and one that is dying still has its number for a moment.
        let tool_alive_after_cleanup = !wait_pid_gone(tool_pid, Duration::from_secs(1));
        let tool_released = release_tool(tool_pid, &release_file);
        println!(
            "[LIVE {OS}] {label} Scenario B (hard-kill CLI alone): tool_pid={tool_pid} alive_after_cli_kill={tool_alive_after_cli_kill}, alive_after_cleanup={tool_alive_after_cleanup}, cleanup={outcome:?}"
        );
        match outcome {
            CleanupOutcome::Clean {
                cli_was_alive,
                killed,
                leftovers,
                leftovers_may_be_incomplete,
            } => {
                assert!(!cli_was_alive);
                assert_eq!(
                    killed, 0,
                    "cleanup must never kill anything when CLI is already gone"
                );
                let found = leftovers.iter().any(|l| l.pid == tool_pid);
                println!(
                    "[LIVE {OS}] {label} Scenario B: tool found in leftovers={found}, may_be_incomplete={leftovers_may_be_incomplete}"
                );
                if tool_alive_after_cleanup {
                    if cfg!(target_os = "linux") {
                        assert!(
                            found,
                            "on Linux, MERIDIAN_ATTEMPT_ID must find the surviving tool {tool_pid}; leftovers={leftovers:?}"
                        );
                    } else if cfg!(target_os = "macos") {
                        assert!(
                            found || leftovers_may_be_incomplete,
                            "on macOS, tool must be listed or may_be_incomplete must be true"
                        );
                    }
                }
            }
            other => panic!("expected Clean, got {other:?}"),
        }
        assert!(
            tool_released,
            "{label} tool {tool_pid} outlived its release"
        );
    }
}

#[test]
#[ignore = "live: runs real Claude (haiku) with a long shell tool"]
fn live_claude_long_command_end_and_hard_kill() {
    run_long_command_scenarios("claude", |command| {
        let prompt = format!(
            "Run this exact command using Bash right now and do not explain: {}",
            command
        );
        LiveCliLaunch {
            args: vec![
                "-p".into(),
                "--model".into(),
                "haiku".into(),
                "--dangerously-skip-permissions".into(),
                "--max-turns".into(),
                "2".into(),
                prompt.into(),
            ],
            stdin_line: None,
        }
    });
}

#[test]
#[ignore = "live: runs real Codex (low reasoning) with a long shell tool"]
fn live_codex_long_command_end_and_hard_kill() {
    run_long_command_scenarios("codex", |command| {
        let prompt = format!("Run this exact shell command right now: {}", command);
        let model =
            std::env::var("MERIDIAN_LIVE_CODEX_MODEL").unwrap_or_else(|_| "gpt-6-luna".to_owned());
        LiveCliLaunch {
            args: vec![
                "exec".into(),
                "--skip-git-repo-check".into(),
                "--dangerously-bypass-approvals-and-sandbox".into(),
                "-m".into(),
                model.into(),
                "-c".into(),
                "model_reasoning_effort=\"low\"".into(),
                prompt.into(),
            ],
            stdin_line: None,
        }
    });
}

#[test]
#[ignore = "live: runs real Antigravity (gemini-4-hydrogen-low) with a long shell tool"]
fn live_agy_long_command_end_and_hard_kill() {
    run_long_command_scenarios("agy", |command| {
        let prompt = format!(
            "Run this exact shell command right now and do not explain: {}",
            command
        );
        let model = std::env::var("MERIDIAN_LIVE_AGY_MODEL")
            .unwrap_or_else(|_| "gemini-4-hydrogen-low".to_owned());
        let stdin_line = format!(
            "{}\n",
            serde_json::json!({
                "event": "user",
                "message": {
                    "role": "user",
                    "content": prompt,
                }
            })
        );
        LiveCliLaunch {
            args: vec![
                "-p".into(),
                "".into(),
                "--input-format".into(),
                "stream-json".into(),
                "--output-format".into(),
                "stream-json".into(),
                "--model".into(),
                model.into(),
                "--effort".into(),
                "low".into(),
                "--dangerously-skip-permissions".into(),
            ],
            stdin_line: Some(stdin_line),
        }
    });
}

#[test]
#[ignore = "live: runs a real OpenCode server (zero tokens)"]
fn live_opencode_serve_stdio() {
    let live = LiveCli::new("opencode");
    let record_path = live.record();
    let mut env = live.environment();
    env.retain(|(name, _)| name != "OPENCODE_SERVER_PASSWORD");
    env.push(("OPENCODE_SERVER_PASSWORD".into(), "test-pw".into()));
    let (mut cli, mut stdio) = start_cli(AttemptSpec {
        attempt_id: "live-opencode-serve".into(),
        record_path: record_path.clone(),
        program: live.name.into(),
        args: ["serve", "--stdio", "--port", "0"].map(Into::into).to_vec(),
        cwd: Some(live.work()),
        env,
        mode: LaunchMode::Contained,
        mount_points: Default::default(),
        own_files: None,
        stdin_piped: true,
        stdout_piped: true,
        stderr_piped: true,
    })
    .unwrap();
    let stderr = drain(stdio.stderr.take());
    // The thread keeps reading after the line, so that the server can go on writing.
    let (found, line) = std::sync::mpsc::channel();
    let stdout = BufReader::new(stdio.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in stdout.lines().map_while(Result::ok) {
            if line.contains("\"url\"") {
                let _ = found.send(line);
            }
        }
    });
    let line = line.recv_timeout(Duration::from_secs(30));
    let start = Instant::now();
    let exit = cli.end(stdio.stdin.take(), Duration::from_secs(5)).unwrap();
    let took = start.elapsed();
    reader.join().unwrap();
    let stderr = stderr.join().unwrap();
    println!("[LIVE {OS}] opencode serve: {line:?}, then {exit:?} in {took:?}");
    assert!(line.is_ok(), "no line with a url; stderr: {stderr}");
    assert_eq!((exit.code, exit.signal), (Some(0), None), "{stderr}");
    let cleanup =
        cleanup_attempt("live-opencode-serve", &record_path, Duration::from_secs(5)).unwrap();
    assert!(
        matches!(cleanup, CleanupOutcome::Clean { .. }),
        "{cleanup:?}"
    );
}

/// The files that hold this native session, below a CLI's account directory.
fn session_files(directory: &Path, native_id: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|it| it.is_dir()) {
            found.extend(session_files(&path, native_id));
        } else if entry.file_name().to_string_lossy().contains(native_id) {
            found.push(path);
        }
    }
    found
}

/// Forks a real session that is idle, one in the middle of a tool call and one that isn't there.
/// `sessions` is where the CLI saves them, and `bare` resumes one without the engine to ask it something: the
/// session's ID and the question follow.
fn check_forks(live: &LiveCli, request: LaunchRequest, sessions: &Path, bare: &[&str]) {
    let label = live.name;
    let start = |mode| {
        let request = LaunchRequest {
            mode,
            ..request.clone()
        };
        live.start(&request)
    };
    let transcript = |native_id: &str| {
        let files = session_files(sessions, native_id);
        let [file] = &files[..] else {
            panic!("{label}: not one transcript of {native_id}: {files:?}");
        };
        fs::read(file).unwrap()
    };
    let question =
        "What is the code word that I told you? Use no tool. Answer with that word alone.";

    let mut parent = start(SessionMode::Fresh);
    let told = parent.ask("The code word is HERON-58. Remember it. Answer with OK alone.");
    told.unwrap();
    let parent_id = parent.native_id();

    let check_fork = |record: &str| {
        let before = transcript(&parent_id);
        let mut fork = start(SessionMode::Fork(parent_id.clone()));
        let answer = fork.ask(question).unwrap();
        let fork_id = fork.native_id();
        let usage = fork.events.iter().filter_map(|event| match event {
            HarnessEvent::ResponseCompleted { .. } => Some(format!("{event:?}")),
            _ => None,
        });
        println!(
            "[LIVE {OS}] {label} {record} {fork_id}: {answer:?}, {:?}",
            usage.collect::<Vec<_>>()
        );
        fork.end();
        assert_ne!(fork_id, parent_id);
        assert!(answer.contains("HERON-58"), "{label} {record}: {answer}");
        assert!(
            before == transcript(&parent_id),
            "{label} {record}: the parent changed"
        );
        fork_id
    };
    let idle = check_fork("fork-of-idle");

    let from = parent.events.len();
    parent.send(
        "Run this exact shell command once, in the foreground, and wait for it: \
         echo STARTED-1 && sleep 45 && echo FINISHED-1\nThen answer with DONE alone.",
    );
    parent.until(from, |event| {
        matches!(event, HarnessEvent::ToolStart { .. }).then_some(())
    });
    parent.listen(Duration::from_secs(4));
    let busy = check_fork("fork-of-busy");
    parent.listen(Duration::ZERO);
    let ended = |event: &HarnessEvent| matches!(event, HarnessEvent::ToolEnd { .. });
    assert!(
        !parent.events[from..].iter().any(ended),
        "{label}: the call ended too soon"
    );
    let answer = parent.until(from, ending).unwrap();
    assert!(answer.contains("DONE"), "{label} parent: {answer}");
    parent.end();
    let saved = String::from_utf8_lossy(&transcript(&parent_id)).into_owned();
    for fork_id in [&idle, &busy] {
        assert!(
            !saved.contains(fork_id.as_str()),
            "{label}: the parent names its fork"
        );
        let asked = bare.iter().copied().chain([fork_id, question]);
        let output = live.command(asked).output().unwrap();
        let answer = String::from_utf8_lossy(&output.stdout);
        println!(
            "[LIVE {OS}] {label} bare resume of {fork_id}: {:?}",
            answer.trim()
        );
        assert!(
            answer.contains("HERON-58"),
            "{label} bare resume: {output:?}"
        );
    }

    let missing = SessionMode::Fork("01a2b98e-0000-7000-8000-000000000000".into());
    let mut fork = start(missing);
    let refusal = fork.ask(question).unwrap_err();
    println!("[LIVE {OS}] {label} fork of a missing session: {refusal}");
    assert!(refusal.starts_with("fork_failed: "), "{label}: {refusal}");
    fork.end();
}

#[test]
#[ignore = "live: forks real Claude (haiku) sessions"]
fn live_claude_fork() {
    let live = LiveCli::new("claude");
    let mut request = live.request(HarnessKind::Claude, SessionMode::Fresh);
    request.model = Some("haiku".into());
    request.effort = Some("low".into());
    request.sandbox = Some(SandboxPolicy::read_and_ask());
    request.ledger = live.directory("ledger");
    let bare = [
        "-p",
        "--model",
        "haiku",
        "--effort",
        "low",
        "--setting-sources",
        "",
        "--resume",
    ];
    check_forks(&live, request, live.projects.as_ref().unwrap(), &bare);
}

#[test]
#[ignore = "live: forks real Codex (low reasoning) sessions"]
fn live_codex_fork() {
    let live = LiveCli::new("codex");
    let model =
        std::env::var("MERIDIAN_LIVE_CODEX_MODEL").unwrap_or_else(|_| "gpt-5.6-luna".to_owned());
    let mut request = live.request(HarnessKind::Codex, SessionMode::Fresh);
    request.model = Some(model.clone());
    request.effort = Some("low".into());
    request.sandbox = Some(SandboxPolicy::read_and_ask());
    request.ledger = live.directory("ledger");
    let sessions = request.account_dir.clone().unwrap().join("sessions");
    let effort = "model_reasoning_effort=\"low\"";
    let bare = [
        "exec",
        "resume",
        "--skip-git-repo-check",
        "-m",
        &model,
        "-c",
        effort,
        "-c",
        "default_permissions=\":workspace\"",
    ];
    check_forks(&live, request, &sessions, &bare);
}
