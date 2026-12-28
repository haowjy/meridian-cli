//! What differs between the systems. Each side offers `launch`, `cleanup`, `wait_for_exit`,
//! `is_child_of` and `Process`; nothing outside this module asks which system it is on.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

use crate::mount_points::Held;
use crate::record::{AttemptFile, AttemptRecord, PublishResult, publish_once};
use crate::{AttemptSpec, EngineError};
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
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

fn at(step: &'static str) -> impl FnOnce(io::Error) -> EngineError {
    move |source| EngineError::Start { step, source }
}

/// Record a process that exists but is held before the CLI's own code. The caller lets it go only
/// if this succeeds, and the process ends without running anything if the caller dies first.
/// Stand-ins are laid only after the record is published, so a kill before this never leaves any
/// unrecorded on disk.
fn publish(
    spec: &AttemptSpec,
    pid: u32,
    birth: String,
) -> Result<(AttemptRecord, Held), EngineError> {
    wait_while_paused("MERIDIAN_ENGINE_PAUSE_BEFORE_PUBLISH", pid)?;
    let record = AttemptRecord {
        attempt_id: spec.attempt_id.clone(),
        mode: spec.mode,
        pid,
        birth,
        mount_points: spec.mount_points.clone(),
    };
    let published = publish_once(&spec.record_path, &AttemptFile::Started(record.clone()))
        .map_err(at("publish the CLI's record"))?;
    if let PublishResult::Lost(_) = published {
        return Err(EngineError::AttemptClaimed);
    }
    let held = Held::lay(&spec.mount_points).map_err(at("hold the place of a protected path"))?;
    wait_while_paused("MERIDIAN_ENGINE_PAUSE_AFTER_PUBLISH", pid)?;
    Ok((record, held))
}

/// Where the gate holds a launch still: while the file this variable names exists. Debug builds only.
fn wait_while_paused(variable: &str, pid: u32) -> io::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    let Some(file) = std::env::var_os(variable).map(PathBuf::from) else {
        return Ok(());
    };
    let mut reached = file.clone().into_os_string();
    reached.push(".reached");
    writeln!(File::create(reached)?, "{pid}")?;
    while file.exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
