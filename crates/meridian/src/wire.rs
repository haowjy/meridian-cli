//! What is said between the daemon, its shims and its clients, one JSON line each.
//!
//! The shim's part is frozen from the first release: a shim keeps its build while the daemon is
//! replaced, so either may be the older one. Add a name, never change what one means.

mod hub;
mod listed;

pub use hub::*;
pub use listed::*;

use crate::limits::{Origin, Sandbox};
use crate::sandbox::Confinement;
use meridian_engine::adapter::{HarnessKind, HookedInstructions, NetworkPolicy, RootMode};
use meridian_engine::events::HarnessEvent;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const BUILD: &str = env!("CARGO_PKG_VERSION");

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// As a person reads it.
pub fn duration(seconds: u64) -> String {
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86_400);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{seconds}s"),
        (0, 0, _) => format!("{minutes}m"),
        (0, _, _) => format!("{hours}h {}m", minutes % 60),
        _ => format!("{days}d {}h", hours % 24),
    }
}

/// Of a time in seconds since 1970.
pub fn ago(at: u64) -> String {
    format!("{} ago", duration(unix().saturating_sub(at)))
}

/// Seconds since 1970.
pub fn unix() -> u64 {
    now_ms() / 1000
}

/// `2026-12-27T21:46:17Z`, for people and scripts.
pub fn utc(ms: u64) -> String {
    let seconds = ms / 1000;
    let (days, time) = (seconds / 86_400, seconds % 86_400);
    // Counted in years that begin in March, so that a leap day is a year's last.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = era * 400 + year + u64::from(month <= 2);
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// What another machine's caller has to be allowed for an operation, least first.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RemoteScope {
    /// Never from another machine.
    #[default]
    None,
    Read,
    Note,
    Spawn,
    Control,
    /// Trust alone. It is about a start that one of the two has asked the other for, and the operation itself looks
    /// for the record of that.
    Agreed,
}

/// A shim's whole stdin. It holds secrets and is never written to disk.
#[derive(Serialize, Deserialize)]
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
    /// Where the agent works, if elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_dir: Option<PathBuf>,
    /// The native session to continue. One that can't be is an error, never a fresh start.
    pub resume: Option<String>,
    /// Without one to continue: the native session to begin as a copy of. A shim that doesn't know it starts a fresh
    /// one, and never writes to this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<String>,
    pub system_prompt_file: Option<PathBuf>,
    /// What a recipe calls them (`Recipe::instructions`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions_name: String,
    /// The conversation that it goes on with may not go by these. A TUI's server asks about each one instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub instructions_changed: bool,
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
    /// Of a limited agent: its CLI starts with this policy, or not at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confinement: Option<Box<Confinement>>,
}

/// The first line of every connection to the daemon.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opening {
    Shim(ShimHello),
    Client(Box<ClientHello>),
    /// The client of the chat whose server this shim runs. From the answer on, both sides write as after `chat.follow`.
    Chat(ShimOf),
}

/// A shim, as only the daemon and that shim can name it. Also the program that a chat was started by, where that follows it.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ShimOf {
    pub thread_handle: String,
    pub proc_num: u32,
    pub shim_key: String,
}

impl Opening {
    /// A request to this machine.
    pub fn client(origin: Origin, key: Option<String>, request: ClientRequest) -> Self {
        Self::Client(Box::new(ClientHello {
            build: BUILD.to_owned(),
            machine: None,
            origin,
            key,
            asks_person: false,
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
pub const COMMANDS: &[&str] = &["start", "message", "answer", "interrupt", "close", CONFINES];
/// Not a command: the shim holds its CLI to [`ShimLaunch::confinement`]. One that doesn't say so has skipped that, and its
/// CLI isn't let start.
pub const CONFINES: &str = "confine";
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

#[derive(Serialize, Deserialize)]
pub struct ClientHello {
    pub build: String,
    /// Which machine is asked, by the name or ID it is trusted under, when the handle doesn't say. This one without
    /// either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(flatten)]
    pub origin: Origin,
    /// Repeating a request with its key gives the first attempt's answer and does nothing more.
    pub key: Option<String>,
    /// A person sits before this program, and it can ask them what has to be confirmed before something starts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_person: bool,
    pub request: ClientRequest,
}

/// `op` is an operation's name, which `registry.rs` has too. Those that are named otherwise here are from
/// before it, and an older build knows only that name.
///
/// **A build refuses a start that it can't read all of**: nothing in one may be unknown (`deny_unknown_fields`), and what has come to
/// it later is left out while it is empty. So no start runs without something that it was to have. The three `*.begin` are named so
/// for the builds from before that, which skip what they don't know.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    #[serde(alias = "daemon.ping")]
    Ping,
    #[serde(rename = "spawn.begin", alias = "spawn.create", alias = "spawn")]
    Spawn(SpawnRequest),
    /// Allow this client to start a chat's CLI in its own terminal. Then it tells how that went.
    #[serde(rename = "chat.begin", alias = "chat.start", alias = "chat_start")]
    ChatStart(ChatStartRequest),
    /// The attempt's record is there.
    #[serde(alias = "chat.started")]
    ChatStarted { handle: String, proc_num: u32 },
    /// Answered with [`ClientResponse::ChatExited`] once the process counts as ended. Without a code or a
    /// signal, its CLI never ran.
    #[serde(alias = "chat.exited")]
    ChatExited {
        handle: String,
        proc_num: u32,
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// A TUI's own hook says that the TUI is in this conversation, and with `shown` that it is on the
    /// screen. Answered once that is on disk.
    #[serde(alias = "chat.report_conversation")]
    ReportConversation {
        native_id: String,
        shown: bool,
        /// The call of the `meridian` tool that it is about to make, which then needs no other name.
        #[serde(default)]
        tool_use_id: Option<String>,
        /// Which ones the conversation goes by, where the TUI says it.
        #[serde(default)]
        #[schemars(with = "Option<String>")]
        instructions: Option<HookedInstructions>,
        /// The person has just begun it, afresh or as a copy. Without that it may be an older one.
        #[serde(default)]
        begins: bool,
        /// The chat that this program follows itself ([`ToFollow`]). Without one it has to be a child of the TUI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat: Option<ShimOf>,
    },
    /// This program stays with the chat, as [`ReportConversation`](Self::ReportConversation)'s does with its TUI. After
    /// the answer both sides write lines on this connection: it writes [`ChatWord`]s and gets [`ChatAnswer`]s. A newer one
    /// of the same process takes its place.
    #[serde(rename = "chat.follow")]
    ChatFollow,
    /// What the server behind a TUI is to open a conversation with, which goes on there. Answered with
    /// [`ClientResponse::ChatInstructions`].
    #[serde(rename = "chat.instructions")]
    ChatInstructions { native_id: String },
    #[serde(alias = "spawn.show")]
    Show {
        handle: String,
        /// Absent for the latest.
        assignment: Option<String>,
    },
    /// Answered once these assignments have their reports, or a permission request is open.
    #[serde(alias = "spawn.wait")]
    Wait {
        handle: String,
        assignment: String,
        /// To wait for besides that one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        also: Vec<Awaited>,
        /// The time that is left. A repeated request may have another.
        timeout_ms: Option<u64>,
        /// Go on waiting while permission requests are open.
        #[serde(default)]
        through_permissions: bool,
        /// Those reports in the answer that the caller is owed don't come to it by themselves any more. Needs a key, and
        /// the caller says [`Printed`] on the same connection once the agent has them, or they do come.
        #[serde(default)]
        takes: bool,
    },
    /// The reports that the caller is owed and can wait for.
    #[serde(rename = "spawn.owed")]
    Owed,
    /// The thread as it stands, then every log line after that.
    #[serde(alias = "thread.attach")]
    Attach {
        handle: String,
        /// The last line the caller has: the lines after it follow instead.
        after: Option<Cursor>,
    },
    #[serde(alias = "thread.message")]
    Message {
        handle: String,
        text: String,
        may_join: bool,
        /// Send it also where it would be held, or to a spawn that was cancelled.
        #[serde(default)]
        wake: bool,
        /// Send the message that was held under this ID, and not `text`.
        #[serde(default)]
        held: Option<String>,
        /// In case it starts the CLI.
        env: Vec<(String, String)>,
    },
    #[serde(alias = "thread.answer")]
    Answer {
        handle: String,
        request_id: String,
        allow: bool,
        message: Option<String>,
    },
    /// End the running reply, and leave the conversation open.
    #[serde(alias = "thread.interrupt")]
    Interrupt { handle: String },
    #[serde(alias = "spawn.cancel")]
    Cancel {
        handle: String,
        /// Of a spawn on another machine: end it here now, and have that machine cancel it once it can be reached.
        #[serde(default)]
        give_up: bool,
    },
    #[serde(alias = "spawn.done")]
    Done { handle: String },
    #[serde(alias = "daemon.stop")]
    DaemonStop,
    /// The spawns that aren't over and the chats that are open, here and on the trusted machines.
    #[serde(rename = "thread.live")]
    Live {
        /// Any directory in the project. Outside of one, every project of this machine is listed.
        #[serde(default)]
        project_root: Option<PathBuf>,
        #[serde(default)]
        global: bool,
        /// Only what this one has, by name or ID.
        #[serde(default)]
        machine: Option<String>,
        /// Only what this machine has.
        #[serde(default)]
        local: bool,
        /// Wait until the others have answered.
        #[serde(default)]
        refresh: bool,
    },
    #[serde(rename = "spawn.list")]
    SpawnList {
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        project_root: Option<PathBuf>,
        /// Absent for the active ones of every project, or the recent ones of one.
        #[serde(default)]
        view: Option<SpawnView>,
        limit: usize,
        #[serde(default)]
        global: bool,
        #[serde(default)]
        work: Option<String>,
        #[serde(default)]
        status: Option<String>,
    },
    /// What another machine asks for its own `live`: the live threads of every project here.
    #[serde(rename = "thread.list_summary")]
    ThreadListSummary,
    #[serde(rename = "work.list")]
    WorkList {
        #[serde(default)]
        project_root: Option<PathBuf>,
        /// The archived ones instead.
        #[serde(default)]
        done: bool,
    },
    #[serde(rename = "standing.show")]
    Standing {
        #[serde(default)]
        project_root: Option<PathBuf>,
        /// Absent for the calling thread's own.
        #[serde(default)]
        work: Option<String>,
    },
    /// Read the configuration again. An invalid one is refused, and the one before it stays in use.
    #[serde(rename = "config.reload")]
    ConfigReload {
        #[serde(default)]
        project_root: Option<PathBuf>,
        /// Also have threads whose cache is still warm start by it next time.
        #[serde(default)]
        force: bool,
        #[serde(default)]
        dry_run: bool,
    },
    /// What of this project counts only once its owner has confirmed it, and what they have said of its `[env]`.
    #[serde(rename = "config.review")]
    ConfigReview {
        #[serde(default)]
        project_root: Option<PathBuf>,
    },
    /// The owner's answer to what they were shown. Refused when the files say something else by now.
    #[serde(rename = "config.confirm")]
    ConfigConfirm {
        /// See [`PartReview`].
        place: PathBuf,
        part: Part,
        seen: String,
        /// It is to count. A no is kept only of its `[env]`: the rest is asked about again at the next start that needs it.
        counts: bool,
    },
    #[serde(rename = "config.show")]
    ConfigShow {
        #[serde(default)]
        project_root: Option<PathBuf>,
        /// With what `[idle]` comes to for each harness.
        #[serde(default)]
        all: bool,
    },
    #[serde(rename = "config.get")]
    ConfigGet {
        #[serde(default)]
        project_root: Option<PathBuf>,
        key: String,
    },
    #[serde(rename = "schema.show")]
    Schema {
        /// One operation's name. Absent for all. Called otherwise than `op`, which says what is asked.
        #[serde(default)]
        op_name: Option<String>,
    },
    /// The first half of joining a hub: have it take in this machine's key.
    #[serde(rename = "hub.enroll")]
    HubEnroll {
        url: String,
        token: String,
        /// Of a certificate to trust besides the system's.
        #[serde(default)]
        ca_cert: Option<PathBuf>,
    },
    /// The second half, asked of the daemon that stays: connect to that hub from now on. Answered once it is
    /// known how that went, or after a while.
    #[serde(rename = "hub.join")]
    HubJoin {
        url: String,
        hub_id: String,
        #[serde(default)]
        ca_cert: Option<PathBuf>,
    },
    #[serde(rename = "hub.leave")]
    HubLeave,
    #[serde(rename = "hub.status")]
    HubStatus,
    #[serde(rename = "hub.list")]
    HubList,
    /// Answered once it is known how that went.
    #[serde(rename = "hub.reconnect")]
    HubReconnect,
    /// What would be trusted, for a person to compare.
    #[serde(rename = "hub.candidate")]
    HubCandidate {
        machine: String,
        /// As in `hub.trust`. What that would refuse, this does too.
        #[serde(default)]
        replace: bool,
    },
    #[serde(rename = "hub.trust")]
    HubTrust {
        machine: String,
        /// What it was called when a person said yes to it. Refused when the hub calls it something else by now, as
        /// it would be trusted under that.
        #[serde(default)]
        name: Option<String>,
        /// What the person has compared, or was told by the machine's own owner.
        fingerprint: String,
        /// In place of the key that was trusted before.
        #[serde(default)]
        replace: bool,
    },
    #[serde(rename = "hub.distrust")]
    HubDistrust { machine: String },
    #[serde(rename = "hub.drain")]
    HubDrain {
        /// Seconds since 1970. Only told to the other machines.
        #[serde(default)]
        retire_at: Option<u64>,
    },
    #[serde(rename = "hub.cancel_drain")]
    HubCancelDrain,
    /// The three that machines ask each other for by themselves, until they are answered. This one runs a spawn of the
    /// other's. Its request key names it for good, so that asking again is safe.
    #[serde(rename = "remote.begin", alias = "remote.start")]
    RemoteStart(Box<RemoteStart>),
    /// Answered with how it stands once the cancel is on disk, or with an error of the code [`NEVER_STARTED`].
    #[serde(rename = "remote.cancel")]
    RemoteCancel {
        /// The key of its start.
        start: String,
    },
    /// What became of a start that was accepted, asked after either machine may have been set back to an older copy.
    /// Answered with how it stands when it is known, and its report comes, again if need be. With an error of the code
    /// [`NEVER_STARTED`] when it isn't, and then it never begins.
    #[serde(rename = "remote.known")]
    RemoteKnown {
        /// Its key.
        start: String,
    },
    /// How a spawn went that the other machine asked for, answered once that is on disk there. Or how it stands, before
    /// it is over: that it waits for somebody now, or goes on. That is news and nothing else, and nobody owes it.
    #[serde(rename = "remote.report")]
    RemoteReport {
        /// What it is called there.
        handle: String,
        start: String,
        state: Box<ThreadState>,
    },
}

/// What was to be cancelled never began, and never will.
pub const NEVER_STARTED: &str = "never_started";
/// It settles nothing, and can be asked again.
pub const NOT_NOW: &str = "not_now";

/// A spawn for another machine to run.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoteStart {
    /// What it is called on the machine that asks.
    pub handle: String,
    pub task: Task,
    /// Its directory is one there, or else below the project's root, with `/` between its parts. It says nothing of an
    /// environment, which is that of the machine it runs on.
    pub spawn: NewSpawn,
    /// The ID of the project, which is the same on both machines. Absent when the directory alone says where.
    pub project: Option<String>,
    /// What an agent may give it. A person has no limits.
    pub limits: Option<PortableLimits>,
    /// The ID of the project that it was asked for in, when its directory was named instead of that. Only to say so if
    /// that directory is in another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_in: Option<String>,
}

/// What an agent was given, for another machine to hold a spawn of the agent's to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PortableLimits {
    pub may_spawn: bool,
    pub remaining_depth: u32,
    #[schemars(with = "String")]
    pub sandbox: Sandbox,
    pub grants: Vec<PortableGrant>,
    #[schemars(with = "serde_json::Value")]
    pub network: NetworkPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PortableGrant {
    /// Below the project's root, as [`RemoteStart`]'s directory is.
    pub place: String,
    #[schemars(with = "String")]
    pub mode: RootMode,
}

impl ClientRequest {
    pub fn is_forced(&self) -> bool {
        matches!(self, Self::ConfigReload { force: true, .. })
    }

    /// The program and the arguments that it wants a CLI to be started with. What another machine sends says it by
    /// [`NewSpawn::how`] alone.
    pub fn how(&self) -> (Option<&Path>, &[String]) {
        let (program, args) = match self {
            Self::Spawn(SpawnRequest {
                from: SpawnFrom::New(new),
                ..
            }) => return new.how(),
            Self::Spawn(SpawnRequest {
                from: SpawnFrom::Continued(it),
                ..
            }) => (&it.program, &it.args),
            Self::ChatStart(it) => (&it.program, &it.args),
            _ => return (None, &[]),
        };
        (program.as_deref(), args)
    }

    /// What `op` is.
    pub fn wire_op(&self) -> &'static str {
        match self {
            Self::Ping => "ping",
            Self::Spawn(_) => "spawn.begin",
            Self::ChatStart(_) => "chat.begin",
            Self::ChatStarted { .. } => "chat_started",
            Self::ChatExited { .. } => "chat_exited",
            Self::ReportConversation { .. } => "report_conversation",
            Self::ChatFollow => "chat.follow",
            Self::ChatInstructions { .. } => "chat.instructions",
            Self::Show { .. } => "show",
            Self::Wait { .. } => "wait",
            Self::Owed => "spawn.owed",
            Self::Attach { .. } => "attach",
            Self::Message { .. } => "message",
            Self::Answer { .. } => "answer",
            Self::Interrupt { .. } => "interrupt",
            Self::Cancel { .. } => "cancel",
            Self::Done { .. } => "done",
            Self::DaemonStop => "daemon_stop",
            Self::Live { .. } => "thread.live",
            Self::SpawnList { .. } => "spawn.list",
            Self::ThreadListSummary => "thread.list_summary",
            Self::WorkList { .. } => "work.list",
            Self::Standing { .. } => "standing.show",
            Self::ConfigReload { .. } => "config.reload",
            Self::ConfigReview { .. } => "config.review",
            Self::ConfigConfirm { .. } => "config.confirm",
            Self::ConfigShow { .. } => "config.show",
            Self::ConfigGet { .. } => "config.get",
            Self::Schema { .. } => "schema.show",
            Self::HubEnroll { .. } => "hub.enroll",
            Self::HubJoin { .. } => "hub.join",
            Self::HubLeave => "hub.leave",
            Self::HubStatus => "hub.status",
            Self::HubList => "hub.list",
            Self::HubReconnect => "hub.reconnect",
            Self::HubCandidate { .. } => "hub.candidate",
            Self::HubTrust { .. } => "hub.trust",
            Self::HubDistrust { .. } => "hub.distrust",
            Self::HubDrain { .. } => "hub.drain",
            Self::HubCancelDrain => "hub.cancel_drain",
            Self::RemoteStart(_) => "remote.begin",
            Self::RemoteCancel { .. } => "remote.cancel",
            Self::RemoteKnown { .. } => "remote.known",
            Self::RemoteReport { .. } => "remote.report",
        }
    }

    /// The thread it is about. One of another machine is `NAME/p42`. Another machine names a spawn that it asked for by
    /// the key of its start.
    pub fn target_mut(&mut self) -> Option<&mut String> {
        match self {
            Self::Spawn(SpawnRequest { from, .. }) => match from {
                SpawnFrom::Continued(Continued { handle, .. })
                | SpawnFrom::Fork(ThreadRef::Thread(handle)) => Some(handle),
                SpawnFrom::New(_) | SpawnFrom::Fork(ThreadRef::Caller) => None,
            },
            Self::ChatStart(ChatStartRequest { resume, .. }) => resume.as_mut(),
            Self::ChatStarted { handle, .. }
            | Self::ChatExited { handle, .. }
            | Self::Show { handle, .. }
            | Self::Wait { handle, .. }
            | Self::Attach { handle, .. }
            | Self::Message { handle, .. }
            | Self::Answer { handle, .. }
            | Self::Interrupt { handle }
            | Self::Cancel { handle, .. }
            | Self::Done { handle } => Some(handle),
            _ => None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnRequest {
    pub task: Task,
    pub from: SpawnFrom,
    pub env: Vec<(String, String)>,
}

/// What a spawn is for, whatever it begins from.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub prompt: String,
    /// Absent for the caller's own, and for that of a continued spawn.
    pub work: Option<String>,
    /// A continued spawn keeps its own.
    pub description: Option<String>,
}

/// What a spawn begins from. Each says only what it may choose.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpawnFrom {
    New(NewSpawn),
    Continued(Continued),
    /// By the recipe of the thread that it is a copy of.
    Fork(ThreadRef),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NewSpawn {
    /// Absent when the agent's own is to be used.
    #[schemars(with = "Option<String>")]
    pub harness: Option<HarnessKind>,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    /// The directory that whoever asks is in. It says which project a person means.
    pub caller_dir: Option<PathBuf>,
    /// Where it is to work, if that was said: else where the agent that asks works, or the person is. Of a start on another
    /// machine, its place below the project's root there. An earlier build knows it by this name, and starts the CLI in it.
    #[serde(rename = "cwd")]
    pub task_dir: Option<PathBuf>,
    /// One of the project's agents, which Mars knows.
    pub agent: Option<String>,
    /// Skills of the project's, beside those of the agent. Mars adds what these bring along.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// A directory on the machine that is to run it, when that is another one. Without it, the one that is to the project
    /// there what the task directory is to it here.
    #[serde(rename = "cwd_there")]
    pub task_dir_there: Option<String>,
    /// The sessions whose work it is to know of. The first one's agent, harness and model stand in for those that are absent here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<ThreadRef>,
}

impl NewSpawn {
    /// See [`ClientRequest::how`].
    pub fn how(&self) -> (Option<&Path>, &[String]) {
        (self.program.as_deref(), &self.args)
    }
}

/// An ended spawn to go on with, which then becomes the caller's. What is absent stays as it was.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Continued {
    pub handle: String,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub model: Option<String>,
}

/// A thread that a new one begins from.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadRef {
    /// The one that asks.
    Caller,
    Thread(String),
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChatStartRequest {
    /// Continue this chat, or open this spawn's conversation in a chat. What else is absent stays as it was, and so does its directory.
    pub resume: Option<String>,
    #[schemars(with = "Option<String>")]
    pub harness: Option<HarnessKind>,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub model: Option<String>,
    /// As in [`NewSpawn`].
    #[serde(default)]
    pub caller_dir: Option<PathBuf>,
    #[serde(default, alias = "cwd")]
    pub task_dir: Option<PathBuf>,
    pub terminal: TerminalInfo,
    /// For the server behind the TUI, for Mars, to ask a CLI for its version, and for where it keeps its sessions. Where none of that is needed, only what sets
    /// a launch's configuration.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub agent: Option<String>,
    /// As in [`NewSpawn`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// As in [`NewSpawn`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<ThreadRef>,
}

/// Where a chat's CLI runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TerminalInfo {
    /// With braces, or serde takes unknown fields in it.
    Plain {},
    Herdr {
        id: String,
        name: Option<String>,
    },
}

/// The one attempt a client may start. The environment is the client's own to make, with `env` below it.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
pub struct ChatLaunch {
    pub handle: String,
    pub proc_num: u32,
    pub attempt_id: String,
    pub record_path: PathBuf,
    /// For the CLI. It is left out where the answer is kept on disk.
    pub token: String,
    /// Of `[env]`, what the client's own environment may lack. It isn't kept either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<(String, String)>,
    /// For the TUI alone, when it has a server. It isn't kept either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_secret: Option<String>,
    /// The variable that has to hold it, where the CLI looks only into one of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_secret_variable: Option<String>,
    pub program: PathBuf,
    /// The harness's and the person's. Where a server is to be told of, that is left out on disk too.
    pub args: Vec<String>,
    pub env_remove: Vec<String>,
    pub cwd: PathBuf,
    /// For what its agent runs elsewhere. Absent outside of any project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Where neither a plugin nor a server tells of the chat's conversations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<ToFollow>,
}

/// Its name alone, as many have an environment.
impl fmt::Debug for ClientRequest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let request = serde_json::to_value(self).unwrap_or_default();
        write!(out, "ClientRequest({})", request["op"])
    }
}

/// An answer that nobody expected is shown to the person, and this one has the chat's token, its TUI's secret and variables.
impl fmt::Debug for ChatLaunch {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "ChatLaunch({})", self.handle)
    }
}

/// A chat that the client follows itself, in a directory that it makes for this one launch.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ToFollow {
    /// What it proves with that it is this chat's. It is left out where the answer is kept on disk.
    pub shim_key: String,
    pub directory: PathBuf,
    /// The program for the plugin in it.
    pub meridian: String,
    /// The file with those for its agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<PathBuf>,
}

/// A line of one process's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cursor {
    pub proc_num: u32,
    pub line: u64,
}

/// What the client in a person's chat says. `id` is unique for good.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "say", rename_all = "snake_case")]
pub enum ChatWord {
    /// A turn may be started in this conversation, from now until this client says `Prompt` or is given something.
    Ready {
        id: String,
        native_id: String,
        /// When the last turn ended.
        since_ms: u64,
        /// How long the conversation is. Absent when the CLI doesn't tell, which counts as long.
        #[serde(default)]
        context_tokens: Option<u64>,
    },
    /// The last turn has ended. `Ready` follows once the person isn't at the box.
    Rests {
        native_id: String,
        since_ms: u64,
        #[serde(default)]
        context_tokens: Option<u64>,
    },
    /// Only the person's next prompt starts a turn in this conversation: it has had none since it is on the screen, or
    /// the last one was interrupted, failed or was refused something. Until this client says something else.
    Waits {
        id: String,
        native_id: String,
        /// When the last turn ended, of one that this client has seen.
        #[serde(default)]
        since_ms: Option<u64>,
        #[serde(default)]
        context_tokens: Option<u64>,
        /// If it is something else that keeps ours away: `NotWithThisCli`, `RequestOpen` or `OnlyWithPrompts`. With the first
        /// and without `since_ms`, whether a turn runs isn't known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<HeldUp>,
        /// Only whether the CLI takes anything has changed, by `why`. This says nothing of a turn, and comes whatever goes on.
        /// An older daemon takes the chat for idle until the next word.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        only_why: bool,
    },
    /// The person's prompt is going out in this conversation, and takes along what is given now. Answered at once.
    Prompt { id: String, native_id: String },
    /// The CLI has saved it.
    Arrived { offer: String },
    /// It didn't arrive, and it is certain that it won't.
    NotArrived { offer: String },
    /// It may have arrived, and this client can't find out any more.
    Unknown { offer: String },
}

/// A spawn's permission request, as text for one line of a terminal each.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AsksPerson {
    pub spawn: String,
    pub tool: String,
    /// How what it is to be used for begins.
    pub detail: String,
    /// The command that allows it, and how it declines instead. The chat's own shell is its agent's, which is refused.
    pub answer: String,
    /// When it is declined.
    pub until_ms: u64,
}

pub use meridian_engine::adapter::Fate;

/// What the daemon writes to such a client. A line that either side can't read ends the connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum ChatAnswer {
    /// `to` is the word that it answers. `text` is all that the chat is given.
    Offer {
        to: String,
        offer: String,
        text: String,
        /// Its line for the person, in Markdown: from whom it is and what became of that, and nothing that an agent wrote.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shown: Option<String>,
    },
    /// Nothing goes along with this prompt, or that conversation isn't the one that the chat shows.
    Nothing { to: String },
    /// What became of these offers to this conversation? Whoever has to look into it answers only while it is shown: whenever
    /// it comes back this is asked again. An offer of this chat's own process is asked about whatever is shown.
    Ask {
        native_id: String,
        offers: Vec<String>,
        /// They were made for the process of this very chat, and are open.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        yours: bool,
    },
    /// What the client said of this offer is on disk, so it can forget it.
    Settled { offer: String },
    /// What the person at this chat is asked to permit now, the oldest first. It takes the place of what was said before,
    /// and holds as long as the connection does. **For the person's eyes alone**: the agent may not answer it, and is
    /// never told of it. Nobody says that it arrived.
    Permissions {
        /// The conversation on whose screen this belongs, by the CLI's ID. An older daemon doesn't say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_id: Option<String>,
        open: Vec<AsksPerson>,
        /// How many more there are. They come up as these are over.
        others: usize,
    },
    /// The connection ends here, for good.
    Refused { message: String },
}

/// Of what an older build doesn't say, where the other answer would claim something.
fn unknown() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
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
    Held(HeldBack),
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
        /// Those asked for besides that one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        also: Vec<ThreadState>,
        /// For which one answer had no room. They can be waited for again.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        left: Vec<Awaited>,
        /// The spawns in it whose reports are being given to the caller by themselves too.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        on_their_way: Vec<String>,
        /// The caller's TUI went on in another conversation, which may be given this instead.
        #[serde(default)]
        caller_moved: bool,
    },
    Owed {
        reports: Vec<Awaited>,
        /// The spawns whose reports are being given to the caller already.
        on_their_way: Vec<String>,
    },
    ConversationReported {
        handle: String,
        conflicted_with: Vec<String>,
        /// The conversation that this TUI has just left, if its agent is still owed anything there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<LeftBehind>,
        /// This one now shows, and its agent goes by the instructions of the TUI's own chat, named here, instead of its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goes_by: Option<String>,
    },
    ChatInstructions {
        /// Holds them. Absent when its agent is told nothing of ours.
        file: Option<PathBuf>,
        /// What the log is to say that the conversation holds. An older daemon doesn't say it, and is told nothing by that.
        #[serde(default)]
        name: Option<String>,
        /// The thread that they are of, unless it is the TUI's own.
        told_by: Option<String>,
        /// The conversation may not go by them yet, as it does where an older daemon doesn't say it.
        #[serde(default = "unknown")]
        is_changed: bool,
    },
    /// While attached. `line` is a [`LogLine`], perhaps from a newer shim than the daemon.
    Line {
        proc_num: u32,
        line: Value,
    },
    /// To an `attach` that goes on: only the connection with that machine is missing, so it asks again.
    Away {
        why: String,
    },
    Stopping,
    Threads(ThreadList),
    Work(WorkList),
    Standing(StandingOrders),
    ConfigReloaded(ConfigReloaded),
    ConfigReview(ProjectReview),
    /// Nothing was started: whoever asked has a person to ask first ([`ClientHello::asks_person`]). Then it asks for the same again.
    Unconfirmed(PartReview),
    ConfigShown(ConfigShown),
    ConfigSetting(ConfigSetting),
    Schemas(OperationSchemas),
    HubEnrolled(HubEnrolled),
    /// After joining, reconnecting and draining too.
    HubStatus {
        #[serde(flatten)]
        status: Box<HubStatus>,
        /// The daemon that answers is the home's service.
        supervised: bool,
    },
    HubLeft(HubLeft),
    HubMachines(HubMachines),
    HubCandidate(HubCandidate),
    HubTrust(HubTrust),
    Error {
        message: String,
        /// Says for a program what `message` says for people. An older build has none.
        #[serde(default)]
        code: Option<String>,
        /// How it goes on all the same. **Only for as long as nobody else carries the work on**, or two would do it. The one who shows
        /// it knows that best: another machine may have added to `successors`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        how: Option<String>,
        /// Of a message to a session that has ended: who carries its work on.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        successors: Vec<Successor>,
    },
}

impl ClientResponse {
    /// Who carries on the work of the session that a message was for.
    pub fn successors_mut(&mut self) -> Option<&mut Vec<Successor>> {
        match self {
            Self::Accepted(accepted) => Some(&mut accepted.successors),
            Self::Held(held) => Some(&mut held.successors),
            Self::Error { successors, .. } => Some(successors),
            _ => None,
        }
    }

    /// Every field that names a thread, or who asked for something.
    pub fn names_mut(&mut self) -> Vec<&mut String> {
        match self {
            Self::Accepted(accepted) => {
                let successors = accepted.successors.iter_mut().map(|it| &mut it.handle);
                std::iter::once(&mut accepted.handle)
                    .chain(successors)
                    .collect()
            }
            Self::Held(held) => {
                let successors = held.successors.iter_mut().map(|it| &mut it.handle);
                std::iter::once(&mut held.handle)
                    .chain(successors)
                    .collect()
            }
            Self::Error { successors, .. } => {
                successors.iter_mut().map(|it| &mut it.handle).collect()
            }
            Self::Thread(thread) => thread.names_mut().collect(),
            Self::Waited { thread, also, .. } => {
                let threads = std::iter::once(&mut **thread).chain(also);
                threads.flat_map(ThreadState::names_mut).collect()
            }
            Self::Threads(list) => {
                let threads = list.threads.iter_mut();
                threads.flat_map(ThreadSummary::names_mut).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// A message is on disk and will be given to the CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Accepted {
    pub handle: String,
    pub message: String,
    pub assignment: String,
    /// The assignment was open already, and its one report covers this message too.
    pub joined: bool,
    /// The sender is owed no report.
    pub note: bool,
    /// What Mars said, and what of the agent's profile this build doesn't hold it to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Of a message that woke it: who carries its work on too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub successors: Vec<Successor>,
}

/// A session that carries on the work of the one that a message was for. It has only what `live` and `spawn show` tell anyone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Successor {
    pub handle: String,
    pub kind: SuccessorKind,
    pub relation: Relation,
    /// How many sessions it is from the one that was addressed.
    pub hops: u32,
    /// It takes messages.
    pub live: bool,
    pub status: SuccessorStatus,
    /// The prompt cache of an idle one. Null where nobody knows, and for any other.
    pub idle: Option<Warmth>,
    pub agent: Option<String>,
    pub work: Option<String>,
    /// Since when it is idle or over. Of one that runs, when this was said.
    pub active_at: String,
}

/// The first is named first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SuccessorKind {
    /// A person's chat.
    Primary,
    Spawn,
}

/// How a session came from another, the closest first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// Its person went on in it, in the same TUI.
    Moved,
    /// It was started `--from` the other.
    From,
    /// It began as a copy, and the other keeps its work.
    Fork,
}

impl Relation {
    const ALL: [Self; 3] = [Self::Moved, Self::From, Self::Fork];

    pub fn name(self) -> &'static str {
        match self {
            Self::Moved => "moved",
            Self::From => "from",
            Self::Fork => "fork",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|it| it.name() == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuccessorStatus {
    Running,
    Idle,
    Succeeded,
    Failed,
    Cancelled,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Warmth {
    /// Or so little that it doesn't matter.
    Warm,
    Cold,
}

/// How long a message is held for a chat that hasn't been given it. After that only a command sends it.
pub const HELD_DAYS: u64 = 7;

/// A message that the CLI wasn't given, as that would have woken it. Its text is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HeldBack {
    pub handle: String,
    /// With `held`, it sends the message after all.
    pub held: String,
    /// It goes only when it is asked for by its ID, whatever else wakes the spawn. So it is for every spawn.
    pub refused: bool,
    pub because: HeldBecause,
    /// It goes along by itself until then ([`HELD_DAYS`]). Absent if it never does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// How long its conversation is, if that is known.
    pub context_tokens: Option<u64>,
    /// The prompt cache of its conversation has expired, or `idle.wake` says that nothing wakes it.
    #[serde(default)]
    pub is_cold: bool,
    /// Who carries its work on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub successors: Vec<Successor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldBecause {
    /// Its prompt cache is gone, and its conversation isn't short.
    Cold,
    /// `idle.wake` is `never` for it.
    NeverWoken,
    /// It is on a chat's screen, and gets the message as soon as that has nothing to do, or with the person's prompt.
    InChat,
    /// The same, but nothing in that chat says now when that is.
    NoClient,
    /// It is on a chat's screen, and only the person's next prompt brings it, however the message was sent.
    WaitsForPerson,
    /// It has ended, and may do more than its sender, who is held to a sandbox. No message of theirs wakes it.
    WiderLimits,
}

/// One assignment of a spawn, whose report somebody waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Awaited {
    pub handle: String,
    pub assignment: String,
}

/// What a client says once it has printed the answer to a wait that takes reports. When the connection ends without it,
/// nobody can tell whether the agent has them.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "notify", rename = "printed")]
pub struct Printed {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitEnd {
    Finished,
    Permission,
    Timeout,
    /// The machine that it runs on couldn't be reached for a while. It isn't over, and this is said once.
    Unreachable,
}

/// How a thread and one of its assignments stand. Texts too long for one line on the wire are cut, and end
/// by saying where the whole is.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ThreadState {
    pub handle: String,
    /// The one that it is on, and that its paths are of. Absent for this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub parent: Option<String>,
    /// Absent while another machine runs it and hasn't said which.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub harness: Option<HarnessKind>,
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
    /// The latest that was taken for it, whether or not the CLI has it yet.
    #[serde(default)]
    pub last_message: Option<LastMessage>,
    /// Messages the CLI never got, or may not have. One whose text was held is among those instead.
    pub undelivered: Vec<Undelivered>,
    /// Messages that didn't wake it, whatever its assignment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<Held>,
    /// Whoever asks was given this report before, and nobody can tell whether it arrived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_not_have_arrived: bool,
    /// Reports that it was sent, and nobody can tell whether it has them. They aren't sent again: they were sent twice, or
    /// Meridian's plugin in the chat is still looking for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncertain_reports: Vec<Awaited>,
    /// Of a chat's conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_reports: Option<ChatReports>,
    /// Commands that outlived the CLI and may still change files.
    pub leftovers: Vec<LeftoverProcess>,
    pub leftovers_may_be_incomplete: bool,
    /// The last log line this takes in.
    pub cursor: Cursor,
    /// Only between machines. Of two states that one daemon told, the later has the higher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    /// Of a chat whose own TUI has gone on to another conversation: the one that it shows. Also after its end, where it never had
    /// one of its own.
    #[serde(default)]
    pub moved_to: Option<String>,
    /// The threads whose programs have the same conversation open as this one's.
    #[serde(default)]
    pub conflicted_with: Vec<String>,
    /// The thread whose conversation it began as a copy of.
    #[serde(default)]
    pub forked_from: Option<String>,
    /// The threads whose work it was told of at its start (`--from`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from_threads: Vec<String>,
    /// The thread that its person went on from: they began this one in the same TUI, as with `/clear`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub work: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub project: String,
    /// The project has the same ID on every machine.
    #[serde(default)]
    pub project_shared: bool,
    #[serde(default)]
    pub project_root: Option<PathBuf>,
    /// Where it works.
    #[serde(default)]
    pub task_dir: Option<PathBuf>,
    /// Where its CLI starts.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Of a spawn that was started from here on another machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<RunsOn>,
}

impl ThreadState {
    /// Of a chat without a conversation of its own, whose it had on its screen.
    pub fn only_showed(&self) -> Option<&str> {
        let is_chat = self.assignment.is_empty();
        let shown = self.moved_to.as_deref();
        shown.filter(|_| is_chat && self.native_id.is_none())
    }

    /// See [`ClientResponse::names_mut`].
    pub fn names_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let one = [
            &mut self.parent,
            &mut self.moved_to,
            &mut self.forked_from,
            &mut self.moved_from,
        ];
        let last = self.last_message.as_mut().map(|it| &mut it.from);
        let there = self.runs_on.as_mut().and_then(|it| it.handle.as_mut());
        let of_chat = self.chat_reports.iter_mut();
        let of_chat = of_chat.flat_map(|it| it.ready.iter_mut().chain(&mut it.on_their_way));
        let uncertain = self.uncertain_reports.iter_mut().chain(of_chat);
        let held = self.held.iter_mut().map(|it| &mut it.from);
        let undelivered = self.undelivered.iter_mut().map(|it| &mut it.from);
        std::iter::once(&mut self.handle)
            .chain(one.into_iter().flatten())
            .chain(last)
            .chain(there)
            .chain(uncertain.map(|it| &mut it.handle))
            .chain(held)
            .chain(undelivered)
            .chain(&mut self.waiting_for)
            .chain(&mut self.conflicted_with)
            .chain(&mut self.from_threads)
    }
}

/// Where such a spawn runs, and how much of what is said of it is news.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunsOn {
    pub machine: String,
    /// What it is called there. Absent until that machine has taken it.
    pub handle: Option<String>,
    /// Why nothing comes from that machine now, as far as is known, and what to do.
    pub silence: Option<HubProblem>,
    /// It is over here, and that machine is still to be told to cancel it.
    pub owes_cancel: bool,
    /// How long ago that machine said how it stands. Absent when it hasn't since this daemon was started.
    pub said_seconds_ago: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Permission {
    /// `<process>.<line>`: where in the logs of the thread it was opened.
    pub id: String,
    /// The CLI's own, which it may give again.
    #[serde(skip)]
    pub harness_id: String,
    pub tool: String,
    pub detail: Value,
    pub opened_ms: u64,
}

/// Not its text. It lets a sender find out whether a message arrived whose answer was lost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LastMessage {
    /// `owner`, a handle, or either on another machine.
    pub from: String,
    /// UTC, as in the lists, by the clock of the machine that the thread is on.
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Undelivered {
    pub message: String,
    /// As in [`LastMessage`].
    #[serde(default)]
    pub from: String,
    pub text: String,
    /// It may have been read. When false it certainly wasn't, and can be sent again.
    pub unknown: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Held {
    pub id: String,
    /// As in [`LastMessage`].
    pub from: String,
    pub at: String,
    pub text: String,
    /// It goes by itself, with the person's next prompt at the latest. Otherwise only when it is asked for by its ID.
    pub goes_along: bool,
    /// It was held for a chat until its time was over ([`HELD_DAYS`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired: bool,
    /// A chat was given it, and hasn't said yet what became of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_its_way: bool,
    /// Nobody can tell whether it was read. It isn't sent again by itself.
    pub may_have_arrived: bool,
    /// Why the CLI wouldn't take it. It isn't sent again by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    /// Whoever this is said to may have it sent now, by its ID.
    #[serde(default)]
    pub may_wake: bool,
}

/// A conversation that a chat has gone on from, whose spawns' reports come there and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeftBehind {
    pub handle: String,
    /// The spawns whose reports are there.
    pub ready: Vec<String>,
    /// Those that still work.
    pub running: Vec<String>,
}

/// Why nothing can start a turn in a chat's conversation now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HeldUp {
    /// No chat shows it.
    NotOpen,
    /// Two programs have it open, and what one of them were given the other wouldn't know. It takes no messages either.
    OpenTwice,
    /// Meridian isn't connected to the CLI of the chat that shows it. A message is kept until it is.
    NoClient,
    /// It is idle, and what is there for it goes along with the person's next prompt: they stopped its last turn or refused
    /// it something, it failed, or it has had none since it was opened.
    WaitsForPerson,
    /// This version of its CLI, or how it is set up, takes nothing of ours, or it failed with a prompt that had something of
    /// ours. So for this conversation until the chat is closed. Or what the CLI saves can't be read, until it can.
    NotWithThisCli,
    /// Something that its person asked for there runs without an answer yet, such as a shell command. Until that is done, what
    /// is there for it only goes along with their next prompt.
    RequestOpen,
    /// Meridian can't have its CLI begin a turn: that didn't say in time what became of an earlier one, or can't be reached. So reports and
    /// messages only go along with its person's prompts, until the chat is opened again.
    OnlyWithPrompts,
}

impl HeldUp {
    /// It is idle, and its person's next prompt brings what is there for it.
    pub fn is_idle(self) -> bool {
        self.is_for_a_prompt() || self == Self::RequestOpen
    }

    /// Nothing else brings it.
    pub fn is_for_a_prompt(self) -> bool {
        matches!(self, Self::WaitsForPerson | Self::OnlyWithPrompts)
    }
}

/// The reports of its spawns that a chat's agent hasn't had.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatReports {
    /// Something in the chat gives it these by itself, at the latest with the person's next prompt. Otherwise its agent has
    /// to ask.
    pub come_by_themselves: bool,
    /// Why none starts a turn now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_up: Option<HeldUp>,
    pub ready: Vec<Awaited>,
    pub on_their_way: Vec<Awaited>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeftoverProcess {
    pub pid: u32,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

impl Status {
    pub fn is_over(self) -> bool {
        matches!(self, Self::Ok | Self::Failed | Self::Cancelled)
    }
}

/// What the daemon said no to, with its word for why that a program can go by.
#[derive(Debug)]
pub struct Refusal {
    pub code: String,
    pub message: String,
    /// See [`ClientResponse::Error`].
    pub how: Option<String>,
    pub successors: Vec<Successor>,
    /// Within the daemon: the part of which place its owner could answer for, and it wouldn't be said.
    pub unanswered: Option<(PathBuf, Part)>,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let is_carried_on = self.successors.iter().any(|it| it.live);
        let how = self.how.as_deref().filter(|_| !is_carried_on);
        f.write_str(&why_and_how(&self.message, how))
    }
}

impl std::error::Error for Refusal {}

pub fn why_and_how(why: &str, how: Option<&str>) -> String {
    how.map_or_else(|| why.to_owned(), |how| format!("{why}. {how}"))
}

impl Refusal {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            how: None,
            successors: Vec::new(),
            unanswered: None,
        }
    }
}

/// Like [`crate::limits::refused`], with a word for a program instead of `refused`.
pub fn refused_as(code: &str, message: impl Into<String>) -> std::io::Error {
    let kind = std::io::ErrorKind::PermissionDenied;
    std::io::Error::new(kind, Refusal::new(code, message))
}

/// Of what [`ClientResponse::Error`] holds. An older daemon gives no code.
pub fn refusal(message: String, code: Option<String>) -> std::io::Error {
    // It names every operation or field that it does know.
    let is_unread = ["unknown variant", "unknown field"];
    if is_unread.iter().any(|it| message.starts_with(it)) {
        return refused_as(
            "unknown_operation",
            "the Meridian daemon that runs is older than this program and doesn't know all that it is asked. Restart it: \
             `meridian-next daemon stop`, and the next command starts the new one",
        );
    }
    let code = code.unwrap_or_else(|| "failed".to_owned());
    std::io::Error::other(Refusal::new(code, message))
}
