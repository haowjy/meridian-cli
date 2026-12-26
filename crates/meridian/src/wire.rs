//! What is said between the daemon, its workers and its clients, one JSON line each.
//!
//! The worker's part is frozen from the first release: a worker keeps its build while the daemon is
//! replaced, so either may be the older one. Add a name, never change what one means.

use crate::limits::Claim;
use meridian_engine::adapter::HarnessKind;
use meridian_engine::events::HarnessEvent;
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
    pub harness: HarnessKind,
    /// Absent for the harness's own program, looked up on `PATH`.
    pub program: Option<PathBuf>,
    /// Added to the harness's own.
    pub args: Vec<String>,
    pub model: Option<String>,
    pub cwd: PathBuf,
    /// The native session to continue. One that can't be is an error, never a fresh start.
    pub resume: Option<String>,
    pub system_prompt_file: Option<PathBuf>,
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
    Client(Box<ClientHello>),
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

/// The names in [`CommandKind`], for a worker's greeting.
pub const COMMANDS: [&str; 5] = ["start", "message", "answer", "stop", "close"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CommandKind {
    Start,
    Message {
        text: String,
        /// Whether a turn that is already running may take it.
        may_join: bool,
    },
    /// Of a permission request.
    Answer {
        request_id: String,
        allow: bool,
        message: Option<String>,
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

/// What happened: the engine's events, and what only a worker can say.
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
    #[serde(untagged)]
    Harness(HarnessEvent),
    /// From a newer build, or not as this one knows it. Only ever read.
    #[serde(untagged)]
    Unknown(Value),
}

impl LogEvent {
    /// The names of all of them, for the daemon's greeting.
    pub fn names() -> Vec<String> {
        let own = ["worker.started", "command.taken"];
        let names = own.iter().chain(&HarnessEvent::NAMES);
        names.map(|name| (*name).to_owned()).collect()
    }

    /// Whether a reader that doesn't know it would get an outcome wrong by skipping it.
    pub fn is_required(&self) -> bool {
        !matches!(
            self,
            Self::Harness(
                HarnessEvent::Phase { .. }
                    | HarnessEvent::Stream { .. }
                    | HarnessEvent::ToolStart { .. }
                    | HarnessEvent::ToolEnd { .. }
                    | HarnessEvent::ResponseCompleted { .. }
                    | HarnessEvent::UnknownMessage { .. }
            )
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClientHello {
    pub build: String,
    pub claim: Claim,
    /// Repeating a request with its key gives the first attempt's answer and does nothing more.
    pub key: Option<String>,
    pub request: ClientRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    Ping,
    Spawn(SpawnRequest),
    Show {
        handle: String,
        /// Absent for the latest.
        prompt: Option<String>,
    },
    /// Answered once this prompt has its report, or a permission request is open. It takes nothing.
    Wait {
        handle: String,
        prompt: String,
        timeout_ms: Option<u64>,
        /// Go on waiting while permission requests are open.
        #[serde(default)]
        through_permissions: bool,
    },
    /// The thread as it stands, then every log line after that.
    Attach {
        handle: String,
        /// The last line the caller has: the lines after it follow instead.
        after: Option<Cursor>,
    },
    Message {
        handle: String,
        text: String,
        may_join: bool,
        /// In case it starts the CLI.
        env: Vec<(String, String)>,
    },
    Answer {
        handle: String,
        request_id: String,
        allow: bool,
        message: Option<String>,
    },
    /// End the running reply, and leave the conversation open.
    Stop {
        handle: String,
    },
    Cancel {
        handle: String,
    },
    Done {
        handle: String,
    },
    DaemonStop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub prompt: String,
    /// Continue this thread, which then becomes the caller's. What else is absent stays as it was.
    pub resume: Option<String>,
    pub harness: Option<HarnessKind>,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// A line of one process's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub proc_num: u32,
    pub line: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientResponse {
    Pong {
        build: String,
        pid: u32,
    },
    Accepted(Accepted),
    /// An answer, a Stop, a cancel or `spawn done` is on disk.
    Done,
    Thread(Box<ThreadState>),
    Waited {
        reason: WaitEnd,
        thread: Box<ThreadState>,
    },
    /// While attached. `line` is a [`LogLine`], perhaps from a newer worker than the daemon.
    Line {
        proc_num: u32,
        line: Value,
    },
    Stopping,
    Error {
        message: String,
    },
}

/// A message is on disk and will be given to the CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    pub handle: String,
    pub message: String,
    pub prompt: String,
    /// The prompt was open already, and its one report covers this message too.
    pub joined: bool,
    /// The sender is owed no report.
    pub note: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitEnd {
    Finished,
    Permission,
    Timeout,
    NeedsUpgrade,
}

/// How a thread and one of its prompts stand.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadState {
    pub handle: String,
    pub parent: Option<String>,
    pub harness: HarnessKind,
    pub model: Option<String>,
    pub native_id: Option<String>,
    pub prompt: String,
    pub status: Status,
    /// Why it failed, was cancelled or was stopped.
    pub reason: Option<String>,
    /// Put together from the turns that finished. Empty until the prompt has ended.
    pub report: String,
    /// Text of a turn that hasn't finished, or never did. Never the answer.
    pub unfinished_text: String,
    /// Its worker and CLI are gone and cleaned up after.
    pub ended: bool,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub permissions: Vec<Permission>,
    /// Spawns whose reports the prompt waits for.
    pub waiting_for: Vec<String>,
    /// Messages the CLI never got, or may not have.
    pub undelivered: Vec<Undelivered>,
    /// Commands that outlived the CLI and may still change files.
    pub leftovers: Vec<LeftoverProcess>,
    pub leftovers_may_be_incomplete: bool,
    /// The last log line this takes in.
    pub cursor: Cursor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Permission {
    pub id: String,
    pub tool: String,
    pub detail: Value,
    pub opened_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Undelivered {
    pub message: String,
    pub text: String,
    /// It may have been read. When false it certainly wasn't, and can be sent again.
    pub unknown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftoverProcess {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Starting,
    Running,
    /// Its turn is over; spawns or background commands of its own still run.
    Waiting,
    /// Asked to end; some CLI may still run.
    Cancelling,
    Ok,
    Failed,
    Cancelled,
    /// Its log has something that matters and that only a newer Meridian can read.
    NeedsUpgrade,
}
