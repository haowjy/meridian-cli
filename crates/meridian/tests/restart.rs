#![cfg(all(unix, feature = "crash-points"))]

use std::{
    fs,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

const CLI: &str = env!("CARGO_BIN_EXE_meridian-next");
const FAKE: &str = env!("CARGO_BIN_EXE_fake-claude");

struct Daemon(Child, PathBuf);
impl Drop for Daemon {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|state| state.is_none()) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
        let _ = fs::remove_file(&self.1);
    }
}
fn until(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(12), "timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn start(home: &Path, mars: &Path, point: Option<&str>) -> Daemon {
    let mut command = Command::new(CLI);
    command
        .arg("daemon")
        .arg("--home")
        .arg(home)
        .env_clear()
        .env("MERIDIAN_NEXT_TEST_MARS", mars)
        .env("MERIDIAN_NEXT_TEST_CLAUDE", FAKE)
        .env("MERIDIAN_NEXT_TEST_CACHE_SECS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if let Some(point) = point {
        command.env("MERIDIAN_NEXT_CRASH_POINT", point);
    }
    let uid = unsafe { libc::geteuid() };
    let hash = hex::encode(Sha256::digest(
        home.join("run/daemon").as_os_str().as_encoded_bytes(),
    ));
    let socket = PathBuf::from(format!("/tmp/meridian-next-{uid}/{}.sock", &hash[..32]));
    let mut daemon = Daemon(command.spawn().unwrap(), socket.clone());
    until(|| {
        assert!(
            daemon.0.try_wait().unwrap().is_none(),
            "daemon exited before listening"
        );
        std::os::unix::net::UnixStream::connect(&socket).is_ok()
    });
    daemon
}
fn cli(home: &Path, cwd: &Path, args: &[&str]) -> Value {
    let output = Command::new(CLI)
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("MERIDIAN_NEXT_HOME", home)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn writer_handoff_recovers_the_one_frame_after_daemon_abort() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let home = root.join("state-home");
    let mars = root.join("mars");
    fs::write(&mars, r#"#!/bin/sh
printf '%s\n' '{"version":4,"agent_body":"Answer briefly.","routing":{"harness":"claude","harness_model":"haiku"},"skills":{"loaded":[]},"tools":{"rules":[]}}'
"#).unwrap();
    fs::set_permissions(&mars, fs::Permissions::from_mode(0o700)).unwrap();
    let holder = Path::new(CLI).with_file_name("meridian-hold");
    assert!(
        holder.is_file(),
        "build meridian-hold before running this integration test"
    );
    let mut first = start(&home, &mars, Some("after_frame_written"));
    let spawn = cli(
        &home,
        &root,
        &["spawn", "-a", "proof", "-p", "slow", "--json"],
    );
    let handle = spawn["handle"].as_str().unwrap();
    until(|| first.0.try_wait().unwrap().is_some());
    assert_eq!(first.0.wait().unwrap().signal(), Some(libc::SIGABRT));

    let _daemon = start(&home, &mars, None);
    let wait = cli(
        &home,
        &root,
        &["spawn", "wait", handle, "--timeout", "10", "--json"],
    );
    let show = cli(&home, &root, &["spawn", "show", handle, "--json"]);
    assert_eq!(wait["threads"][0]["report"], "pineapple");
    assert_eq!(show["status"], "ok");
    assert_eq!(show["intents"].as_array().unwrap().len(), 1);
    assert_eq!(show["intents"][0]["state"], "accepted");

    let report = Path::new(show["report_path"].as_str().unwrap());
    let thread = report.parent().unwrap().parent().unwrap();
    let log = thread.join("runs/1.log");
    until(|| {
        let show = cli(&home, &root, &["spawn", "show", handle, "--json"]);
        show["process"] == "dormant"
    });
    let records = fs::read_to_string(log).unwrap();
    assert_eq!(
        records
            .lines()
            .filter(|l| l.split(' ').nth(1) == Some("in"))
            .count(),
        1
    );
    let journal = fs::read_to_string(thread.join("journal.jsonl")).unwrap();
    assert!(
        !journal.contains("wait.consumed"),
        "owner's wait must not consume"
    );
    assert_eq!(fs::read_to_string(report).unwrap(), "pineapple");
}
