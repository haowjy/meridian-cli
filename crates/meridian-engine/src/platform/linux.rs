use super::RunningProcess;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};

/// Birth times count from boot, so a birth also names the boot.
pub fn birth_prefix() -> io::Result<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Ok(format!("{}/", boot.trim()))
}

struct Stat {
    running: bool,
    ppid: u32,
    started: u64,
}

fn parse_stat(stat: &[u8]) -> Option<Stat> {
    // The command name may itself hold spaces and parentheses, so count from the last one.
    let name_end = stat.iter().rposition(|byte| *byte == b')')?;
    let mut fields = std::str::from_utf8(&stat[name_end + 1..])
        .ok()?
        .split_ascii_whitespace();
    let running = !matches!(fields.next()?, "Z" | "X");
    let ppid = fields.next()?.parse().ok()?;
    let started = fields.nth(17)?.parse().ok()?;
    Some(Stat {
        running,
        ppid,
        started,
    })
}

/// When this process was born. Async-signal-safe.
pub fn own_start() -> io::Result<u64> {
    let mut buffer = [0u8; 1024];
    // SAFETY: the path is NUL-terminated and the kernel writes at most the buffer's size.
    let length = unsafe {
        let fd = super::check(libc::open(c"/proc/self/stat".as_ptr(), libc::O_RDONLY))?;
        let length = libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len());
        let error = (length < 0).then(io::Error::last_os_error);
        libc::close(fd);
        match error {
            Some(error) => return Err(error),
            None => length as usize,
        }
    };
    parse_stat(&buffer[..length])
        .map(|stat| stat.started)
        .ok_or(io::ErrorKind::InvalidData.into())
}

/// `None` when no process with that number runs. A zombie runs nothing.
pub fn running(pid: u32) -> io::Result<Option<RunningProcess>> {
    // One read each: ending a CLI looks at every process on the machine several times.
    let mut buffer = [0u8; 1024];
    let read = File::open(format!("/proc/{pid}/stat")).and_then(|mut it| it.read(&mut buffer));
    let stat = match read {
        Err(error) if is_gone(&error) => return Ok(None),
        length => parse_stat(&buffer[..length?]).ok_or(io::ErrorKind::InvalidData)?,
    };
    Ok(stat.running.then_some(RunningProcess {
        pid,
        ppid: stat.ppid,
        started: stat.started,
    }))
}

fn is_gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

pub fn all_pids() -> io::Result<Vec<u32>> {
    let entries = std::fs::read_dir("/proc")?;
    Ok(entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect())
}

pub fn name(pid: u32) -> String {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm"));
    name.unwrap_or_default().trim_end().to_owned()
}

/// `None` when it can't be read, or reads as empty. Reading one user's environments is enough: a tool can't become another user's without a
/// set-user-ID program, whose environment nobody but root may read.
pub fn environment_has(pid: u32, entry: &[u8]) -> Option<bool> {
    match std::fs::read(format!("/proc/{pid}/environ")) {
        Ok(environ) if environ.split(|byte| *byte == 0).any(|it| it == entry) => Some(true),
        Ok(environ) if !environ.is_empty() => Some(false),
        Err(error) if is_gone(&error) => Some(false),
        _ if owned_by_us(pid) => None,
        _ => Some(false),
    }
}

/// By the real user ID in `status`: the owner of `/proc/<pid>` is root when the process has made
/// itself unreadable.
fn owned_by_us(pid: u32) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:")?.split_whitespace().next());
    let ours = std::fs::metadata("/proc/self").map(|it| it.uid().to_string());
    ours.is_ok_and(|ours| uid == Some(&ours))
}

/// Signal the process born then. The descriptor names one process, so the check and the signal
/// can't fall on different ones. Whether it was there to signal.
pub fn signal(pid: u32, started: u64, signal: i32) -> io::Result<bool> {
    // SAFETY: plain system calls; a descriptor returned is new and nothing else owns it.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
        if fd < 0 {
            let error = io::Error::last_os_error();
            return if is_gone(&error) {
                Ok(false)
            } else {
                Err(error)
            };
        }
        let fd = OwnedFd::from_raw_fd(fd as i32);
        if running(pid)?.is_none_or(|it| it.started != started) {
            return Ok(false);
        }
        let null = std::ptr::null::<libc::siginfo_t>();
        let sent = libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, null, 0);
        if sent < 0 {
            let error = io::Error::last_os_error();
            return if is_gone(&error) {
                Ok(false)
            } else {
                Err(error)
            };
        }
        Ok(true)
    }
}

/// Async-signal-safe.
pub fn close_from(first: i32) {
    // SAFETY: only descriptor numbers are passed. Kernels before 5.9 lack the call.
    unsafe {
        if libc::syscall(libc::SYS_close_range, first, u32::MAX, 0) != 0 {
            super::close_each_from(first);
        }
    }
}

/// Start the daemon as a transient user service, so that it isn't in the control group of whoever
/// started it and doesn't end with that. False when no user service manager took it.
pub fn start_service(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> bool {
    let mut command = Command::new("systemd-run");
    command.args([
        "--user",
        "--quiet",
        "--collect",
        "--working-directory=/",
        "--property=Type=exec",
        // By default the service's end would kill everything it started, workers included.
        "--property=KillMode=process",
    ]);
    if let Some(log) = log {
        let mut property = OsString::from("--property=StandardError=append:");
        property.push(log);
        command.arg(property);
    }
    command.env_clear();
    for variable in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        command.envs(std::env::var_os(variable).map(|value| (variable, value)));
    }
    for (name, value) in env {
        // By name only, so that no value shows in the process list.
        let mut option = OsString::from("--setenv=");
        option.push(name);
        command.arg(option).env(name, value);
    }
    command
        .arg(OsStr::new("--"))
        .arg(image)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
