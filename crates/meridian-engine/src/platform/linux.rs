use super::RunningProcess;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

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
    let state = fields.next()?;
    let ppid = fields.next()?.parse().ok()?;
    let threads: u32 = fields.nth(15)?.parse().ok()?;
    let started = fields.nth(1)?.parse().ok()?;
    // The state is the first thread's alone. Once that has exited, the others still run.
    let running = !matches!(state, "Z" | "X") || threads > 1;
    Some(Stat {
        running,
        ppid,
        started,
    })
}

/// `None` when no process with that number runs. A zombie with no other thread runs nothing.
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

/// `None` when it can't be read, or reads as empty. Reading one user's environments is enough: a tool
/// can't become another user's without a set-user-ID program, whose environment nobody but root may
/// read.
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

/// A descriptor of the process born then, or `None` when it is gone. It names that one process, so
/// what is done with it can't fall on a later one that was given the number.
fn open(pid: u32, started: u64) -> io::Result<Option<OwnedFd>> {
    // SAFETY: a plain system call; a descriptor returned is new and nothing else owns it.
    let fd = unsafe {
        match libc::syscall(libc::SYS_pidfd_open, pid, 0) {
            ..0 => {
                let error = io::Error::last_os_error();
                return if is_gone(&error) {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
            fd => OwnedFd::from_raw_fd(fd as i32),
        }
    };
    // Looked at only now that the descriptor holds on to whichever process it is.
    let is_it = running(pid)?.is_some_and(|it| it.started == started);
    Ok(is_it.then_some(fd))
}

/// Signal the process born then. Whether it was there to signal.
pub fn signal(pid: u32, started: u64, signal: i32) -> io::Result<bool> {
    let Some(fd) = open(pid, started)? else {
        return Ok(false);
    };
    let null = std::ptr::null::<libc::siginfo_t>();
    // SAFETY: a plain system call on an open descriptor.
    let sent =
        unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd.as_raw_fd(), signal, null, 0) };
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

/// Its descriptor becomes readable once every thread of the process has ended.
pub fn wait_for_exit(pid: u32, started: u64) -> io::Result<()> {
    let Some(fd) = open(pid, started)? else {
        return Ok(());
    };
    let mut watched = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `watched` is one entry and outlives the call.
    while let Err(error) = super::check(unsafe { libc::poll(&mut watched, 1, -1) }) {
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(())
}

fn c_strings(path: &Path, name: &str) -> io::Result<(CString, CString)> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    Ok((path, CString::new(name)?))
}

/// An extended attribute of what is at the path itself, a link too. `None` where it has none of that name.
pub fn attribute(path: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    let (path, name) = c_strings(path, name)?;
    // No attribute can be longer.
    let mut value = vec![0u8; 64 << 10];
    let (start, size) = (value.as_mut_ptr().cast(), value.len());
    // SAFETY: both strings end in NUL, and the kernel writes at most `size` bytes.
    let length = unsafe { libc::lgetxattr(path.as_ptr(), name.as_ptr(), start, size) };
    if length < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA) => Ok(None),
            _ => Err(error),
        };
    }
    value.truncate(length as usize);
    Ok(Some(value))
}

pub fn set_attribute(path: &Path, name: &str, value: &[u8]) -> io::Result<()> {
    let (path, name) = c_strings(path, name)?;
    let (start, size) = (value.as_ptr().cast(), value.len());
    // SAFETY: both strings end in NUL, and the kernel reads `size` bytes.
    super::check(unsafe { libc::lsetxattr(path.as_ptr(), name.as_ptr(), start, size, 0) })?;
    Ok(())
}

pub fn remove_attribute(path: &Path, name: &str) -> io::Result<()> {
    let (path, name) = c_strings(path, name)?;
    // SAFETY: both strings end in NUL.
    super::check(unsafe { libc::lremovexattr(path.as_ptr(), name.as_ptr()) })?;
    Ok(())
}

/// Fails where something is at `to` already, which `rename` would replace if it is an empty directory.
pub fn rename_to_new(from: &Path, to: &Path) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    let (here, new) = (libc::AT_FDCWD, libc::RENAME_NOREPLACE);
    // SAFETY: both strings end in NUL. As a plain system call, since musl has no function for it.
    let renamed = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            here,
            from.as_ptr(),
            here,
            to.as_ptr(),
            new,
        )
    };
    super::check(renamed as i32)?;
    Ok(())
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
