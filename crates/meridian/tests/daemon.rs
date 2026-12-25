//! A worker outlives its daemon, starts the next one, and holds its lock exactly as long as it lives.
//!
//! `[GATE <system>]` lines say what happened; run with `--nocapture` to see them.

use meridian::{WorkerLock, detach_daemon};
use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, Instant};

const FAKE_DAEMON: &str = env!("CARGO_BIN_EXE_fake_daemon");
const LONG: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(300);

macro_rules! report {
    ($($text:tt)*) => {
        println!("[GATE {}] {}", std::env::consts::OS, format!($($text)*))
    };
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(start.elapsed() < LONG, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    // SAFETY: a handle that was opened is used and closed here only.
    unsafe {
        let process = OpenProcess(SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        running
    }
}

fn wait_gone(pid: u32) {
    wait_for(&format!("process {pid} to go"), || {
        (!alive(pid)).then_some(())
    });
}

/// A pipe whose writing end a child would inherit, as a CLI's streams are while it is being started.
#[cfg(windows)]
fn inheritable_pipe() -> (std::io::PipeReader, std::io::PipeWriter) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    let (reader, writer) = std::io::pipe().unwrap();
    let inherit = HANDLE_FLAG_INHERIT;
    // SAFETY: only a flag of an open handle changes.
    let set = unsafe { SetHandleInformation(writer.as_raw_handle(), inherit, inherit) };
    assert_ne!(set, 0);
    (reader, writer)
}

#[test]
fn gate_worker_outlives_daemon_and_starts_daemon() {
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    let announced = |name: &str| {
        let text = wait_for(name, || fs::read_to_string(path(name)).ok());
        let (pid, cgroup) = text.split_once('\n').unwrap();
        (pid.parse::<u32>().unwrap(), cgroup.trim().to_owned())
    };
    let args = ["daemon".into(), directory.path().into(), "1".into()];
    let env: Vec<_> = ["PATH", "SystemRoot"]
        .iter()
        .filter_map(|name| Some((name.into(), std::env::var_os(name)?)))
        .collect();
    #[cfg(windows)]
    let (mut reader, writer) = inheritable_pipe();
    detach_daemon(
        Path::new(FAKE_DAEMON),
        &args,
        &env,
        Some(&path("daemon1.log")),
    )
    .unwrap();
    let (first, unit) = announced("daemon1");
    #[cfg(windows)]
    {
        drop(writer);
        // Only the daemon's end closes the pipe if the daemon holds it too.
        std::io::Read::read_to_end(&mut reader, &mut Vec::new()).unwrap();
        assert!(alive(first), "the daemon inherited another launch's pipe");
        report!("the daemon didn't inherit an inheritable pipe");
    }
    let (worker, _) = announced("worker");
    File::create(path("end-daemon1")).unwrap();
    wait_gone(first);
    std::thread::sleep(SHORT);
    report!(
        "daemon killed: worker alive={}, daemon was in {unit:?}",
        alive(worker)
    );
    assert!(alive(worker), "the worker died with its daemon");
    let lock = path("lock");
    assert!(!WorkerLock::is_free(&lock).unwrap());
    assert!(WorkerLock::try_acquire(&lock).unwrap().is_none());
    File::create(path("start-daemon2")).unwrap();
    let (second, unit) = announced("daemon2");
    report!("the worker started a new daemon, in {unit:?}");
    File::create(path("end-worker")).unwrap();
    wait_gone(worker);
    std::thread::sleep(SHORT);
    assert!(alive(second), "the new daemon died with the worker");
    assert!(
        WorkerLock::is_free(&lock).unwrap(),
        "the new daemon holds the dead worker's lock"
    );
    File::create(path("end-daemon2")).unwrap();
    wait_gone(second);
    assert!(path("daemon2.log").exists());
}
