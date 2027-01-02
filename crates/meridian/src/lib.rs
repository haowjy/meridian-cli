//! Meridian's daemon, its shims, and what they need from the system: a lock that says a shim lives,
//! and a daemon that outlives whoever starts it. Starting a coding CLI is `meridian-engine`'s.

pub mod clones;
pub mod config;
pub mod daemon;
pub mod files;
pub mod git;
pub mod hub;
mod ids;
pub mod image;
pub mod limits;
pub mod machine;
pub mod mars;
pub mod places;
pub mod plain;
pub mod policy_file;
mod python;
pub mod registry;
pub mod service;
pub mod shim;
pub mod skills;
pub mod stores;
pub mod transcripts;
pub mod transport;
pub mod wire;
pub mod works;

#[cfg_attr(unix, path = "platform/unix.rs")]
#[cfg_attr(windows, path = "platform/windows.rs")]
mod platform;

#[cfg(target_os = "linux")]
pub use platform::listens_on;
pub use platform::{Detached, ignore_interrupts, is_link, link, open_in, run_instead};

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Duration;

/// An exclusive lock on a file, held as long as this program lives. No child ever holds it.
#[derive(Debug)]
pub struct ShimLock {
    file: File,
}

impl ShimLock {
    /// Create the file if needed and lock it. `None` when another program holds it.
    pub fn try_acquire(path: &Path) -> io::Result<Option<Self>> {
        let file = platform::open_shared(path, true)?;
        Ok(platform::try_lock(&file)?.then_some(Self { file }))
    }

    /// Like [`try_acquire`](Self::try_acquire), locking byte 0 on Windows so Python Meridian sees it too.
    pub fn try_acquire_first_byte(path: &Path) -> io::Result<Option<Self>> {
        let file = platform::open_shared(path, true)?;
        Ok(platform::try_lock_first(&file)?.then_some(Self { file }))
    }

    /// Create the file, which must not exist yet, and lock it.
    pub fn create_exclusive(path: &Path) -> io::Result<Self> {
        let file = platform::create_private(path)?;
        // Only someone checking whether it is free can hold it, and only for an instant.
        while !platform::try_lock(&file)? {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Self { file })
    }

    /// The locked file, to write to.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Whether nobody holds the lock. It takes the lock for an instant to find out.
    pub fn is_free(path: &Path) -> io::Result<bool> {
        match platform::open_for_check(path) {
            Ok(file) => platform::try_lock(&file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }
}

/// Start a daemon outside the tree of whoever starts it, with this environment (on Linux, a
/// transient systemd user service also inherits the user service manager's environment).
/// It starts none inside a spawn's CLI on Windows, where that would die with the CLI's job, nor on Linux in a sandbox
/// that hides the CLI from it: the spawn's shim has to.
pub fn detach_daemon(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    stderr_log: Option<&Path>,
) -> io::Result<Detached> {
    let image = std::path::absolute(image)?;
    let log = stderr_log.map(std::path::absolute).transpose()?;
    platform::detach(&image, args, env, log.as_deref())
}
