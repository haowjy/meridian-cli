//! What is said between the daemon, its shims and its clients, one JSON line each.
//!
//! The shim's part is frozen from the first release: a shim keeps its build while the daemon is
//! replaced, so either may be the older one. Add a name, never change what one means.

mod hub;

pub use hub::*;

use crate::limits::Origin;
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

/// Seconds since 1970.
pub fn unix() -> u64 {
    now_ms() / 1000
}

/// A shim's whole stdin. It holds secrets and is never written to disk.
#[derive(Debug, Serialize, Deserialize)]
pub struct ShimLaunch {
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
    /// Proves to any daemon of this home which attempt the shim runs. The CLI never sees it.
    pub shim_key: String,
    pub home: PathBuf,
    /// What to start when no daemon answers: the installed program, not the shim's own older one.
    pub daemon_image: PathBuf,
    /// It is the server behind a person's TUI, and not a CLI that the daemon gives messages.
    #[serde(default)]
    pub tui_server: bool,
    /// Of such a server: what lets a TUI in. Never in `env`, which everything the agent runs gets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_secret: Option<String>,
}

/// The first line of every connection to the daemon.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opening {
    Shim(ShimHello),
    Client(Box<ClientHello>),
}

impl Opening {
    pub fn client(origin: Origin, key: Option<String>, request: ClientRequest) -> Self {
        let build = BUILD.to_owned();
        Self::Client(Box::new(ClientHello {
            build,
            origin,
            key,
            request,
        }))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ShimHello {
    pub thread_handle: String,
    pub proc_num: u32,
    pub shim_key: String,
    pub build: String,
    /// The commands it acts on. A CLI's shim knows [`COMMANDS`], and the shim of a TUI's server
    /// [`SERVER_COMMANDS`]; one added later is sent only to a shim that names it.
    pub commands: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonHello {
    pub build: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ShimCommand {
    pub id: String,
    /// Its place in the attempt's one order. A gap is a command that a cancel made pointless.
    pub seq: u64,
    pub kind: CommandKind,
}

/// The names in [`CommandKind`], for a shim's greeting.
pub const COMMANDS: &[&str] = &["start", "message", "answer", "interrupt", "close"];
pub const SERVER_COMMANDS: &[&str] = &["start", "close"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CommandKind {
    Start,
    Message {
        text: String,
        /// Whether an execution that is already running may take it.
        may_join: bool,
    },
    /// Of a permission request.
    Answer {
        request_id: String,
        allow: bool,
        message: Option<String>,
    },
    Interrupt {
        /// Absent for an execution the CLI started by itself.
        target_message_id: Option<String>,
    },
    Close,
}

/// All a shim ever tells the daemon on the connection: read my log.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "notify", rename = "log")]
pub struct LogNotice {}

/// One line of `procs/<n>.log`, numbered from 1.
#[derive(Debug, Serialize, Deserialize)]
pub struct LogLine {
    pub line: u64,
    pub ts_ms: u64,
    pub event: LogEvent,
}

/// What happened: the engine's events, and what only a shim can say. These alone decide every
/// outcome, so a reader skips any other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum LogEvent {
    #[serde(rename = "shim.started")]
    ShimStarted {
        build: String,
        pid: u32,
        birth: String,
    },
    /// Written before the command is acted on.
    #[serde(rename = "command.taken")]
    CommandTaken { id: String, seq: u64 },
    /// Of a TUI's server: the TUI can connect here.
    #[serde(rename = "proxy.ready")]
    ProxyReady { url: String },
    /// Its last event. The TUI may still run, and has an end of its own.
    #[serde(rename = "server.exited")]
    ServerExited {
        /// Absent when it ended because it was told to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    #[serde(untagged)]
    Harness(HarnessEvent),
    /// From a newer build, or not as this one knows it. Only ever read.
    #[serde(untagged)]
    Unknown(Value),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClientHello {
    pub build: String,
    #[serde(flatten)]
    pub origin: Origin,
    /// Repeating a request with its key gives the first attempt's answer and does nothing more.
    pub key: Option<String>,
    pub request: ClientRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    Ping,
    Spawn(SpawnRequest),
    /// Allow this client to start a chat's CLI in its own terminal. Then it tells how that went.
    ChatStart(ChatStartRequest),
    /// The attempt's record is there.
    ChatStarted {
        handle: String,
        proc_num: u32,
    },
    /// Answered with [`ClientResponse::ChatExited`] once the process counts as ended. Without a code or a
    /// signal, its CLI never ran.
    ChatExited {
        handle: String,
        proc_num: u32,
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// A TUI's own hook says that the TUI is in this conversation, and with `shown` that it is on the
    /// screen. Answered once that is on disk.
    ReportConversation {
        native_id: String,
        shown: bool,
        /// The call of the `meridian` tool that it is about to make, which then needs no other name.
        #[serde(default)]
        tool_use_id: Option<String>,
    },
    Show {
        handle: String,
        /// Absent for the latest.
        assignment: Option<String>,
    },
    /// Answered once this assignment has its report, or a permission request is open. It takes nothing.
    Wait {
        handle: String,
        assignment: String,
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
    Interrupt {
        handle: String,
    },
    Cancel {
        handle: String,
    },
    Done {
        handle: String,
    },
    DaemonStop,
    Hub(HubRequest),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatStartRequest {
    /// Continue this chat. What else is absent stays as it was, and so does its directory.
    pub resume: Option<String>,
    pub harness: Option<HarnessKind>,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub model: Option<String>,
    pub cwd: PathBuf,
    pub terminal: TerminalInfo,
    /// The harness never saved the continued chat's session, so it is begun under the same ID. Only the
    /// client can tell: where the harness keeps sessions follows from its environment.
    #[serde(default)]
    pub begin_again: bool,
    /// For the server behind the TUI, and empty for a harness whose TUI has none.
    #[serde(default)]
    pub env: Vec<(String, String)>,
}

/// Where a chat's CLI runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalInfo {
    Plain,
    Herdr { id: String, name: Option<String> },
}

/// The one attempt a client may start. The environment is the client's own to make.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatLaunch {
    pub handle: String,
    pub proc_num: u32,
    pub attempt_id: String,
    pub record_path: PathBuf,
    /// For the CLI. It is left out where the answer is kept on disk.
    pub token: String,
    /// For the TUI alone, when it has a server. It isn't kept either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_secret: Option<String>,
    pub program: PathBuf,
    /// The harness's and the person's. Where a server is to be told of, that is left out on disk too.
    pub args: Vec<String>,
    pub env_remove: Vec<String>,
    pub cwd: PathBuf,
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
        /// It runs as the home's service.
        #[serde(default)]
        supervised: bool,
    },
    Accepted(Accepted),
    ChatLaunch(ChatLaunch),
    ChatExited {
        /// The chat that was on the screen last.
        shown_handle: String,
    },
    /// An answer, an interrupt, a cancel or `spawn done` is on disk.
    Done,
    Thread(Box<ThreadState>),
    Waited {
        reason: WaitEnd,
        thread: Box<ThreadState>,
        /// The caller's TUI went on in another conversation, which may be given this instead.
        #[serde(default)]
        caller_moved: bool,
    },
    ConversationReported {
        handle: String,
        conflicted_with: Vec<String>,
    },
    /// While attached. `line` is a [`LogLine`], perhaps from a newer shim than the daemon.
    Line {
        proc_num: u32,
        line: Value,
    },
    Stopping,
    Hub(HubAnswer),
    Error {
        message: String,
    },
}

/// A message is on disk and will be given to the CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accepted {
    pub handle: String,
    pub message: String,
    pub assignment: String,
    /// The assignment was open already, and its one report covers this message too.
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
}

/// How a thread and one of its assignments stand. Texts too long for one line on the wire are cut, and end
/// by saying where the whole is.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadState {
    pub handle: String,
    pub parent: Option<String>,
    pub harness: HarnessKind,
    pub model: Option<String>,
    pub native_id: Option<String>,
    /// Empty for a chat, which has none.
    pub assignment: String,
    pub status: Status,
    /// Why it failed, was cancelled or was interrupted.
    pub reason: Option<String>,
    /// Put together from the executions that finished. Empty until the assignment has ended.
    pub report: String,
    /// Text of an execution that hasn't finished, or never did. Never the answer.
    pub unfinished_text: String,
    /// Its shim and CLI are gone and cleaned up after. Of a chat: no TUI shows it.
    pub ended: bool,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub permissions: Vec<Permission>,
    /// Spawns whose reports the assignment waits for.
    pub waiting_for: Vec<String>,
    /// Messages the CLI never got, or may not have.
    pub undelivered: Vec<Undelivered>,
    /// Commands that outlived the CLI and may still change files.
    pub leftovers: Vec<LeftoverProcess>,
    pub leftovers_may_be_incomplete: bool,
    /// The last log line this takes in.
    pub cursor: Cursor,
    /// Of a chat whose own TUI runs on: the conversation that it shows instead.
    #[serde(default)]
    pub moved_to: Option<String>,
    /// The threads whose programs have the same conversation open as this one's.
    #[serde(default)]
    pub conflicted_with: Vec<String>,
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
    /// Its execution is over; spawns or background commands of its own still run.
    Waiting,
    /// Asked to end; some CLI may still run.
    Cancelling,
    Ok,
    Failed,
    Cancelled,
}
