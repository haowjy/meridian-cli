//! What differs between the systems. Each side offers `launch`, `cleanup`, `wait_for_exit`,
//! `lineage`, `is_recorded`, `seat` and `Process`; nothing outside this module asks which system it is on.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

/// Only Linux needs any.
#[cfg(not(target_os = "linux"))]
mod mount_points {
    use crate::record::AttemptRecord;
    use crate::sandbox::MountPoints;

    pub fn lay(_: &MountPoints, _: &AttemptRecord) -> std::io::Result<Vec<String>> {
        Ok(Vec::new())
    }

    pub fn sweep(_: &AttemptRecord) {}
}
#[cfg(target_os = "linux")]
mod mount_points;
pub(crate) use mount_points::sweep;

use crate::record::{AttemptFile, AttemptRecord, PublishResult, publish_once};
use crate::{AttemptSpec, EngineError, LaunchMode};
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A CLI that runs.
pub(crate) struct Launched {
    pub record: AttemptRecord,
    pub process: Process,
    /// This program's ends.
    pub streams: [Option<File>; 3],
    /// For the user.
    pub warning: Option<String>,
}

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

pub fn is_child_of(pid: u32, record: &AttemptRecord) -> io::Result<bool> {
    match lineage(pid)?.get(1) {
        Some(parent) => is_recorded(parent, record),
        None => Ok(false),
    }
}

pub fn agent_behind(pid: u32, clis: &[AttemptRecord]) -> io::Result<Option<usize>> {
    let lineage = lineage(pid)?;
    for (above, process) in lineage.iter().enumerate() {
        for (place, record) in clis.iter().enumerate() {
            if is_recorded(process, record)? {
                let seat = seat(&lineage[..=above])?;
                return Ok((!is_persons(seat, record.mode)).then_some(place));
            }
        }
    }
    Ok(None)
}

/// Where a process below a CLI has its terminal, or its console on Windows.
pub(crate) enum Seat {
    /// It has none that anybody could sit at.
    Nowhere,
    /// The CLI's own.
    AtTheCli,
    /// Another one.
    Own { opened_by_cli: bool },
}

/// Whether it is a person who works there. An agent's tools get no terminal, or one that the CLI itself
/// opened. A person has the terminal of a TUI, as in an editor that the TUI started, or one that some
/// terminal program opened, such as tmux.
fn is_persons(seat: Seat, mode: LaunchMode) -> bool {
    match seat {
        Seat::Nowhere => false,
        Seat::AtTheCli => mode == LaunchMode::NativeTui,
        Seat::Own { opened_by_cli } => !opened_by_cli,
    }
}

fn at(step: &'static str) -> impl FnOnce(io::Error) -> EngineError {
    move |source| EngineError::Start { step, source }
}

/// Record a process that exists but is held before the CLI's own code. The caller lets it go only
/// if this succeeds, and the process ends without running anything if the caller dies first.
/// Stand-ins are laid only after that, so that a kill leaves none which no record names.
fn publish(
    spec: &AttemptSpec,
    pid: u32,
    birth: String,
) -> Result<(AttemptRecord, Option<String>), EngineError> {
    wait_while_paused("MERIDIAN_ENGINE_PAUSE_BEFORE_PUBLISH", pid)?;
    let record = AttemptRecord {
        attempt_id: spec.attempt_id.clone(),
        mode: spec.mode,
        pid,
        birth,
        ledger: spec.mount_points.as_ref().map(|it| it.ledger.clone()),
    };
    let published = publish_once(&spec.record_path, &AttemptFile::Started(record.clone()))
        .map_err(at("publish the CLI's record"))?;
    if let PublishResult::Lost(_) = published {
        return Err(EngineError::AttemptClaimed);
    }
    let laid = spec.mount_points.as_ref();
    let laid = laid.map_or(Ok(Vec::new()), |it| mount_points::lay(it, &record));
    let problems = laid.map_err(at("write down what holds the place of protected files"))?;
    wait_while_paused("MERIDIAN_ENGINE_PAUSE_AFTER_PUBLISH", pid)?;
    let warning = (!problems.is_empty()).then(|| {
        format!(
            "Meridian can't hold the place of some missing protected files, so only the CLI does. Once another vendor's CLI \
             ends a command in the same directory they may be open, and git may show empty files. {}",
            problems.join("; ")
        )
    });
    Ok((record, warning))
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
