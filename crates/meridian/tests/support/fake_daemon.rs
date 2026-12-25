//! The daemons and the worker of `tests/daemon.rs`. Each ends by itself within `LIFETIME`, so a failed
//! test leaves nothing behind.

use meridian::{WorkerLock, detach_daemon};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit, id};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(30);

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let directory = PathBuf::from(&args[1]);
    match args[0].to_str() {
        Some("daemon") => daemon(&directory, args[2].to_str().expect("a number")),
        Some("worker") => worker(&directory),
        mode => panic!("unknown mode {mode:?}"),
    }
}

fn live_until(file: &Path) {
    let start = Instant::now();
    let directory = file.parent().expect("a directory");
    while start.elapsed() < LIFETIME && !file.exists() && directory.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whole or not there, for a reader that waits for it.
fn announce(directory: &Path, name: &str) {
    let temporary = directory.join(format!("{name}.tmp"));
    let mut text = format!("{}\n", id());
    text += &fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    fs::write(&temporary, text).expect("write the announcement");
    fs::rename(&temporary, directory.join(name)).expect("publish the announcement");
}

fn daemon(directory: &Path, number: &str) {
    if number == "1" {
        let mut worker = Command::new(std::env::current_exe().expect("this program"));
        worker.arg("worker").arg(directory);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut worker, 0);
        let quiet = worker.stdin(Stdio::null()).stdout(Stdio::null());
        let started = quiet.stderr(Stdio::null()).spawn();
        started.map(drop).expect("a worker");
    }
    announce(directory, &format!("daemon{number}"));
    live_until(&directory.join(format!("end-daemon{number}")));
    // As if killed: no handler, no destructor.
    #[cfg(unix)]
    // SAFETY: the signal goes to this process alone.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGKILL);
    }
    exit(1);
}

fn worker(directory: &Path) {
    let _lock = WorkerLock::try_acquire(&directory.join("lock"))
        .expect("open the lock")
        .expect("the lock is taken");
    announce(directory, "worker");
    live_until(&directory.join("start-daemon2"));
    let image = std::env::current_exe().expect("this program");
    let args = ["daemon".into(), directory.into(), "2".into()];
    let log = directory.join("daemon2.log");
    let env: Vec<_> = std::env::vars_os().collect();
    if directory.exists() {
        detach_daemon(&image, &args, &env, Some(&log)).expect("start a daemon");
    }
    live_until(&directory.join("end-worker"));
}
