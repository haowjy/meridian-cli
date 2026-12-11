#![cfg(unix)]
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::{
    fd::{AsRawFd, OwnedFd},
    unix::{
        fs::{DirBuilderExt, OpenOptionsExt},
        net::UnixStream,
        process::CommandExt,
    },
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}
const HOLDER: &str = env!("CARGO_BIN_EXE_meridian-hold");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
fn until<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = f() {
            return value;
        }
        assert!(Instant::now() < end, "timed out");
        sleep(Duration::from_millis(5));
    }
}
struct Run {
    dir: PathBuf,
    holder: Child,
    lock: Option<File>,
}
impl Drop for Run {
    fn drop(&mut self) {
        if self.holder.try_wait().unwrap().is_none() {
            let _ = self.holder.kill();
        }
        let _ = self.holder.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Run {
    fn launch(fault: &str) -> Self {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let dir = Path::new("/tmp").join(format!(
            "hold-{}-{}",
            std::process::id(),
            NUMBER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(dir.join("log"))
            .unwrap();
        file.lock().unwrap();
        let fd = file.as_raw_fd();
        let mut cmd = Command::new(HOLDER);
        if !fault.is_empty() {
            let lib = dir.join("fault.so");
            assert!(
                Command::new("cc")
                    .args(["-shared", "-fPIC"])
                    .arg(Path::new(FIXTURES).join("fault.c"))
                    .arg("-o")
                    .arg(&lib)
                    .status()
                    .unwrap()
                    .success()
            );
            fs::write(dir.join("fault"), []).unwrap();
            cmd.env(
                if cfg!(target_os = "macos") {
                    "DYLD_INSERT_LIBRARIES"
                } else {
                    "LD_PRELOAD"
                },
                lib,
            )
            .env("HOLD_TEST_FAULT", fault)
            .env("HOLD_TEST_FD", fd.to_string())
            .env("HOLD_TEST_FLAG", dir.join("fault"));
        }
        cmd.current_dir(&dir)
            .arg(fd.to_string())
            .args(["sock", "--", "sh"])
            .arg(Path::new(FIXTURES).join("fake.sh"));
        unsafe {
            cmd.pre_exec(move || {
                // Clear CLOEXEC in this child only; concurrent launches cannot inherit the lock.
                if fcntl(fd, 2, 0) < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        if fault == "eio" {
            cmd.stderr(File::create(dir.join("holder.stderr")).unwrap());
        }
        let holder = cmd.spawn().unwrap();
        Self {
            dir,
            holder,
            lock: Some(file),
        }
    }
    fn connect(&self) -> Option<(UnixStream, String)> {
        let mut sock = UnixStream::connect(self.dir.join("sock")).ok()?;
        // Darwin may have already received BUSY and EOF before setsockopt.
        if let Err(e) = sock.set_read_timeout(Some(Duration::from_secs(2))) {
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        }
        let mut msg = String::new();
        BufReader::new(&mut sock).read_line(&mut msg).ok()?;
        Some((sock, msg))
    }
    fn writer(&mut self) -> (UnixStream, u64, usize) {
        self.admission().unwrap()
    }
    fn admission(&mut self) -> Result<(UnixStream, u64, usize), ExitStatus> {
        let result = until(|| {
            if let Some(s) = self.holder.try_wait().unwrap() {
                return Some(Err(s));
            }
            self.connect().filter(|(_, m)| m.starts_with("OK ")).map(Ok)
        });
        // Handoff: keep our copy until admission OR observed child death. Never unlock
        // the shared description explicitly: closing just our copy preserves its lock.
        self.lock.take();
        let (sock, msg) = result?;
        let words: Vec<_> = msg.split_whitespace().collect();
        assert_eq!(&words[..2], &["OK", "2"]);
        assert_eq!(words[4..].join(" "), self.records()[0].2);
        Ok((sock, words[2].parse().unwrap(), words[3].parse().unwrap()))
    }
    fn bytes(&self) -> Vec<u8> {
        fs::read(self.dir.join("log")).unwrap()
    }
    fn records(&self) -> Vec<(u64, String, String)> {
        self.bytes()
            .split_inclusive(|&b| b == b'\n')
            .filter_map(|line| {
                let line = line.strip_suffix(b"\t!\n")?;
                let i = line.iter().position(|&b| b == b'\t').unwrap();
                let mut fields = str::from_utf8(&line[..i]).unwrap().split(' ');
                let seq = fields.next()?.parse().unwrap();
                let kind = fields.next()?.to_owned();
                let size: usize = fields.next()?.parse().unwrap();
                assert_eq!(
                    line.len() - i - 1,
                    if kind == "in" {
                        size
                    } else {
                        size.min(1 << 20)
                    }
                );
                Some((
                    seq,
                    kind,
                    String::from_utf8(line[i + 1..].to_owned()).unwrap(),
                ))
            })
            .collect()
    }
    fn unlocked(&self) {
        File::open(self.dir.join("log"))
            .unwrap()
            .try_lock()
            .unwrap();
    }
    fn finished(&mut self, status: &str) {
        assert!(until(|| self.holder.try_wait().unwrap()).success());
        self.unlocked();
        assert!(!self.dir.join("sock").exists());
        let records = self.records();
        for (n, r) in records.iter().enumerate() {
            assert_eq!(r.0, n as u64 + 1)
        }
        let last = records.last().unwrap();
        assert_eq!((&*last.1, &*last.2), ("exit", status));
    }
    fn killed(&mut self) {
        self.holder.kill().unwrap();
        assert!(self.admission().is_err());
        self.unlocked();
    }
}
fn frame(op: u8, data: &[u8]) -> Vec<u8> {
    let mut bytes = ((data.len() + 1) as u32).to_be_bytes().to_vec();
    bytes.push(op);
    bytes.extend(data);
    bytes
}
fn send(s: &mut UnixStream, data: &[u8]) {
    s.write_all(&frame(b'I', data)).unwrap()
}
#[test]
fn killed_writer_fences_complete_and_partial_frames() {
    let mut r = Run::launch("");
    let (mut s, _, _) = r.writer();
    send(&mut s, b"gate");
    until(|| r.dir.join("gated").exists().then_some(()));
    let mut pad = b"pad:".to_vec();
    pad.resize(1_100_000, b'x');
    let mut burst = frame(b'I', &pad);
    for n in 0..120 {
        burst.extend(frame(b'I', format!("{n}").as_bytes()))
    }
    burst.extend_from_slice(&frame(b'I', b"never")[..7]);
    fs::write(r.dir.join("burst"), burst).unwrap();
    let mut old = Command::new("sh")
        .current_dir(&r.dir)
        .args(["-c", "cat burst; touch sent; exec sleep 30"])
        .stdout(Stdio::from(OwnedFd::from(s)))
        .spawn()
        .unwrap();
    until(|| r.dir.join("sent").exists().then_some(()));
    old.kill().unwrap();
    old.wait().unwrap();
    let (mut new, seq, end) = r.writer();
    let bytes = r.bytes();
    assert_eq!(
        bytes[..end].iter().filter(|&&b| b == b'\n').count() as u64,
        seq
    );
    assert!(bytes[..end].windows(10).any(|b| b == b"in 3\t119\t!"));
    send(&mut new, b"quit");
    fs::write(r.dir.join("release-stdin"), []).unwrap();
    r.finished("code 23 group clean");
    let rec = r.records();
    assert!(rec.iter().any(|v| v.1 == "out" && v.2 == "padded:1100000"));
    for (kind, prefix) in [("in", ""), ("out", "ack:"), ("err", "err:")] {
        let got: Vec<_> = rec
            .iter()
            .filter(|v| {
                v.1 == kind
                    && !matches!(v.2.as_str(), "quit" | "gate" | "padded:1100000")
                    && !v.2.starts_with("pad:")
            })
            .map(|v| v.2.clone())
            .collect();
        assert_eq!(
            got,
            (0..120).map(|n| format!("{prefix}{n}")).collect::<Vec<_>>()
        );
    }
}
#[test]
fn concurrent_writer_refused() {
    let mut r = Run::launch("");
    let (mut s, _, _) = r.writer();
    assert_eq!(r.connect().unwrap().1, "BUSY\n");
    s.write_all(&frame(b'?', b"")).unwrap();
    let mut refused = [0; 12];
    s.read_exact(&mut refused).unwrap();
    assert_eq!(&refused, b"ERR request\n");
    send(&mut s, b"ignore");
    until(|| r.dir.join("ignoring").exists().then_some(()));
    s.write_all(&frame(b'S', &[15])).unwrap();
    s.write_all(&frame(b'T', b"")).unwrap();
    s.read_exact(&mut refused).unwrap();
    assert_eq!(&refused, b"ERR request\n");
    let start = Instant::now();
    s.write_all(&frame(b'T', &700_u32.to_be_bytes())).unwrap();
    drop(s);
    r.finished("signal 9 group clean");
    assert!(start.elapsed() >= Duration::from_millis(700));
}
#[test]
fn stop_signal_failure_does_not_lose_status() {
    for mode in ["deny-term", "deny-kill"] {
        let mut r = Run::launch(mode);
        let (mut s, _, _) = r.writer();
        send(&mut s, b"trap-term");
        until(|| r.dir.join("ignoring").exists().then_some(()));
        s.write_all(&frame(b'T', &0_u32.to_be_bytes())).unwrap();
        let mut reply = String::new();
        BufReader::new(&mut s).read_line(&mut reply).unwrap();
        assert_eq!(reply, "ERR signal\n");
        send(&mut s, b"quit");
        r.finished("code 23 group clean");
    }
}
#[test]
fn stop_racing_exit_preserves_status() {
    let mut r = Run::launch("exit-race");
    let (mut s, _, _) = r.writer();
    s.write_all(&frame(b'T', &0_u32.to_be_bytes())).unwrap();
    r.finished("signal 9 group clean");
}
#[test]
fn failed_group_cleanup_is_recorded() {
    let mut r = Run::launch("deny-kill");
    let (mut s, _, _) = r.writer();
    send(&mut s, b"residual");
    let pid = until(|| {
        fs::read_to_string(r.dir.join("residual"))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
    });
    send(&mut s, b"quit");
    r.finished("code 23 group left");
    assert!(
        Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
}
#[test]
fn killed_holder_releases_lock_and_stdin() {
    let mut r = Run::launch("");
    let (mut s, _, _) = r.writer();
    send(&mut s, b"linger");
    until(|| r.dir.join("lingering").exists().then_some(()));
    let first = r.records().remove(0).2;
    let words: Vec<_> = first.split(' ').collect();
    assert_eq!(words[0], r.holder.id().to_string());
    let pid = words[2];
    assert_eq!(words[4], pid);
    let ps = Command::new("ps")
        .args(["-o", "pgid=", "-p", pid])
        .output()
        .unwrap();
    assert_eq!(str::from_utf8(&ps.stdout).unwrap().trim(), pid);
    r.killed();
    until(|| r.dir.join("saw-eof").exists().then_some(()));
}
#[test]
fn killed_during_start_never_execs() {
    for mode in ["torn", "named"] {
        let mut r = Run::launch(mode);
        until(|| {
            let bytes = r.bytes();
            (if mode == "torn" {
                !bytes.is_empty()
            } else {
                bytes.ends_with(b"\n")
            })
            .then_some(())
        });
        r.killed();
        assert_eq!(r.records().len(), usize::from(mode == "named"));
        sleep(Duration::from_millis(100));
        assert!(!r.dir.join("ran").exists());
    }
}
#[test]
fn exit_without_writer() {
    let mut r = Run::launch("");
    let (mut s, _, _) = r.writer();
    send(&mut s, b"residual");
    let pid = until(|| {
        fs::read_to_string(r.dir.join("residual"))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
    });
    send(&mut s, b"sleep");
    s.write_all(&frame(b'C', b"")).unwrap();
    drop(s);
    r.finished("code 0 group clean");
    assert!(r.dir.join("saw-eof").exists());
    until(|| {
        let ps = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .unwrap();
        let state = str::from_utf8(&ps.stdout).unwrap().trim();
        (state.is_empty() || state.starts_with('Z')).then_some(())
    });
}
#[test]
fn stalled_reader_cannot_block_output() {
    let mut r = Run::launch("");
    let (mut s, _, _) = r.writer();
    let _stalled = File::open(r.dir.join("log")).unwrap();
    send(&mut s, b"long");
    send(&mut s, b"burst");
    send(&mut s, b"quit");
    r.finished("code 23 group clean");
    let records = r.records();
    assert!(records.iter().any(|v| v.1 == "out" && v.2.len() == 1 << 20));
    assert_eq!(records.iter().filter(|v| v.1 == "out").count(), 4097);
}
#[test]
fn full_disk_retries_short_append() {
    let mut r = Run::launch("full");
    let (mut s, _, _) = r.writer();
    send(&mut s, b"burst");
    send(&mut s, b"quit");
    until(|| (r.bytes().len() == 4096).then_some(()));
    sleep(Duration::from_millis(300));
    assert!(!r.dir.join("burst-done").exists());
    assert_eq!(r.bytes().len(), 4096);
    fs::remove_file(r.dir.join("fault")).unwrap();
    r.finished("code 23 group clean");
    let rec = r.records();
    let got: Vec<_> = rec
        .iter()
        .filter(|v| v.1 == "out")
        .map(|v| v.2.as_str())
        .collect();
    assert_eq!(
        got,
        (0..4096)
            .map(|n| format!("{n:06}:{:0250}", 0))
            .collect::<Vec<_>>()
    );
    let mut r = Run::launch("exit-full");
    let (mut s, _, _) = r.writer();
    send(&mut s, b"quit");
    drop(s);
    until(|| r.bytes().ends_with(b"exit 19\tco").then_some(()));
    assert!(File::open(r.dir.join("log")).unwrap().try_lock().is_err());
    fs::remove_file(r.dir.join("fault")).unwrap();
    r.finished("code 23 group clean");
}
#[test]
fn fatal_append_releases_lock_and_stdin() {
    let mut r = Run::launch("eio");
    let (mut s, _, _) = r.writer();
    send(&mut s, b"unlogged");
    assert!(!until(|| r.holder.try_wait().unwrap()).success());
    r.unlocked();
    assert_eq!(r.records().len(), 1);
    assert!(
        fs::read_to_string(r.dir.join("holder.stderr"))
            .unwrap()
            .contains("os error 5")
    );
    until(|| r.dir.join("saw-eof").exists().then_some(()));
}
#[cfg(target_os = "linux")]
#[test]
fn adopted_detached_worker_survives() {
    let mut r = Run::launch("");
    let (mut s, _, _) = r.writer();
    assert!(
        Command::new("mkfifo")
            .arg(r.dir.join("release-worker"))
            .status()
            .unwrap()
            .success()
    );
    send(&mut s, b"detached");
    until(|| r.dir.join("detached").exists().then_some(()));
    send(&mut s, b"quit");
    r.finished("code 23 group clean");
    let writer = OpenOptions::new()
        .write(true)
        .custom_flags(0o4000)
        .open(r.dir.join("release-worker"))
        .unwrap();
    writeln!(&writer, "alive").unwrap();
    until(|| (fs::read_to_string(r.dir.join("survived")).ok()?.trim() == "alive").then_some(()));
}
