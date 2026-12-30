//! Starts one coding CLI, records it, contains it, and after a crash proves the old one is gone
//! before the same conversation opens again. Depends on nothing else of Meridian's.
//!
//! [`core`] and the adapters drive a CLI that runs, and do no I/O.
//!
//! Two promises: no CLI runs without a record of it, and no conversation is opened while an old CLI
//! may still write to it.

mod acp;
pub mod adapter;
mod agy;
mod checkouts;
mod claude;
mod codex;
mod connection;
mod contract;
pub mod core;
pub mod events;
mod fake;
pub mod http;
mod opencode;
mod own_files;
mod pi;
mod platform;
mod record;
mod resolve;
mod sandbox;
pub mod setup;
mod tui;
#[cfg(windows)]
pub mod windows_process;

pub use record::{AttemptFile, AttemptRecord, read as read_attempt};
pub use resolve::{ResolvedCommand, plain_path, resolve_executable};

use own_files::OwnFiles;
use record::{ClaimRecord, PublishResult, publish_once};
use sandbox::MountPoints;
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMode {
    /// Run by a program, which ends it.
    #[default]
    Contained,
    /// Run by a person in their terminal. It outlives the program that started it.
    NativeTui,
}

#[derive(Clone)]
pub struct AttemptSpec {
    /// Never used before, and never again.
    pub attempt_id: String,
    pub record_path: PathBuf,
    /// Resolved as [`resolve_executable`] does, on `env`'s `PATH` if it has one.
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// By its canonical path, which the host has checked. On Unix the CLI isn't started if a link is in it by then.
    pub cwd: Option<PathBuf>,
    /// The CLI's whole environment, to which only [`ATTEMPT_VARIABLE`] is added.
    pub env: Vec<(OsString, OsString)>,
    pub mode: LaunchMode,
    /// Of [`adapter::LaunchPlan`]. Only for a contained CLI: they last until it ends.
    pub mount_points: Option<MountPoints>,
    /// Of [`adapter::LaunchPlan`]. They stay when the CLI ends.
    pub own_files: Option<OwnFiles>,
    /// A stream that isn't piped is the terminal's for a native TUI, and empty for a contained CLI.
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
    /// The CLI hasn't exited: a native TUI, which is never made to, or one that survived being killed.
    StillRunning {
        pid: u32,
    },
    /// Windows can only end a CLI, never interrupt it, and a native TUI is its person's to end.
    NativeTuiNotInterruptible,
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
            Self::NativeTuiNotInterruptible => {
                write!(f, "a person's session can't be interrupted on Windows")
            }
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

/// A CLI this program started. Dropping a contained one ends it at once; a native TUI runs on.
#[derive(Debug)]
pub struct RunningCli {
    record: AttemptRecord,
    process: platform::Process,
    ended: Option<ExitOutcome>,
    warning: Option<Box<str>>,
}

/// This program's ends of the streams that are piped.
#[derive(Debug)]
pub struct CliStdio {
    /// The CLI sees its stdin close when this is dropped. Hand it to [`RunningCli::end`].
    pub stdin: Option<File>,
    pub stdout: Option<File>,
    pub stderr: Option<File>,
}

/// Start the CLI. When this returns, its record is published and its own code runs.
pub fn start_cli(mut spec: AttemptSpec) -> Result<(RunningCli, CliStdio), EngineError> {
    let path = env_value(&spec.env, "PATH");
    let command = resolve_executable(&spec.program, path.as_deref())?;
    spec.program = command.program;
    spec.args.splice(0..0, command.args);
    spec.env.extend(command.env);
    spec.cwd = spec.cwd.as_deref().map(resolve::plain_path);
    // A CLI started from inside another attempt would otherwise carry both markers.
    spec.env
        .retain(|(name, _)| !same_variable(name, ATTEMPT_VARIABLE));
    spec.env
        .push((ATTEMPT_VARIABLE.into(), spec.attempt_id.clone().into()));
    if let Some(own) = &spec.own_files {
        let step = "write what the CLI reads from its own directory";
        own.lay()
            .map_err(|source| EngineError::Start { step, source })?;
    }
    let launched = platform::launch(&spec)?;
    let cli = RunningCli {
        record: launched.record,
        process: launched.process,
        ended: None,
        warning: launched.warning.map(String::into_boxed_str),
    };
    let [stdin, stdout, stderr] = launched.streams;
    let stdio = CliStdio {
        stdin,
        stdout,
        stderr,
    };
    Ok((cli, stdio))
}

impl RunningCli {
    pub fn record(&self) -> &AttemptRecord {
        &self.record
    }

    /// For the user: how the protection is weaker than the launch's report says.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// Interrupt the execution of a CLI that has no message for it: a signal on Unix, which it may
    /// survive, and its end on Windows. On Windows a native TUI is left alone instead, and this is
    /// [`EngineError::NativeTuiNotInterruptible`].
    pub fn interrupt(&self) -> Result<(), EngineError> {
        if self.ended.is_some() {
            return Ok(());
        }
        self.process.interrupt()
    }

    /// Close `stdin`, give the CLI `grace` to exit, then kill it and the tools it left. Something must
    /// keep reading its output meanwhile, or it may block on that. A native TUI is only waited for.
    pub fn end(
        &mut self,
        stdin: Option<File>,
        grace: Duration,
    ) -> Result<ExitOutcome, EngineError> {
        if let Some(outcome) = &self.ended {
            return Ok(outcome.clone());
        }
        let outcome = self.process.end(stdin, grace)?;
        let outcome = outcome.ok_or(EngineError::StillRunning {
            pid: self.record.pid,
        })?;
        platform::sweep(&self.record);
        self.ended = Some(outcome.clone());
        Ok(outcome)
    }

    /// Block until the CLI exits by itself. For a native TUI: a contained one's tools would be left.
    pub fn wait(&mut self) -> Result<ExitOutcome, EngineError> {
        if let Some(outcome) = &self.ended {
            return Ok(outcome.clone());
        }
        let outcome = self.process.wait()?;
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
            let _ = self.end(None, Duration::ZERO);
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
    NativeTuiStillRunning,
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
        AttemptFile::Started(record) => cleanup_record(&record, wait_timeout),
    }
}

/// The same for a process whose record the caller has: it is ended only while it is still the one
/// recorded.
pub fn cleanup_record(
    record: &AttemptRecord,
    wait_timeout: Duration,
) -> Result<CleanupOutcome, EngineError> {
    let outcome = platform::cleanup(record, wait_timeout)?;
    if matches!(outcome, CleanupOutcome::Clean { .. }) {
        platform::sweep(record);
    }
    Ok(outcome)
}

/// Block, without polling, until the recorded process has exited: at once if it is gone already. It
/// needn't be this program's child.
pub fn wait_for_exit(record: &AttemptRecord) -> io::Result<()> {
    platform::wait_for_exit(record)
}

/// Whether the recorded process still runs and is the parent of the process with this PID, which must be
/// held from exiting meanwhile.
pub fn is_child_of(pid: u32, record: &AttemptRecord) -> io::Result<bool> {
    platform::is_child_of(pid, record)
}

/// Which of these CLIs the process with this PID works for as a tool of its agent, by its place in `clis`. That
/// is the nearest one that it runs below, unless a person works there at a terminal: see
/// `platform::is_persons`. `None` for a process that has detached itself, since the system no longer shows
/// where it came from. An error of the kind `NotFound` when it has ended. It costs a few system calls for each
/// process above this one, however many others run.
pub fn agent_behind(pid: u32, clis: &[AttemptRecord]) -> io::Result<Option<usize>> {
    platform::agent_behind(pid, clis)
}

/// This process's own birth, in the terms of [`AttemptRecord::birth`].
pub fn own_birth() -> io::Result<String> {
    platform::own_birth()
}

/// Where a CLI finds its user's home.
const HOME_VARIABLE: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// Windows has `Path` and finds it as `PATH`.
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
