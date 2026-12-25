use crate::unix::{
    Group, MARKER, Stray, has_marker, helper, wait_for_pid, worker_outlives_killed_daemon,
    worker_starts_daemon,
};
use crate::wait_until;
use std::fs::{File, TryLockError};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// A process that can be signalled without its number ever meaning another one.
struct PidFd(OwnedFd);

impl PidFd {
    fn open(pid: u32) -> io::Result<Self> {
        // SAFETY: a successful call returns a new descriptor that nothing else owns.
        unsafe {
            let fd = libc::syscall(libc::SYS_pidfd_open, pid as i32, 0);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(OwnedFd::from_raw_fd(fd as i32)))
        }
    }

    fn kill(&self) -> io::Result<()> {
        // SAFETY: the descriptor is open, and a null siginfo means an ordinary signal.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

struct Stat {
    state: char,
    pgrp: u32,
    start_ticks: u64,
}

fn stat(pid: u32) -> io::Result<Stat> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // The command name may itself hold spaces and parentheses, so count from the last one.
    let (_, rest) = text.rsplit_once(')').expect("a command name");
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Ok(Stat {
        state: fields[0].chars().next().expect("a state"),
        pgrp: fields[2].parse().expect("field 5"),
        start_ticks: fields[19].parse().expect("field 22"),
    })
}

pub fn read_env(pid: u32) -> io::Result<Vec<String>> {
    let bytes = std::fs::read(format!("/proc/{pid}/environ"))?;
    Ok(bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect())
}

/// Everything in the group that still runs; a zombie runs nothing.
fn running_in_group(pgrp: u32) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .expect("list /proc")
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| stat(*pid).is_ok_and(|stat| stat.pgrp == pgrp && stat.state != 'Z'))
        .collect()
}

#[test]
fn probe_linux_pidfd_birth_env_and_signal() {
    const ATTEMPT: &str = "probe-lin-1";
    for clear_env in [false, true] {
        let mut command = helper(&["spawn-child", "30000"]);
        if clear_env {
            command.arg("--clear-env");
        }
        let mut group = Group::spawn(command.env(MARKER, ATTEMPT)).expect("start the leader");
        let pids = group.ready();
        let (leader, child) = (pids[0], pids[1]);
        assert_eq!(leader, group.pid());
        let leader_fd = PidFd::open(leader).expect("pidfd_open the leader");
        let child_fd = PidFd::open(child).expect("pidfd_open the child");
        let (first, second) = (stat(leader).unwrap(), stat(leader).unwrap());
        assert_eq!(first.start_ticks, second.start_ticks);
        assert_eq!(first.pgrp, leader);
        assert!(stat(child).unwrap().start_ticks >= first.start_ticks);
        let leader_marked = has_marker(&read_env(leader).unwrap(), ATTEMPT);
        probe!(
            "leader {leader} born at tick {}, marker readable={leader_marked}; child {child}, \
             its environment cleared={clear_env}",
            first.start_ticks
        );
        assert!(leader_marked);

        leader_fd.kill().expect("signal the leader");
        group.await_exit();
        let survivors = running_in_group(leader);
        let env = read_env(child).unwrap();
        let matched = has_marker(&env, ATTEMPT);
        probe!(
            "leader killed by pidfd, not collected (state {}): group still runs {survivors:?}, \
             child has {} environment entries, matched as ours={matched}",
            stat(leader).unwrap().state,
            env.len()
        );
        assert_eq!(survivors, [child]);
        assert_eq!(matched, !clear_env);

        child_fd.kill().expect("signal the survivor");
        let emptied = wait_until(Duration::from_secs(5), || {
            running_in_group(leader).is_empty()
        });
        probe!("survivor killed by pidfd: group empty after {emptied:?}");
        assert!(emptied.is_some());
        group.reap();
        let gone = leader_fd.kill().expect_err("the leader was collected");
        probe!("signalling the collected leader's pidfd: {gone}");
        assert_eq!(gone.raw_os_error(), Some(libc::ESRCH));
    }
}

/// `try_lock` is `flock(LOCK_EX | LOCK_NB)`.
fn lock_is_free(log: &Path) -> bool {
    let file = File::options()
        .append(true)
        .open(log)
        .expect("open the log");
    match file.try_lock() {
        Ok(()) => {
            // Unlock by name: another probe's fork may hold a copy of this descriptor until its exec.
            file.unlock().expect("unlock");
            true
        }
        Err(TryLockError::WouldBlock) => false,
        Err(TryLockError::Error(error)) => panic!("flock: {error}"),
    }
}

#[test]
fn probe_linux_paused_child_lock_release() {
    const ATTEMPT: &str = "probe-lin-lock";
    for close_fds in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("worker.log");
        File::create(&log).unwrap();
        let mut command = helper(&["lock-worker", log.to_str().unwrap()]);
        if close_fds {
            command.arg("--close-fds");
        }
        let mut worker = Group::spawn(command.env(MARKER, ATTEMPT)).expect("start the worker");
        let child = Stray {
            pid: worker.ready()[1],
            marker: ATTEMPT,
        };
        assert!(!lock_is_free(&log), "the live worker doesn't hold its lock");

        // Collecting the worker would close this, and the child waits on it.
        let mut stdin = worker.leader.stdin.take().expect("piped stdin");
        worker.reap();
        let paused = child.alive();
        let free = lock_is_free(&log);
        probe!(
            "worker killed with SIGKILL, child {} still paused before exec={paused}, \
             child closed its descriptors={close_fds}: lock free={free}",
            child.pid
        );
        assert!(paused);
        assert_eq!(free, close_fds);

        stdin.write_all(b"\n").expect("let the child go");
        assert_eq!(worker.ready(), [child.pid], "the child didn't exec");
        let free = lock_is_free(&log);
        probe!("the same child after its exec: lock free={free}");
        assert!(free);
    }
}

#[test]
fn probe_linux_worker_outlives_daemon_and_starts_daemon() {
    worker_outlives_killed_daemon("probe-lin-worker");
}

struct Unit(String);

impl Unit {
    fn stop(&self) -> std::process::Output {
        Command::new("systemctl")
            .args(["--user", "stop", &self.0])
            .output()
            .expect("run systemctl")
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        self.stop();
    }
}

fn cgroup(pid: u32) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .unwrap_or_else(|error| error.to_string())
        .trim()
        .to_owned()
}

#[test]
fn probe_linux_worker_outlives_stopped_service() {
    const ATTEMPT: &str = "probe-lin-systemd";
    let available = std::env::var_os("XDG_RUNTIME_DIR").is_some()
        && Command::new("systemd-run")
            .args(["--user", "--quiet", "--collect", "--wait", "true"])
            .output()
            .is_ok_and(|output| output.status.success());
    if !available {
        probe!("systemd: SKIPPED, no user manager answers systemd-run --user");
        return;
    }
    // systemd's default is the control: it must take the worker down with the service.
    for (kill_mode, survives) in [("process", true), ("control-group", false)] {
        let directory = tempfile::tempdir().unwrap();
        let unit = Unit(format!(
            "meridian-probe-{}-{kill_mode}.service",
            std::process::id()
        ));
        let started = Command::new("systemd-run")
            .args(["--user", "--quiet", "--collect"])
            .arg(format!("--unit={}", unit.0))
            .arg(format!("--property=KillMode={kill_mode}"))
            .arg(format!("--setenv={MARKER}={ATTEMPT}"))
            .arg("--")
            .args([crate::HELPER, "run-daemon"])
            .arg(directory.path())
            .output()
            .expect("run systemd-run");
        assert!(started.status.success(), "{started:?}");
        let worker = Stray {
            pid: wait_for_pid(&directory.path().join("worker.pid")),
            marker: ATTEMPT,
        };
        assert!(worker.alive());
        let stopped = unit.stop();
        assert!(stopped.status.success(), "{stopped:?}");
        std::thread::sleep(Duration::from_millis(300));
        let alive = worker.alive();
        probe!(
            "systemd: KillMode={kill_mode} service stopped: setsid worker {} alive={alive}, \
             cgroup {}",
            worker.pid,
            cgroup(worker.pid)
        );
        assert_eq!(alive, survives);
        if survives {
            worker_starts_daemon(directory.path(), &worker);
        }
    }
}
