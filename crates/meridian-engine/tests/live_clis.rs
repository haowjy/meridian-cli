//! Live checks against real coding CLIs (`claude`, `codex`, `opencode`, `pi`).
//!
//! Skipped by default so CI and normal `cargo test` never spend tokens or require installed CLIs.
//! Run with: `cargo test --locked --test live_clis -- --ignored --nocapture`

use meridian_engine::{
    AttemptSpec, CleanupOutcome, LaunchMode, cleanup_attempt, resolve_executable, start_cli,
};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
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
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code == STILL_ACTIVE as u32
    }
}

#[cfg(unix)]
fn hard_kill(pid: u32) {
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

#[cfg(windows)]
fn hard_kill(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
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
        ]
    } else {
        &[
            ("claude", &["claude"]),
            ("codex", &["codex"]),
            ("opencode", &["opencode"]),
            ("pi", &["pi"]),
        ]
    };

    let mut tested = 0usize;
    for (label, names) in candidates {
        let Some(found) = find_on_path(names) else {
            println!("[LIVE {OS}] {label}: not installed, skipped");
            continue;
        };
        let resolved = resolve_executable(&found).unwrap_or_else(|e| {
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
        let mut cli = start_cli(AttemptSpec {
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
        if let Some(mut stdout) = cli.take_stdout() {
            let _ = stdout.read_to_string(&mut out);
        }
        let exit = cli.end(Duration::from_secs(10)).unwrap();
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

fn run_long_command_scenarios(
    label: &str,
    program: PathBuf,
    make_args: impl Fn(&Path) -> Vec<OsString>,
) {
    // Scenario A: Living CLI running a long tool -> cli.end(2s) kills BOTH CLI and tool.
    {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("tool_end.pid");
        let attempt_id = format!("live-{label}-end");
        let record_path = dir.path().join("attempt.json");
        let mut cli = start_cli(AttemptSpec {
            attempt_id: attempt_id.clone(),
            record_path: record_path.clone(),
            program: program.clone(),
            args: make_args(&pid_file),
            cwd: Some(dir.path().to_path_buf()),
            env: current_env(),
            mode: LaunchMode::Contained,
            stdin_piped: true,
            stdout_piped: true,
            stderr_piped: true,
        })
        .unwrap();
        let cli_pid = cli.record().pid;
        // Drain stdout/stderr on background threads so the CLI never blocks on pipe buffers.
        let mut out_rx = cli.take_stdout();
        let mut err_rx = cli.take_stderr();
        let t_out = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(ref mut f) = out_rx {
                let _ = f.read_to_string(&mut s);
            }
            s
        });
        let t_err = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(ref mut f) = err_rx {
                let _ = f.read_to_string(&mut s);
            }
            s
        });
        // Close stdin immediately for non-interactive -p / exec CLIs.
        drop(cli.take_stdin());

        let tool_pid = wait_for_pid_file(&pid_file, Duration::from_secs(45));
        if tool_pid.is_none() {
            let _ = cli.end(Duration::from_secs(2));
            let o = t_out.join().unwrap_or_default();
            let e = t_err.join().unwrap_or_default();
            panic!(
                "[LIVE {OS}] {label} Scenario A: tool PID file never appeared.\nstdout: {o}\nstderr: {e}"
            );
        }
        let tool_pid = tool_pid.unwrap();
        assert!(pid_alive(tool_pid), "{label} tool {tool_pid} already dead");
        let exit = cli.end(Duration::from_secs(2)).unwrap();
        let cli_gone = wait_pid_gone(cli_pid, Duration::from_secs(5));
        let tool_gone = wait_pid_gone(tool_pid, Duration::from_secs(5));
        println!(
            "[LIVE {OS}] {label} Scenario A (end living CLI): cli_pid={cli_pid} gone={cli_gone}, tool_pid={tool_pid} gone={tool_gone}, exit={exit:?}"
        );
        if !tool_gone {
            hard_kill(tool_pid);
        }
        assert!(cli_gone, "{label} CLI survived end()");
        assert!(tool_gone, "{label} tool {tool_pid} survived end()");
    }

    // Scenario B (Unix): Hard-kill CLI alone while long tool runs -> tool keeps running,
    // cleanup_attempt returns Clean and lists tool via MERIDIAN_ATTEMPT_ID without killing it.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("tool_kill.pid");
        let attempt_id = format!("live-{label}-hardkill");
        let record_path = dir.path().join("attempt.json");
        let mut cli = start_cli(AttemptSpec {
            attempt_id: attempt_id.clone(),
            record_path: record_path.clone(),
            program,
            args: make_args(&pid_file),
            cwd: Some(dir.path().to_path_buf()),
            env: current_env(),
            mode: LaunchMode::Contained,
            stdin_piped: true,
            stdout_piped: true,
            stderr_piped: true,
        })
        .unwrap();
        let cli_pid = cli.record().pid;
        let mut out_rx = cli.take_stdout();
        let mut err_rx = cli.take_stderr();
        let _t_out = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(ref mut f) = out_rx {
                let _ = f.read_to_string(&mut s);
            }
            s
        });
        let _t_err = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(ref mut f) = err_rx {
                let _ = f.read_to_string(&mut s);
            }
            s
        });
        drop(cli.take_stdin());

        let tool_pid = wait_for_pid_file(&pid_file, Duration::from_secs(45))
            .expect("Scenario B: tool PID file never appeared");
        // Hard-kill ONLY the CLI process itself and reap it directly (without running end(),
        // which would kill its descendants). Forget `cli` so Drop doesn't waitpid/kill again.
        hard_kill(cli_pid);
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
        // Clean up our test tool now.
        if tool_alive_after_cleanup {
            hard_kill(tool_pid);
            let _ = wait_pid_gone(tool_pid, Duration::from_secs(5));
        }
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
                            "on Linux, MERIDIAN_ATTEMPT_ID must find the surviving python3 tool {tool_pid}; leftovers={leftovers:?}"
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
    run_long_command_scenarios("claude", program, |pid_file| {
        let prompt = format!(
            "Run this exact command using Bash right now and do not explain: python3 -c \"import os,time; open(r'{}','w').write(str(os.getpid())); time.sleep(60)\"",
            pid_file.display()
        );
        vec![
            "-p".into(),
            "--model".into(),
            "haiku".into(),
            "--dangerously-skip-permissions".into(),
            "--max-turns".into(),
            "2".into(),
            prompt.into(),
        ]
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
    run_long_command_scenarios("codex", program, |pid_file| {
        let prompt = format!(
            "Run this exact shell command right now: python3 -c \"import os,time; open(r'{}','w').write(str(os.getpid())); time.sleep(60)\"",
            pid_file.display()
        );
        vec![
            "exec".into(),
            "--skip-git-repo-check".into(),
            "--dangerously-bypass-approvals-and-sandbox".into(),
            "-c".into(),
            "model_reasoning_effort=\"low\"".into(),
            prompt.into(),
        ]
    });
}
