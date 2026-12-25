//! Process groups the probes own, and the worker that outlives its daemon.

use crate::os::read_env;
use crate::{HELPER, Lines, wait_until};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub const MARKER: &str = "MERIDIAN_ATTEMPT_ID";

pub fn helper(args: &[&str]) -> Command {
    let mut command = Command::new(HELPER);
    command.args(args);
    command
}

/// A leader in a session and process group of its own. Dropping it kills the group while the
/// leader is still uncollected, so the group's number can't belong to anyone else.
pub struct Group {
    pub leader: Child,
    collected: bool,
    lines: Lines,
}

impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        // SAFETY: `setsid` is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            })
        };
        let mut leader = command.spawn()?;
        let lines = Lines::new(leader.stdout.take().expect("piped stdout"));
        Ok(Self {
            leader,
            collected: false,
            lines,
        })
    }

    pub fn pid(&self) -> u32 {
        self.leader.id()
    }

    pub fn ready(&self) -> Vec<u32> {
        self.lines.numbers("READY")
    }

    /// Wait for the leader to exit without collecting it, so its PID stays taken.
    pub fn await_exit(&self) {
        // SAFETY: waits for our own child; `info` is only written to.
        let result = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                self.pid(),
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        assert_eq!(result, 0, "waitid: {}", io::Error::last_os_error());
    }

    /// Kill only the leader, if it still runs, and collect it.
    pub fn reap(&mut self) {
        self.leader.kill().expect("kill the leader");
        self.leader.wait().expect("collect the leader");
        self.collected = true;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if !self.collected {
            // SAFETY: the group of a child that hasn't been collected, so it is still ours.
            unsafe { libc::kill(-(self.pid() as i32), libc::SIGKILL) };
            let _ = self.leader.wait();
        }
    }
}

/// A process that isn't our child. Dropping it kills it if its environment still names the probe.
pub struct Stray {
    pub pid: u32,
    pub marker: &'static str,
}

impl Stray {
    pub fn alive(&self) -> bool {
        has_marker(&read_env(self.pid).unwrap_or_default(), self.marker)
    }
}

impl Drop for Stray {
    fn drop(&mut self) {
        if self.alive() {
            // SAFETY: the environment just showed this process is the probe's.
            unsafe { libc::kill(self.pid as i32, libc::SIGKILL) };
        }
    }
}

pub fn has_marker(env: &[String], marker: &str) -> bool {
    env.iter()
        .any(|entry| entry.strip_prefix(MARKER) == Some(&format!("={marker}")))
}

pub fn wait_for_pid(path: &Path) -> u32 {
    wait_until(Duration::from_secs(20), || path.exists())
        .unwrap_or_else(|| panic!("{} never appeared", path.display()));
    std::fs::read_to_string(path)
        .expect("read a pid file")
        .parse()
        .expect("a pid")
}

/// Kill a daemon that started a worker; the worker must live on and start a new daemon.
pub fn worker_outlives_killed_daemon(marker: &'static str) {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().to_str().expect("a UTF-8 path");
    let mut daemon =
        Group::spawn(helper(&["run-daemon", path]).env(MARKER, marker)).expect("start the daemon");
    let old = daemon.pid();
    let worker = Stray {
        pid: daemon.ready()[1],
        marker,
    };
    assert_eq!(
        wait_for_pid(&directory.path().join("worker.pid")),
        worker.pid
    );
    daemon.reap();
    probe!("daemon {old} killed with SIGKILL and collected");
    worker_starts_daemon(directory.path(), &worker);
}

/// With its daemon gone, `worker` must still run and start a new one that shares no session with it.
pub fn worker_starts_daemon(directory: &Path, worker: &Stray) {
    std::thread::sleep(Duration::from_millis(300));
    assert!(worker.alive(), "the worker died with its daemon");
    std::fs::write(directory.join("start-daemon"), "").expect("tell the worker");
    let daemon = Stray {
        pid: wait_for_pid(&directory.join("daemon.pid")),
        marker: worker.marker,
    };
    let alive = daemon.alive();
    // SAFETY: `getsid` only looks a process up.
    let [worker_session, daemon_session] =
        [worker.pid, daemon.pid].map(|pid| unsafe { libc::getsid(pid as i32) });
    probe!(
        "worker {} (session {worker_session}) alive 300 ms after its daemon went; \
         new daemon {} (session {daemon_session}) alive={alive}",
        worker.pid,
        daemon.pid
    );
    assert!(alive, "the new daemon isn't running");
    assert_ne!(worker_session, daemon_session);
}
