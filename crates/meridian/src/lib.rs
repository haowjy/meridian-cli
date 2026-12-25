//! What Meridian's own daemon and workers need from the system: a lock that says a worker lives, and
//! a daemon that outlives whoever starts it. Starting a coding CLI is `meridian-engine`'s.

#[cfg_attr(unix, path = "platform/unix.rs")]
#[cfg_attr(windows, path = "platform/windows.rs")]
mod platform;

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::Path;

/// An exclusive lock on a file, held as long as this program lives. No child ever holds it.
#[derive(Debug)]
pub struct WorkerLock {
    _file: File,
}

impl WorkerLock {
    /// Create the file if needed and lock it. `None` when another program holds it.
    pub fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let file = platform::open_shared(path, true)?;
        Ok(platform::try_lock(&file)?.then_some(Self { _file: file }))
    }

    /// Whether nobody holds the lock. It takes the lock for an instant to find out.
    pub fn is_free(path: &Path) -> io::Result<bool> {
        match platform::open_shared(path, false) {
            Ok(file) => platform::try_lock(&file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }
}

/// Start a daemon outside the tree of whoever starts it, with this environment (on Linux, a
/// transient systemd user service also inherits the user service manager's environment).
/// Never call it from inside a contained CLI on Windows: the daemon would die with that CLI's job.
pub fn detach_daemon(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    stderr_log: Option<&Path>,
) -> io::Result<()> {
    let image = std::path::absolute(image)?;
    let log = stderr_log.map(std::path::absolute).transpose()?;
    platform::detach(&image, args, env, log.as_deref())
}
