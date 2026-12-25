use super::RunningProcess;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::ptr::null_mut;

/// From `<sys/proc_info.h>`; the libc crate doesn't have it.
const PROC_ALL_PIDS: u32 = 1;

/// Birth times are wall-clock microseconds, which no reboot repeats.
pub fn birth_prefix() -> io::Result<String> {
    Ok(String::new())
}

/// Async-signal-safe. An error means that no such process runs, or that it is another user's.
fn info(pid: i32) -> io::Result<libc::proc_bsdinfo> {
    // SAFETY: the kernel writes at most the size it is given into `info`, which is plain data.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = size_of_val(&info) as i32;
        let pointer = (&raw mut info).cast();
        if libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, pointer, size) != size {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }
}

fn start(info: &libc::proc_bsdinfo) -> u64 {
    info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
}

/// When this process was born. Async-signal-safe.
pub fn own_start() -> io::Result<u64> {
    // SAFETY: `getpid` can't fail.
    Ok(start(&info(unsafe { libc::getpid() })?))
}

/// `None` when no process of this user with that number runs. A zombie runs nothing, and the
/// kernel answers for it as for no process.
pub fn running(pid: u32) -> io::Result<Option<RunningProcess>> {
    match info(pid as i32) {
        Ok(info) => Ok(Some(RunningProcess {
            pid,
            ppid: info.pbi_ppid,
            started: start(&info),
        })),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ESRCH | libc::EPERM)) => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn all_pids() -> io::Result<Vec<u32>> {
    // SAFETY: a null buffer asks for the size; then the kernel writes at most the buffer's size.
    unsafe {
        let size = super::check(libc::proc_listpids(PROC_ALL_PIDS, 0, null_mut(), 0))?;
        // Room for processes started since.
        let mut pids = vec![0i32; size as usize / size_of::<i32>() + 256];
        let capacity = size_of_val(pids.as_slice()) as i32;
        let pointer = pids.as_mut_ptr().cast();
        let size = super::check(libc::proc_listpids(PROC_ALL_PIDS, 0, pointer, capacity))?;
        pids.truncate(size as usize / size_of::<i32>());
        Ok(pids.into_iter().map(|pid| pid as u32).collect())
    }
}

pub fn name(pid: u32) -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: the kernel writes at most the size it is given.
    let length =
        unsafe { libc::proc_name(pid as i32, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    String::from_utf8_lossy(&buffer[..length.max(0) as usize]).into_owned()
}

/// `None` for any without the entry: for Apple's own programs, `/bin/zsh` among them, the kernel
/// leaves the environment out and reports success.
pub fn environment_has(pid: u32, entry: &[u8]) -> Option<bool> {
    let all = sysctl(&mut [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32]).ok()?;
    let env = procargs2_env(&all)?;
    env.split(|byte| *byte == 0)
        .take_while(|it| !it.is_empty())
        .any(|it| it == entry)
        .then_some(true)
}

/// Skip `argc`, the executable path, NUL padding, and `argc` arguments in a `KERN_PROCARGS2`
/// buffer so command-line arguments aren't mistaken for environment variables.
fn procargs2_env(buffer: &[u8]) -> Option<&[u8]> {
    let argc = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?);
    if argc < 0 {
        return None;
    }
    let mut rest = &buffer[4..];
    let nul = rest.iter().position(|&byte| byte == 0)?;
    rest = &rest[nul..];
    let first_arg = rest.iter().position(|&byte| byte != 0)?;
    rest = &rest[first_arg..];
    for _ in 0..argc {
        let nul = rest.iter().position(|&byte| byte == 0)?;
        rest = &rest[nul + 1..];
    }
    Some(rest)
}

fn sysctl(name: &mut [i32]) -> io::Result<Vec<u8>> {
    let mut size = 0;
    let (pointer, length) = (name.as_mut_ptr(), name.len() as u32);
    // SAFETY: a null buffer asks for the size; then the kernel writes at most `size` bytes.
    unsafe {
        super::check(libc::sysctl(
            pointer,
            length,
            null_mut(),
            &mut size,
            null_mut(),
            0,
        ))?;
        let mut buffer = vec![0u8; size];
        let into = buffer.as_mut_ptr().cast();
        super::check(libc::sysctl(
            pointer,
            length,
            into,
            &mut size,
            null_mut(),
            0,
        ))?;
        buffer.truncate(size);
        Ok(buffer)
    }
}

/// Signal the process born then. Nothing ties the check to the signal here, so a number given out
/// again in between would be hit. Whether it was there to signal.
pub fn signal(pid: u32, started: u64, signal: i32) -> io::Result<bool> {
    if running(pid)?.is_none_or(|it| it.started != started) {
        return Ok(false);
    }
    // SAFETY: a plain system call.
    match super::check(unsafe { libc::kill(pid as i32, signal) }) {
        Ok(_) => Ok(true),
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Async-signal-safe.
pub fn close_from(first: i32) {
    super::close_each_from(first);
}

/// macOS has no service manager a daemon should be handed to.
pub fn start_service(
    _: &Path,
    _: &[OsString],
    _: &[(OsString, OsString)],
    _: Option<&Path>,
) -> bool {
    false
}
