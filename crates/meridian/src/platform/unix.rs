#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod linux;

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

fn check(result: i32) -> io::Result<i32> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        result => Ok(result),
    }
}

pub fn open_shared(path: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new().append(true).create(create).open(path)
}

pub fn open_for_check(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub fn detach(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if linux::start_service(image, args, env, log) {
        return Ok(());
    }
    let mut command = Command::new(image);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(match log {
            Some(log) => Stdio::from(open_shared(log, true)?),
            None => Stdio::null(),
        });
    // SAFETY: only async-signal-safe calls. The first child leaves at once, and the second goes on
    // to exec; its failure still reaches `spawn` through the pipe both inherited.
    unsafe {
        command.pre_exec(|| {
            check(libc::setsid())?;
            if check(libc::fork())? > 0 {
                libc::_exit(0);
            }
            Ok(())
        });
    }
    command.spawn()?.wait().map(drop)
}
