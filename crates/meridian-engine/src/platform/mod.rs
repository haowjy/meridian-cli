//! What differs between the systems. Each side offers `launch`, `cleanup`, `Process`,
//! `open_shared`, `try_lock` and `detach`; nothing outside this module asks which system it is on.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

use std::ffi::OsString;
use std::io;
use std::time::{Duration, Instant};

/// How long something killed gets to disappear.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// Ask until there is an answer or `limit` has passed. It asks at least once.
fn poll<T>(
    limit: Duration,
    mut check: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let start = Instant::now();
    loop {
        let answer = check()?;
        if answer.is_some() || start.elapsed() >= limit {
            return Ok(answer);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Where the gate holds a launch still: while the file this variable names exists. Debug builds only.
fn pause_file(variable: &str) -> Option<OsString> {
    if cfg!(debug_assertions) {
        std::env::var_os(variable)
    } else {
        None
    }
}

const PAUSE_BEFORE_PUBLISH: &str = "MERIDIAN_ENGINE_PAUSE_BEFORE_PUBLISH";
const PAUSE_AFTER_PUBLISH: &str = "MERIDIAN_ENGINE_PAUSE_AFTER_PUBLISH";
