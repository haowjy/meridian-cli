//! What is said between the daemon, its workers and its clients, one JSON line each.
//!
//! The worker's part is frozen from the first release: a worker keeps its build while the daemon is
//! replaced, so either may be the older one. Add a name, never change what one means.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const BUILD: &str = env!("CARGO_PKG_VERSION");

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// A worker's whole stdin. It holds secrets and is never written to disk.
#[derive(Debug, Serialize, Deserialize)]
pub struct WorkerLaunch {
    pub attempt_id: String,
    pub thread_handle: String,
    pub proc_num: u32,
    pub record_path: PathBuf,
    pub log_path: PathBuf,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// The CLI's environment.
    pub env: Vec<(String, String)>,
    /// Proves to any daemon of this home which attempt the worker runs. The CLI never sees it.
    pub worker_key: String,
    pub home: PathBuf,
    /// What to start when no daemon answers: the installed program, not the worker's own older one.
    pub daemon_image: PathBuf,
}

/// The first line of every connection to the daemon.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opening {
    Worker(WorkerHello),
    Client(ClientRequest),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkerHello {
    pub thread_handle: String,
    pub proc_num: u32,
    pub worker_key: String,
    pub build: String,
    /// The commands it understands. It is never sent another.
    pub commands: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonHello {
    pub build: String,
    /// The log events it understands.
    pub events: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkerCommand {
    pub id: String,
    /// Its place in the attempt's one order. A gap is a command that a cancel made pointless.
    pub seq: u64,
    pub kind: CommandKind,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CommandKind {
    Start,
    Message {
        text: String,
        /// Whether a turn that is already running may take it.
        may_join: bool,
    },
    Answer {
        request_id: String,
        decision: Value,
    },
    Stop {
        /// Absent for a turn the CLI started by itself.
        target_message_id: Option<String>,
    },
    Close,
}

/// All a worker ever tells the daemon on the connection: read my log.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "notify", rename = "log")]
pub struct LogNotice {}

/// One line of `procs/<n>.log`, numbered from 1.
#[derive(Debug, Serialize, Deserialize)]
pub struct LogLine {
    pub line: u64,
    pub ts_ms: u64,
    /// A reader that doesn't know the event must stop here instead of skipping it.
    pub required: bool,
    pub event: LogEvent,
}

/// The names in [`LogEvent`], for the daemon's greeting.
pub const EVENTS: [&str; 9] = [
    "worker.started",
    "command.taken",
    "native.bound",
    "turn.started",
    "stream",
    "turn.completed",
    "turn.cancelled",
    "turn.error",
    "harness.exited",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum LogEvent {
    #[serde(rename = "worker.started")]
    WorkerStarted {
        build: String,
        pid: u32,
        birth: String,
    },
    /// Written before the command is acted on.
    #[serde(rename = "command.taken")]
    CommandTaken { id: String, seq: u64 },
    #[serde(rename = "native.bound")]
    NativeBound { native_id: String },
    /// Without messages when the CLI started the turn by itself.
    #[serde(rename = "turn.started")]
    TurnStarted { message_ids: Vec<String> },
    #[serde(rename = "stream")]
    Stream { text: String },
    #[serde(rename = "turn.completed")]
    TurnCompleted { text: String },
    #[serde(rename = "turn.cancelled")]
    TurnCancelled,
    /// Also how a CLI that couldn't be started is reported.
    #[serde(rename = "turn.error")]
    TurnError { reason: String },
    #[serde(rename = "harness.exited")]
    HarnessExited {
        code: Option<i32>,
        signal: Option<i32>,
        killed: usize,
    },
    /// A name from a newer build. Only ever read.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    Ping,
    Spawn(SpawnRequest),
    SpawnShow {
        handle: String,
        /// Answer once its prompt has an outcome.
        wait: bool,
    },
    DaemonStop,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub prompt: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientResponse {
    Pong { build: String, pid: u32 },
    Spawned { handle: String },
    Thread(ThreadState),
    Stopping,
    Error { message: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ThreadState {
    pub handle: String,
    pub status: Status,
    /// Its worker and CLI are gone and cleaned up after.
    pub ended: bool,
    pub proc_num: u32,
    pub native_id: Option<String>,
    /// The last turn's text, so far if it still runs.
    pub last_text: String,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

/// How its prompt stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Starting,
    Running,
    Ok,
    Failed,
    Cancelled,
    /// Its log has something that matters and that only a newer Meridian can read.
    NeedsUpgrade,
}
