#![cfg(windows)]

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Handle = *mut c_void;
type Bool = i32;

const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
const ERROR_LOCK_VIOLATION: i32 = 33;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_OBJECT_0: u32 = 0x0000_0000;

const LOCK_LAUNCHER_OFFSET: u64 = u64::MAX - 2;
const LOCK_HOLDER_OFFSET: u64 = u64::MAX - 1;

const HOLDER: &str = env!("CARGO_BIN_EXE_meridian-hold");

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: Handle,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LockFileEx(
        h_file: Handle,
        dw_flags: u32,
        dw_reserved: u32,
        n_number_of_bytes_to_lock_low: u32,
        n_number_of_bytes_to_lock_high: u32,
        lp_overlapped: *mut Overlapped,
    ) -> Bool;
    fn UnlockFileEx(
        h_file: Handle,
        dw_reserved: u32,
        n_number_of_bytes_to_unlock_low: u32,
        n_number_of_bytes_to_unlock_high: u32,
        lp_overlapped: *mut Overlapped,
    ) -> Bool;
    fn OpenProcess(dw_desired_access: u32, b_inherit_handle: Bool, dw_process_id: u32) -> Handle;
    fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: u32) -> u32;
    fn CloseHandle(h_object: Handle) -> Bool;
}

fn try_lock_byte(file: &File, offset: u64) -> bool {
    let mut ov = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: offset as u32,
        offset_high: (offset >> 32) as u32,
        h_event: ptr::null_mut(),
    };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut ov,
        )
    };
    if ok != 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    assert_eq!(
        err.raw_os_error(),
        Some(ERROR_LOCK_VIOLATION),
        "unexpected LockFileEx error: {err}"
    );
    false
}

fn unlock_byte(file: &File, offset: u64) {
    let mut ov = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: offset as u32,
        offset_high: (offset >> 32) as u32,
        h_event: ptr::null_mut(),
    };
    unsafe {
        UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut ov);
    }
}

fn until<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = f() {
            return value;
        }
        assert!(Instant::now() < end, "timed out");
        sleep(Duration::from_millis(10));
    }
}

fn frame(op: u8, data: &[u8]) -> Vec<u8> {
    let mut bytes = ((data.len() + 1) as u32).to_be_bytes().to_vec();
    bytes.push(op);
    bytes.extend(data);
    bytes
}

fn send(pipe: &mut File, data: &[u8]) {
    pipe.write_all(&frame(b'I', data)).unwrap();
}

struct Run {
    dir: PathBuf,
    log_path: PathBuf,
    pipe_name: String,
    holder: Child,
    launcher_lock: Option<File>,
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.holder.try_wait().unwrap().is_none() {
            let _ = self.holder.kill();
        }
        let _ = self.holder.wait();
        self.launcher_lock.take();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Run {
    fn launch_ps(script: &str, hold_launcher_lock: bool) -> Self {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let id = NUMBER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("hold-win-{pid}-{id}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("log");
        let pipe_name = format!(r"\\.\pipe\meridian-hold-test-{pid}-{id}");

        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&log_path)
            .unwrap();
        let launcher_lock = if hold_launcher_lock {
            assert!(try_lock_byte(&file, LOCK_LAUNCHER_OFFSET));
            Some(file)
        } else {
            drop(file);
            None
        };

        let holder = Command::new(HOLDER)
            .current_dir(&dir)
            .arg(&log_path)
            .arg(&pipe_name)
            .args([
                "--",
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .spawn()
            .unwrap();

        Self {
            dir,
            log_path,
            pipe_name,
            holder,
            launcher_lock,
        }
    }

    fn connect(&self) -> Option<(File, String)> {
        let mut pipe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.pipe_name)
            .ok()?;
        let mut msg = String::new();
        BufReader::new(&mut pipe).read_line(&mut msg).ok()?;
        if msg.is_empty() {
            return None;
        }
        Some((pipe, msg))
    }

    fn admission(&mut self) -> Result<(File, u64, usize), ExitStatus> {
        let result = until(|| {
            if let Some(status) = self.holder.try_wait().unwrap() {
                return Some(Err(status));
            }
            self.connect().filter(|(_, m)| m.starts_with("OK ")).map(Ok)
        });
        // Drop launcher byte A after receiving OK 2 ... or observing holder exit.
        self.launcher_lock.take();
        let (pipe, msg) = result?;
        let words: Vec<_> = msg.split_whitespace().collect();
        assert_eq!(&words[..2], &["OK", "2"]);
        assert!(words[5].starts_with("ft:"), "holder birth: {}", words[5]);
        assert!(words[7].starts_with("ft:"), "harness birth: {}", words[7]);
        assert_eq!(words[4..].join(" "), self.records()[0].2);
        Ok((pipe, words[2].parse().unwrap(), words[3].parse().unwrap()))
    }

    fn writer(&mut self) -> (File, u64, usize) {
        self.admission().unwrap()
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(&self.log_path).unwrap()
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
                    String::from_utf8(line[i + 1..].to_owned())
                        .unwrap()
                        .trim_end_matches('\r')
                        .to_owned(),
                ))
            })
            .collect()
    }

    fn open_probe(&self) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&self.log_path)
            .unwrap()
    }

    fn assert_unlocked(&self) {
        let probe = self.open_probe();
        assert!(try_lock_byte(&probe, LOCK_LAUNCHER_OFFSET));
        unlock_byte(&probe, LOCK_LAUNCHER_OFFSET);
        assert!(try_lock_byte(&probe, LOCK_HOLDER_OFFSET));
        unlock_byte(&probe, LOCK_HOLDER_OFFSET);
    }

    fn finished_with_prefix(&mut self, prefix: &str, group_suffix: &str) {
        assert!(until(|| self.holder.try_wait().unwrap()).success());
        self.assert_unlocked();
        let records = self.records();
        for (n, r) in records.iter().enumerate() {
            assert_eq!(r.0, n as u64 + 1);
        }
        let last = records.last().unwrap();
        assert_eq!(last.1, "exit");
        assert!(
            last.2.starts_with(prefix) && last.2.ends_with(group_suffix),
            "unexpected exit record: {}",
            last.2
        );
    }
}

#[test]
fn start_fence_and_io_frames() {
    let script = r#"
while ($null -ne ($line = [Console]::In.ReadLine())) {
    if ($line -eq 'quit') { exit 23 }
    [Console]::Out.WriteLine("ack:$line")
    [Console]::Error.WriteLine("err:$line")
}
exit 0
"#;
    let mut r = Run::launch_ps(script, true);
    let (mut pipe, seq, end) = r.writer();
    assert_eq!(seq, 1);
    assert!(end > 0);
    send(&mut pipe, b"alpha");
    send(&mut pipe, b"beta");
    send(&mut pipe, b"quit");
    drop(pipe);
    r.finished_with_prefix("code 23 ", "group clean");

    let rec = r.records();
    let outs: Vec<_> = rec
        .iter()
        .filter(|v| v.1 == "out")
        .map(|v| v.2.as_str())
        .collect();
    let errs: Vec<_> = rec
        .iter()
        .filter(|v| v.1 == "err")
        .map(|v| v.2.as_str())
        .collect();
    assert_eq!(outs, vec!["ack:alpha", "ack:beta"]);
    assert_eq!(errs, vec!["err:alpha", "err:beta"]);
}

#[test]
fn concurrent_writer_refused_and_stop_escalates() {
    let script = "Start-Sleep -Seconds 30";
    let mut r = Run::launch_ps(script, true);
    let (mut pipe, _, _) = r.writer();

    let (_, busy_msg) = until(|| r.connect());
    assert_eq!(busy_msg, "BUSY\n");

    pipe.write_all(&frame(b'?', b"")).unwrap();
    let mut refused = [0u8; 12];
    pipe.read_exact(&mut refused).unwrap();
    assert_eq!(&refused, b"ERR request\n");

    pipe.write_all(&frame(b'T', b"")).unwrap();
    pipe.read_exact(&mut refused).unwrap();
    assert_eq!(&refused, b"ERR request\n");

    let start = Instant::now();
    pipe.write_all(&frame(b'T', &300_u32.to_be_bytes()))
        .unwrap();
    drop(pipe);
    r.finished_with_prefix("code ", "group clean");
    assert!(start.elapsed() >= Duration::from_millis(280));
    assert!(r.records().iter().any(|v| v.1 == "stop"));
}

#[test]
fn launcher_dead_before_handoff_aborts() {
    let script = "Set-Content -Path ran -Value yes; exit 0";
    let mut r = Run::launch_ps(script, false);
    let status = until(|| r.holder.try_wait().unwrap());
    assert!(!status.success());
    assert!(r.records().is_empty());
    sleep(Duration::from_millis(100));
    assert!(!r.dir.join("ran").exists());
}

#[test]
fn lock_handoff_and_alive_check() {
    let script = r#"
while ($null -ne ($line = [Console]::In.ReadLine())) {
    if ($line -eq 'quit') { exit 0 }
}
"#;
    let mut r = Run::launch_ps(script, true);
    // Before dropping launcher lock, wait until holder has started and locked byte B.
    let (mut pipe, _) = until(|| r.connect().filter(|(_, m)| m.starts_with("OK ")));
    let probe = r.open_probe();
    assert!(!try_lock_byte(&probe, LOCK_LAUNCHER_OFFSET));
    assert!(!try_lock_byte(&probe, LOCK_HOLDER_OFFSET));

    // Drop launcher byte A; byte A becomes free while byte B stays locked by holder.
    r.launcher_lock.take();
    assert!(try_lock_byte(&probe, LOCK_LAUNCHER_OFFSET));
    unlock_byte(&probe, LOCK_LAUNCHER_OFFSET);
    assert!(!try_lock_byte(&probe, LOCK_HOLDER_OFFSET));

    send(&mut pipe, b"quit");
    drop(pipe);
    r.finished_with_prefix("code 0 ", "group clean");
}

#[test]
fn job_object_cleans_up_descendants() {
    let script = r#"
$child = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden
Set-Content -Path child.pid -Value $child.Id
Start-Sleep -Seconds 60
"#;
    let mut r = Run::launch_ps(script, true);
    let (mut pipe, _, _) = r.writer();
    let child_pid = until(|| {
        fs::read_to_string(r.dir.join("child.pid"))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
    });

    pipe.write_all(&frame(b'T', &50_u32.to_be_bytes())).unwrap();
    drop(pipe);
    r.finished_with_prefix("code ", "group clean");

    // Verify the descendant process was terminated by TerminateJobObject.
    until(|| {
        let h = unsafe { OpenProcess(SYNCHRONIZE, 0, child_pid) };
        if h.is_null() {
            return Some(());
        }
        let rc = unsafe { WaitForSingleObject(h, 0) };
        unsafe {
            CloseHandle(h);
        }
        (rc == WAIT_OBJECT_0).then_some(())
    });
}

#[test]
fn cache_deadline_closes_stdin() {
    let script = r#"
while ($null -ne ($line = [Console]::In.ReadLine())) {
    [Console]::Out.WriteLine("saw:$line")
}
exit 0
"#;
    let mut r = Run::launch_ps(script, true);
    let (mut pipe, _, _) = r.writer();
    let deadline_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 250;
    pipe.write_all(&frame(b'D', &deadline_ms.to_be_bytes()))
        .unwrap();
    drop(pipe);
    r.finished_with_prefix("code 0 ", "group clean");
    assert!(r.records().iter().any(|v| v.1 == "close"));
}

#[test]
fn close_frame_drains_queued_inputs() {
    let script = r#"
while ($null -ne ($line = [Console]::In.ReadLine())) {
    [Console]::Out.WriteLine("got:$line")
}
exit 0
"#;
    let mut r = Run::launch_ps(script, true);
    let (mut pipe, _, _) = r.writer();
    send(&mut pipe, b"one");
    send(&mut pipe, b"two");
    send(&mut pipe, b"three");
    pipe.write_all(&frame(b'C', b"")).unwrap();
    drop(pipe);
    r.finished_with_prefix("code 0 ", "group clean");
    let rec = r.records();
    assert!(rec.iter().any(|v| v.1 == "close"));
    let outs: Vec<_> = rec
        .iter()
        .filter(|v| v.1 == "out")
        .map(|v| v.2.as_str())
        .collect();
    assert_eq!(outs, vec!["got:one", "got:two", "got:three"]);
}
