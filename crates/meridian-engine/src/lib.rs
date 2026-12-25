//! Starts one coding CLI, records it, contains it, and after a crash proves the old one is gone
//! before the same conversation opens again. Depends on nothing else of Meridian's.
//!
//! Two promises: no CLI runs without a record of it, and no conversation is opened while an old CLI
//! may still write to it.

mod platform;
mod record;
mod resolve;

pub use record::{
    AttemptFile, AttemptRecord, ClaimRecord, PublishResult, publish_once, read as read_attempt,
};
pub use resolve::{ResolvedCommand, resolve_executable};

use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// In the environment of every CLI and so of its tools: which attempt they belong to.
pub const ATTEMPT_VARIABLE: &str = "MERIDIAN_ATTEMPT_ID";

/// How long a CLI gets to end by itself once its stdin closes.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMode {
    /// Run by a program, which ends it.
    Contained,
    /// Run by a person in their terminal. It outlives the program that started it.
    Primary,
}

#[derive(Debug, Clone)]
pub struct AttemptSpec {
    /// Never used before, and never again.
    pub attempt_id: String,
    pub record_path: PathBuf,
    /// Resolved as [`resolve_executable`] does, a bare name on `env`'s `PATH`.
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    /// The CLI's whole environment, to which only [`ATTEMPT_VARIABLE`] is added.
    pub env: Vec<(OsString, OsString)>,
    pub mode: LaunchMode,
    /// A stream that isn't piped is the terminal's for a primary, and empty for a contained CLI.
    pub stdin_piped: bool,
    pub stdout_piped: bool,
    pub stderr_piped: bool,
}

#[derive(Debug)]
pub enum EngineError {
    /// The attempt's one record was there already, so no CLI ran and none will.
    AttemptClaimed,
    /// The program behind a launcher couldn't be found, so nothing was started.
    UnresolvableLauncher {
        program: PathBuf,
        reason: String,
    },
    Start {
        step: &'static str,
        source: io::Error,
    },
    /// The CLI hasn't exited: a primary, which is never made to, or one that survived being killed.
    StillRunning {
        pid: u32,
    },
    /// The file at the record's path belongs to another attempt.
    WrongAttempt {
        found: String,
    },
    Io(io::Error),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AttemptClaimed => write!(f, "this attempt was already claimed or started"),
            Self::UnresolvableLauncher { program, reason } => {
                write!(
                    f,
                    "can't find the program behind {}: {reason}",
                    program.display()
                )
            }
            Self::Start { step, source } => write!(f, "couldn't {step}: {source}"),
            Self::StillRunning { pid } => write!(f, "process {pid} is still running"),
            Self::WrongAttempt { found } => write!(f, "the record is attempt {found}'s"),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<io::Error> for EngineError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitOutcome {
    /// Absent when a signal ended the CLI.
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// Processes that had to be killed: tools it left, and the CLI itself if it outlasted its grace.
    pub killed: usize,
}

/// A CLI this program started. Dropping a contained one ends it at once; a primary runs on.
#[derive(Debug)]
pub struct RunningCli {
    record: AttemptRecord,
    process: platform::Process,
    stdio: [Option<File>; 3],
    ended: Option<ExitOutcome>,
}

/// Start the CLI. When this returns, its record is published and its own code runs.
pub fn start_cli(mut spec: AttemptSpec) -> Result<RunningCli, EngineError> {
    let path = env_value(&spec.env, "PATH");
    let command = resolve::resolve(&spec.program, path.as_deref())?;
    spec.program = command.program;
    spec.args.splice(0..0, command.args);
    // A CLI started from inside another attempt would otherwise carry both markers.
    spec.env
        .retain(|(name, _)| !same_variable(name, ATTEMPT_VARIABLE));
    spec.env
        .push((ATTEMPT_VARIABLE.into(), spec.attempt_id.clone().into()));
    let (record, process, stdio) = platform::launch(&spec)?;
    Ok(RunningCli {
        record,
        process,
        stdio,
        ended: None,
    })
}

impl RunningCli {
    pub fn record(&self) -> &AttemptRecord {
        &self.record
    }

    /// The CLI sees its stdin close when this is dropped, so [`end`](Self::end) can't close it.
    pub fn take_stdin(&mut self) -> Option<File> {
        self.stdio[0].take()
    }

    pub fn take_stdout(&mut self) -> Option<File> {
        self.stdio[1].take()
    }

    pub fn take_stderr(&mut self) -> Option<File> {
        self.stdio[2].take()
    }

    /// Stop the turn of a CLI that has no message for it: an interrupt on Unix, which it may
    /// survive, and its end on Windows.
    pub fn stop(&self) -> Result<(), EngineError> {
        if self.ended.is_some() {
            return Ok(());
        }
        Ok(self.process.stop()?)
    }

    /// Close stdin, give the CLI `grace` to exit, then kill it and the tools it left. Something must
    /// keep reading its output meanwhile, or it may block on that. A primary is only waited for.
    pub fn end(&mut self, grace: Duration) -> Result<ExitOutcome, EngineError> {
        if let Some(outcome) = &self.ended {
            return Ok(outcome.clone());
        }
        let stdin = self.stdio[0].take();
        let outcome = self.process.end(stdin, grace)?;
        let outcome = outcome.ok_or(EngineError::StillRunning {
            pid: self.record.pid,
        })?;
        self.ended = Some(outcome.clone());
        Ok(outcome)
    }

    /// How the CLI exited, if it has. Its tools may still run until [`end`](Self::end).
    pub fn try_wait(&mut self) -> Result<Option<ExitOutcome>, EngineError> {
        match &self.ended {
            Some(outcome) => Ok(Some(outcome.clone())),
            None => Ok(self.process.exited()?),
        }
    }
}

impl Drop for RunningCli {
    fn drop(&mut self) {
        if self.record.mode == LaunchMode::Contained {
            let _ = self.end(Duration::ZERO);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupOutcome {
    /// The attempt is claimed: no CLI ran, and none can.
    ClaimedNeverRan,
    /// The recorded CLI is gone, so its conversation is free.
    Clean {
        cli_was_alive: bool,
        /// Processes killed: the CLI, and the tools it still had as descendants.
        killed: usize,
        /// Tools of the attempt that still run, for the owner to see. They are never killed: one may
        /// be something the agent meant to leave.
        leftovers: Vec<Leftover>,
        /// Some process's environment couldn't be read, so `leftovers` may miss one.
        leftovers_may_be_incomplete: bool,
    },
    /// The recorded CLI still runs, so its conversation stays closed. The same cleanup can be retried.
    Blocked(BlockedProcess),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub pid: u32,
    pub birth: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedProcess {
    pub pid: u32,
    pub attempt_id: String,
    pub reason: BlockReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockReason {
    /// It was killed and hasn't exited.
    CliWontExit,
    /// It is a person's session, which only they end.
    PrimaryStillRunning,
}

/// Make sure the attempt's CLI is gone and can never run. Only for an attempt whose program is dead.
/// It can be killed and run again at any point.
pub fn cleanup_attempt(
    attempt_id: &str,
    record_path: &Path,
    wait_timeout: Duration,
) -> Result<CleanupOutcome, EngineError> {
    let claim = AttemptFile::Claimed(ClaimRecord {
        attempt_id: attempt_id.to_owned(),
        reason: "cleanup found no record of a CLI".to_owned(),
    });
    let winner = match publish_once(record_path, &claim)? {
        PublishResult::Published => claim,
        PublishResult::Lost(winner) => winner,
    };
    let (AttemptFile::Started(AttemptRecord {
        attempt_id: found, ..
    })
    | AttemptFile::Claimed(ClaimRecord {
        attempt_id: found, ..
    })) = &winner;
    if found != attempt_id {
        return Err(EngineError::WrongAttempt {
            found: found.clone(),
        });
    }
    match winner {
        AttemptFile::Claimed(_) => Ok(CleanupOutcome::ClaimedNeverRan),
        AttemptFile::Started(record) => Ok(platform::cleanup(&record, wait_timeout)?),
    }
}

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
) -> Result<(), EngineError> {
    let image = std::path::absolute(image)?;
    let log = stderr_log.map(std::path::absolute).transpose()?;
    platform::detach(&image, args, env, log.as_deref()).map_err(|source| EngineError::Start {
        step: "start the daemon",
        source,
    })
}

fn same_variable(name: &OsStr, wanted: &str) -> bool {
    if cfg!(windows) {
        name.eq_ignore_ascii_case(wanted)
    } else {
        name == wanted
    }
}

fn env_value(env: &[(OsString, OsString)], wanted: &str) -> Option<OsString> {
    env.iter()
        .find(|(name, _)| same_variable(name, wanted))
        .map(|(_, value)| value.clone())
}
