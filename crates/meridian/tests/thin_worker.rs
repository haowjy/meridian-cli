//! A spawn from the command line to its answer, across a stopped daemon and a killed worker.

use meridian::WorkerLock;
use meridian::wire::{LogEvent, LogLine, Status, ThreadState};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(15);

/// A home of its own. At the end nothing of it still runs, even after a failure.
struct Home(tempfile::TempDir);

impl Home {
    fn run(&self, args: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_meridian-next"))
            .args(args)
            .env("MERIDIAN_NEXT_HOME", self.0.path())
            .output()
            .unwrap();
        let problem = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {problem}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Start an agent whose turn takes `hold`, and wait until it runs.
    fn spawn(&self, prompt: &str, hold: &str) -> (String, ThreadState) {
        let agent = env!("CARGO_BIN_EXE_fake_agent");
        let agent = ["spawn", "--bg", "--program", agent, "--prompt", prompt];
        let handle = self.run(&[&agent[..], &["--arg", "--hold-ms", "--arg", hold]].concat());
        let state = self.wait_until(&handle, |state| !state.last_text.is_empty());
        assert_eq!(state.status, Status::Running);
        (handle, state)
    }

    fn wait_until(&self, handle: &str, check: impl Fn(&ThreadState) -> bool) -> ThreadState {
        let start = Instant::now();
        loop {
            let shown = self.run(&["spawn", "show", handle, "--json"]);
            let state = serde_json::from_str(&shown).unwrap();
            if check(&state) {
                return state;
            }
            assert!(start.elapsed() < LIMIT, "timed out at {state:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn threads(&self) -> PathBuf {
        self.0.path().join("state/projects/default/threads")
    }

    fn log(&self, handle: &str) -> PathBuf {
        self.threads().join(handle).join("procs").join("1.log")
    }

    fn worker(&self, handle: &str) -> u32 {
        let log = std::fs::read_to_string(self.log(handle)).unwrap();
        let first: LogLine = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        match first.event {
            LogEvent::WorkerStarted { pid, .. } => pid,
            event => panic!("the log begins with {event:?}"),
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // A living worker would start the daemon again.
        for thread in std::fs::read_dir(self.threads()).into_iter().flatten() {
            let log = thread.unwrap().path().join("procs").join("1.log");
            let start = Instant::now();
            while !WorkerLock::is_free(&log).unwrap_or(true) && start.elapsed() < LIMIT {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = Command::new(env!("CARGO_BIN_EXE_meridian-next"))
            .args(["daemon", "stop"])
            .env("MERIDIAN_NEXT_HOME", self.0.path())
            .status();
    }
}

fn kill(pid: u32) {
    let pid = pid.to_string();
    let killed = if cfg!(windows) {
        Command::new("taskkill").args(["/F", "/PID", &pid]).status()
    } else {
        Command::new("kill").args(["-9", &pid]).status()
    };
    assert!(killed.unwrap().success());
}

fn is_free(log: &Path) -> bool {
    WorkerLock::is_free(log).unwrap()
}

#[test]
fn a_spawn_outlives_its_daemon_and_a_dead_worker_is_cleaned_up_after() {
    let home = Home(tempfile::tempdir().unwrap());

    let (handle, before) = home.spawn("one", "3000");
    assert_eq!(handle, "p1");
    assert_eq!(home.run(&["daemon", "stop"]), "stopped");
    assert!(!is_free(&home.log(&handle)), "the worker died with it");
    // This starts the next daemon, which reads the turn back from the log.
    let after = home.wait_until(&handle, |_| true);
    assert_eq!(after.status, Status::Running);
    assert_eq!(after.native_id, before.native_id);
    assert_eq!(after.last_text, "echo: one");
    let state = home.wait_until(&handle, |state| state.ended);
    assert_eq!(state.status, Status::Ok);
    assert_eq!(state.last_text, "echo: one");
    assert_eq!(state.exit_code, Some(0));

    let (handle, _) = home.spawn("two", "10000");
    assert_eq!(handle, "p2", "the new daemon counts on from the old one");
    kill(home.worker(&handle));
    let state = home.wait_until(&handle, |state| state.ended);
    assert_eq!(state.status, Status::Failed);
    assert_eq!(state.error.as_deref(), Some("interrupted"));
    assert_eq!(state.last_text, "echo: two", "its text so far is kept");
    assert!(is_free(&home.log(&handle)));
}
