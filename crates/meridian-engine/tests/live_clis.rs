//! Live checks against real coding CLIs (`claude`, `codex`, `opencode`, `pi`, `agy`).
//!
//! Skipped by default so CI and normal `cargo test` never spend tokens or require installed CLIs.
//! Run with: `cargo test --locked --test live_clis -- --ignored --nocapture`

#[path = "support/driven_cli.rs"]
mod driven_cli;

use driven_cli::{DrivenCli, ending};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::events::HarnessEvent;
use meridian_engine::{
    AttemptSpec, CleanupOutcome, CliStdio, LaunchMode, RunningCli, cleanup_attempt,
    resolve_executable, start_cli,
};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const OS: &str = std::env::consts::OS;

fn current_env() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

fn find_on_path(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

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
fn live_version_resolve_and_contain_all_installed_clis() {
    let dir = tempfile::tempdir().unwrap();
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[
            ("claude", &["claude.exe", "claude.cmd"]),
            ("codex", &["codex.cmd", "codex.exe"]),
            ("opencode", &["opencode.exe", "opencode.cmd"]),
            ("pi", &["pi.cmd", "pi.exe"]),
            ("agy", &["agy.exe", "agy.cmd"]),
        ]
    } else {
        &[
            ("claude", &["claude"]),
            ("codex", &["codex"]),
            ("opencode", &["opencode"]),
            ("pi", &["pi"]),
            ("agy", &["agy"]),
        ]
    };

    let mut tested = 0usize;
    for (label, names) in candidates {
        let Some(found) = find_on_path(names) else {
            println!("[LIVE {OS}] {label}: not installed, skipped");
            continue;
        };
        let resolved = resolve_executable(&found, None).unwrap_or_else(|e| {
            panic!("{label} ({}) failed to resolve: {e}", found.display());
        });
        println!(
            "[LIVE {OS}] {label}: {} -> {} {:?}",
            found.display(),
            resolved.program.display(),
            resolved.args
        );
        let attempt_id = format!("live-ver-{label}");
        let record_path = dir.path().join(format!("{attempt_id}.json"));
        let (mut cli, stdio) = start_cli(AttemptSpec {
            attempt_id: attempt_id.clone(),
            record_path: record_path.clone(),
            program: found,
            args: vec!["--version".into()],
            cwd: Some(dir.path().to_path_buf()),
            env: current_env(),
            mode: LaunchMode::Contained,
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
        assert_eq!(exit.code, Some(0), "{label} --version failed: {exit:?}");
        let cleanup = cleanup_attempt(&attempt_id, &record_path, Duration::from_secs(5)).unwrap();
        assert!(
            matches!(
                cleanup,
                CleanupOutcome::Clean {
                    cli_was_alive: false,
                    ..
                }
            ),
            "{label} cleanup unexpected: {cleanup:?}"
        );
        println!(
            "[LIVE {OS}] {label} --version ok: {} (pid={})",
            out.lines().next().unwrap_or("").trim(),
            cli.record().pid
        );
        tested += 1;
    }
    assert!(tested > 0, "no real CLIs found on PATH");
}

/// Read a stream to its end on a thread of its own, so that the CLI never blocks on a full pipe.
fn drain(stream: Option<File>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_string(&mut text);
        }
        text
    })
}

/// Launch inputs for a long-command live CLI scenario.
struct LiveCliLaunch {
    args: Vec<OsString>,
    extra_env: Vec<(OsString, OsString)>,
    stdin_line: Option<String>,
}

/// Deletes an `agy` conversation created by a live test when dropped.
struct AgyConversationGuard {
    program: Option<PathBuf>,
    conv_id: Arc<Mutex<Option<String>>>,
}

impl Drop for AgyConversationGuard {
    fn drop(&mut self) {
        let Some(program) = &self.program else {
            return;
        };
        let Some(id) = self.conv_id.lock().unwrap().take() else {
            return;
        };
        let output = std::process::Command::new(program)
            .args(["conversations", "clean", "--yes", &id])
            .output();
        match output {
            Ok(out) if out.status.success() => {
                println!(
                    "[LIVE {OS}] agy cleaned conversation {id}: {}",
                    String::from_utf8_lossy(&out.stdout).trim()
                );
            }
            Ok(out) => {
                println!(
                    "[LIVE {OS}] agy clean {id} failed ({:?}): {}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(err) => {
                println!("[LIVE {OS}] agy clean {id} spawn error: {err}");
            }
        }
    }
}

fn record_agy_conv_id(line: &str, slot: &Arc<Mutex<Option<String>>>) {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(line)
        && val.get("event").and_then(|v| v.as_str()) == Some("init")
        && let Some(id) = val.get("conversation_id").and_then(|v| v.as_str())
    {
        *slot.lock().unwrap() = Some(id.to_owned());
    }
}

/// Drain a stream line-by-line on a thread of its own, recording any `agy` `init` conversation ID.
fn drain_lines(
    stream: Option<impl Read + Send + 'static>,
    conv_id: Arc<Mutex<Option<String>>>,
) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(stream) = stream {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                record_agy_conv_id(&line, &conv_id);
                text.push_str(&line);
                text.push('\n');
            }
        }
        text
    })
}

/// Start a CLI whose prompt makes it run a long command, and wait for that command's PID.
fn start_long_command(
    attempt_id: &str,
    dir: &Path,
    program: &Path,
    launch: LiveCliLaunch,
    pid_file: &Path,
    conv_id: Arc<Mutex<Option<String>>>,
) -> (RunningCli, u32) {
    let mut env = current_env();
    for (k, v) in launch.extra_env {
        env.retain(|(existing, _)| existing != &k);
        env.push((k, v));
    }
    let (mut cli, stdio) = start_cli(AttemptSpec {
        attempt_id: attempt_id.to_owned(),
        record_path: dir.join("attempt.json"),
        program: program.to_owned(),
        args: launch.args,
        cwd: Some(dir.to_owned()),
        env,
        mode: LaunchMode::Contained,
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
    let (stdout, stderr) = (drain_lines(stdout, conv_id), drain(stderr));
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

fn run_long_command_scenarios(
    label: &str,
    program: PathBuf,
    clean_agy_conversations: bool,
    make_launch: impl Fn(&str) -> LiveCliLaunch,
) {
    // Scenario A: Living CLI running a long tool -> cli.end(2s) kills BOTH CLI and tool.
    {
        let conv_id = Arc::new(Mutex::new(None));
        let _guard = AgyConversationGuard {
            program: clean_agy_conversations.then(|| program.clone()),
            conv_id: Arc::clone(&conv_id),
        };
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("tool_end.pid");
        let release_file = dir.path().join("release");
        let launch = make_launch(&long_command(&pid_file, &release_file));
        let attempt_id = format!("live-{label}-end");
        let (mut cli, tool_pid) = start_long_command(
            &attempt_id,
            dir.path(),
            &program,
            launch,
            &pid_file,
            conv_id,
        );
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
        let conv_id = Arc::new(Mutex::new(None));
        let _guard = AgyConversationGuard {
            program: clean_agy_conversations.then(|| program.clone()),
            conv_id: Arc::clone(&conv_id),
        };
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("tool_owner.pid");
        let release_file = dir.path().join("release");
        let launch = make_launch(&long_command(&pid_file, &release_file));
        let attempt_id = format!("live-{label}-owner");
        let record_path = dir.path().join("attempt.json");
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_fake_cli"));
        cmd.arg("run-owner")
            .arg(&record_path)
            .arg(&attempt_id)
            .arg(&program)
            .args(launch.args)
            .current_dir(dir.path());
        for (k, v) in launch.extra_env {
            cmd.env(k, v);
        }
        if let Some(line) = launch.stdin_line {
            cmd.env("FAKE_CLI_OWNER_STDIN", line)
                .stdout(std::process::Stdio::piped());
        }
        let mut owner = cmd.spawn().unwrap();
        let owner_stdout = drain_lines(owner.stdout.take(), conv_id);
        let tool_pid = wait_for_pid_file(&pid_file, Duration::from_secs(45));
        let record = meridian_engine::read_attempt(&record_path);
        let running = tool_pid.is_some_and(pid_alive);
        owner.kill().unwrap();
        owner.wait().unwrap();
        let _ = owner_stdout.join();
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
        let conv_id = Arc::new(Mutex::new(None));
        let _guard = AgyConversationGuard {
            program: clean_agy_conversations.then(|| program.clone()),
            conv_id: Arc::clone(&conv_id),
        };
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("tool_kill.pid");
        let release_file = dir.path().join("release");
        let launch = make_launch(&long_command(&pid_file, &release_file));
        let attempt_id = format!("live-{label}-hardkill");
        let record_path = dir.path().join("attempt.json");
        let (cli, tool_pid) = start_long_command(
            &attempt_id,
            dir.path(),
            &program,
            launch,
            &pid_file,
            conv_id,
        );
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
        let tool_alive_after_cleanup = pid_alive(tool_pid);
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
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    let Some(program) = find_on_path(names) else {
        println!("[LIVE {OS}] claude not installed, skipping");
        return;
    };
    run_long_command_scenarios("claude", program, false, |command| {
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
            extra_env: Vec::new(),
            stdin_line: None,
        }
    });
}

#[test]
#[ignore = "live: runs real Codex (low reasoning) with a long shell tool"]
fn live_codex_long_command_end_and_hard_kill() {
    let names: &[&str] = if cfg!(windows) {
        &["codex.cmd", "codex.exe"]
    } else {
        &["codex"]
    };
    let Some(program) = find_on_path(names) else {
        println!("[LIVE {OS}] codex not installed, skipping");
        return;
    };
    run_long_command_scenarios("codex", program, false, |command| {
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
            extra_env: Vec::new(),
            stdin_line: None,
        }
    });
}

#[test]
#[ignore = "live: runs real Antigravity (gemini-4-hydrogen-low) with a long shell tool"]
fn live_agy_long_command_end_and_hard_kill() {
    let names: &[&str] = if cfg!(windows) {
        &["agy.exe", "agy.cmd"]
    } else {
        &["agy"]
    };
    let Some(program) = find_on_path(names) else {
        println!("[LIVE {OS}] agy not installed, skipping");
        return;
    };
    run_long_command_scenarios("agy", program, true, |command| {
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
            extra_env: vec![("_MERIDIAN_AGY_RUNNER".into(), "1".into())],
            stdin_line: Some(stdin_line),
        }
    });
}

#[test]
#[ignore = "live: runs a real OpenCode server (zero tokens)"]
fn live_opencode_serve_stdio() {
    let names: &[&str] = if cfg!(windows) {
        &["opencode.exe", "opencode.cmd"]
    } else {
        &["opencode"]
    };
    let Some(program) = find_on_path(names) else {
        println!("[LIVE {OS}] opencode not installed, skipping");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let record_path = dir.path().join("attempt.json");
    let mut env = current_env();
    env.retain(|(name, _)| name != "OPENCODE_SERVER_PASSWORD");
    env.push(("OPENCODE_SERVER_PASSWORD".into(), "test-pw".into()));
    let (mut cli, mut stdio) = start_cli(AttemptSpec {
        attempt_id: "live-opencode-serve".into(),
        record_path: record_path.clone(),
        program,
        args: ["serve", "--stdio", "--port", "0"].map(Into::into).to_vec(),
        cwd: Some(dir.path().to_path_buf()),
        env,
        mode: LaunchMode::Contained,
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
/// `sessions` is where the CLI saves them, and `bare` resumes one without the engine and asks it something.
fn check_forks(
    request: LaunchRequest,
    sessions: &Path,
    bare: impl Fn(&str, &str) -> std::process::Command,
) {
    let label = request.kind.name();
    let records = tempfile::tempdir().unwrap();
    let start = |mode, record: &str| {
        let request = LaunchRequest {
            mode,
            ..request.clone()
        };
        DrivenCli::start(&request, &records.path().join(record))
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

    let mut parent = start(SessionMode::Fresh, "parent");
    let told = parent.ask("The code word is HERON-58. Remember it. Answer with OK alone.");
    told.unwrap();
    let parent_id = parent.native_id();

    let check_fork = |record: &str| {
        let before = transcript(&parent_id);
        let mut fork = start(SessionMode::Fork(parent_id.clone()), record);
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
        let output = bare(fork_id, question)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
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
    let mut fork = start(missing, "fork-of-missing");
    let refusal = fork.ask(question).unwrap_err();
    println!("[LIVE {OS}] {label} fork of a missing session: {refusal}");
    assert!(refusal.starts_with("fork_failed: "), "{label}: {refusal}");
    fork.end();
}

/// Deletes the sessions that a live test saved in the person's own account: those of its directory.
struct ClaudeProjectGuard(PathBuf);

impl Drop for ClaudeProjectGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "live: forks real Claude (haiku) sessions"]
fn live_claude_fork() {
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    let Some(program) = find_on_path(names) else {
        println!("[LIVE {OS}] claude not installed, skipping");
        return;
    };
    // Claude renews its sign-in by replacing the file, which a scratch account would keep to itself.
    let account = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    let account = account.unwrap_or_else(|| std::env::home_dir().unwrap().join(".claude"));
    let work = tempfile::tempdir().unwrap();
    let cwd = fs::canonicalize(work.path()).unwrap();
    // Claude names a project's directory after its path, with a dash for all but letters and digits.
    let project = cwd.to_string_lossy().trim_start_matches(r"\\?\").to_owned();
    let project = project.replace(|it: char| !it.is_ascii_alphanumeric(), "-");
    let sessions = account.join("projects").join(project);
    let _guard = ClaudeProjectGuard(sessions.clone());
    let mut request = LaunchRequest::new(HarnessKind::Claude, SessionMode::Fresh, cwd.clone());
    request.model = Some("haiku".into());
    request.effort = Some("low".into());
    request.lockdown = true;
    request.cli_path = Some(program.clone());
    check_forks(request, &sessions, |native_id, question| {
        let mut command = std::process::Command::new(&program);
        command.env_remove("CLAUDECODE").current_dir(&cwd);
        command.args(["-p", "--model", "haiku", "--effort", "low"]);
        command.args(["--setting-sources", "", "--resume", native_id, question]);
        command
    });
}

#[test]
#[ignore = "live: forks real Codex (low reasoning) sessions"]
fn live_codex_fork() {
    let names: &[&str] = if cfg!(windows) {
        &["codex.cmd", "codex.exe"]
    } else {
        &["codex"]
    };
    let Some(program) = find_on_path(names) else {
        println!("[LIVE {OS}] codex not installed, skipping");
        return;
    };
    let own = std::env::var_os("CODEX_HOME").map(PathBuf::from);
    let own = own.unwrap_or_else(|| std::env::home_dir().unwrap().join(".codex"));
    let account = tempfile::tempdir().unwrap();
    let sign_in = account.path().join("auth.json");
    // A link, so that a renewed sign-in reaches the person's own account.
    #[cfg(unix)]
    std::os::unix::fs::symlink(own.join("auth.json"), sign_in).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(own.join("auth.json"), sign_in).unwrap();
    let work = tempfile::tempdir().unwrap();
    let model =
        std::env::var("MERIDIAN_LIVE_CODEX_MODEL").unwrap_or_else(|_| "gpt-5.6-luna".to_owned());
    let mut request =
        LaunchRequest::new(HarnessKind::Codex, SessionMode::Fresh, work.path().into());
    request.model = Some(model.clone());
    request.effort = Some("low".into());
    request.lockdown = true;
    request.account_dir = Some(account.path().into());
    request.cli_path = Some(program.clone());
    check_forks(
        request,
        &account.path().join("sessions"),
        |native_id, question| {
            let mut command = std::process::Command::new(&program);
            command
                .env("CODEX_HOME", account.path())
                .current_dir(work.path());
            command.args(["exec", "resume", "--skip-git-repo-check", "-m", &model]);
            command.args(["-c", "model_reasoning_effort=\"low\"", native_id, question]);
            command
        },
    );
}
