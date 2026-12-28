//! Meridian's daemon, its shims, and what they need from the system: a lock that says a shim lives,
//! and a daemon that outlives whoever starts it. Starting a coding CLI is `meridian-engine`'s.

pub mod config;
pub mod daemon;
pub mod hub;
pub mod image;
pub mod limits;
pub mod machine;
mod mars;
pub mod registry;
pub mod service;
pub mod shim;
pub mod transport;
pub mod wire;

#[cfg_attr(unix, path = "platform/unix.rs")]
#[cfg_attr(windows, path = "platform/windows.rs")]
mod platform;

pub use platform::{Detached, ignore_interrupts};

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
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
/// Inside a spawn's CLI on Windows it starts none, as that would die with the CLI's job: the spawn's shim
/// has to.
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

/// Strip Windows' `\\?\` verbatim prefix from a path when the result fits in `MAX_PATH`.
///
/// `cmd.exe` rejects verbatim paths as its working directory and falls back to `C:\Windows`.
/// Long paths (`>= MAX_PATH` UTF-16 code units) and non-verbatim paths are returned unchanged.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        path.to_str()
            .and_then(strip_verbatim_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| path.to_path_buf())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn strip_verbatim_str(s: &str) -> Option<String> {
    const MAX_PATH: usize = 260;
    let rest = s.strip_prefix(r"\\?\")?;
    let stripped = if let Some(unc) = rest.strip_prefix(r"UNC\") {
        format!(r"\\{unc}")
    } else {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            rest.to_owned()
        } else {
            return None;
        }
    };
    (stripped.encode_utf16().count() < MAX_PATH).then_some(stripped)
}

#[cfg(test)]
mod tests {
    use super::strip_verbatim_str;

    #[test]
    fn strip_verbatim_str_handles_drive_unc_plain_and_long() {
        assert_eq!(
            strip_verbatim_str(r"\\?\C:\foo\bar").as_deref(),
            Some(r"C:\foo\bar")
        );
        assert_eq!(
            strip_verbatim_str(r"\\?\UNC\srv\share\foo").as_deref(),
            Some(r"\\srv\share\foo")
        );
        assert_eq!(strip_verbatim_str(r"C:\foo\bar"), None);
        assert_eq!(strip_verbatim_str(r"\\srv\share\foo"), None);
        assert_eq!(strip_verbatim_str("/tmp/foo"), None);
        assert_eq!(strip_verbatim_str(r"\\?\GLOBALROOT\Device\Harddisk0"), None);

        let long = format!(r"\\?\C:\{}", "a".repeat(260));
        assert_eq!(strip_verbatim_str(&long), None);
    }
}
