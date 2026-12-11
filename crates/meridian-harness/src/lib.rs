//! The harness adapter boundary: what a harness can do, how to launch it, and, for a
//! harness Meridian reaches through the holder's stdio, a state machine with no I/O that
//! turns the holder's log and the daemon's intents into harness events and holder actions.

pub mod claude;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::ops::AddAssign;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

/// What a harness can do. An operation it cannot serve is refused, never approximated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub resume: bool,
    pub fork: bool,
    pub mid_turn_message: bool,
    pub interrupt: bool,
    pub asks: bool,
    pub draft: bool,
    pub attach_tui: bool,
    pub sandbox: bool,
    pub account: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub session: NativeSession,
    pub system_prompt_file: Option<PathBuf>,
    /// Profile name the harness shows for the session.
    pub agent: Option<String>,
    pub permission_mode: PermissionMode,
    /// The only tools offered, when set.
    pub tools: Option<Vec<String>>,
    pub disallowed_tools: Vec<String>,
    pub mcp_config: Option<PathBuf>,
    pub settings_file: Option<PathBuf>,
    pub prompt_cache: PromptCache,
    pub autocompact_pct: Option<u8>,
    /// The account: the harness configuration directory to run against.
    pub account_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeSession {
    /// A new native session, with its ID chosen up front when given.
    New {
        id: Option<String>,
    },
    Resume {
        id: String,
        fork: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    Auto,
    DontAsk,
    BypassPermissions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptCache {
    HarnessDefault,
    FiveMinutes,
    OneHour,
}

/// What the daemon starts. Planning it starts nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    /// Never secrets: the recipe is stored in the thread's journal.
    pub env: BTreeMap<String, OsString>,
    pub env_remove: Vec<String>,
    pub files: Vec<FileToWrite>,
    pub connection: Connection,
    /// How long the harness keeps the prompt cache warm, when known.
    pub cache_ttl_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileToWrite {
    pub path: PathBuf,
    pub contents: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    /// Through the holder, to the harness's stdin and stdout.
    Stdio,
}

/// One record of the holder's log, as the daemon read it. A torn line never gets here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogRecord {
    Stdout(String),
    Stderr(String),
    /// A line the holder accepted for the harness's stdin.
    Input(String),
    /// An action the holder accepted.
    Control(Control),
    /// Always the last record.
    Exit(Exit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Control {
    CloseStdin,
    Signal {
        signal: i32,
    },
    /// Terminate the harness's group, wait, then kill.
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub incomplete_cleanup: bool,
}

/// What the daemon wants carried out.
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    SendTurn {
        id: IntentId,
        text: String,
    },
    Answer {
        ask: AskId,
        decision: Decision,
    },
    Interrupt {
        id: IntentId,
    },
    /// End the process once it has finished what it was given.
    End,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Allow, with the tool input replaced when given.
    Allow {
        updated_input: Option<Value>,
    },
    Deny {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct IntentId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct AskId(pub String);

/// An intent as the log can name it. An answer is named by its ask: one answer per ask.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum IntentRef {
    Turn(IntentId),
    Interrupt(IntentId),
    Answer(AskId),
}

/// The states the adapter reports; `journaled` is the daemon's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentState {
    /// Its line is in the holder's log.
    Sent,
    /// The harness acknowledged it.
    Accepted,
    /// Final: it never reached the log.
    NotSent,
    /// Final: it reached the log, and the harness ended before acknowledging it.
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Log(LogRecord),
    Intent(Intent),
    /// A daemon restarted: it rebuilt this machine by replaying the whole log, the
    /// holder's writer handoff has completed, and these intents were journaled and not
    /// yet known to be final.
    Restarted {
        pending: Vec<IntentRef>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "output", rename_all = "snake_case")]
pub enum Output {
    Event(HarnessEvent),
    Holder(HolderAction),
    Intent {
        intent: IntentRef,
        state: IntentState,
    },
}

/// What a writer can ask of the holder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum HolderAction {
    WriteLine(String),
    Control(Control),
}

/// The type strings are shared with `@meridian-flow/runtime`'s `RuntimeEvent`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum HarnessEvent {
    #[serde(rename = "native.bound")]
    NativeBound { native_id: String },
    #[serde(rename = "turn.started")]
    TurnStarted { intent: Option<IntentId> },
    #[serde(rename = "phase")]
    Phase { phase: Phase },
    #[serde(rename = "stream")]
    Stream { kind: StreamKind, text: String },
    #[serde(rename = "tool.start")]
    ToolStart {
        tool_use_id: String,
        name: String,
        input: Value,
    },
    #[serde(rename = "tool.end")]
    ToolEnd { tool_use_id: String, is_error: bool },
    #[serde(rename = "response.completed")]
    ResponseCompleted { usage: Usage },
    #[serde(rename = "ask.opened")]
    AskOpened { ask: Ask },
    #[serde(rename = "ask.closed")]
    AskClosed { ask_id: AskId, reason: AskClosed },
    #[serde(rename = "turn.ended")]
    TurnEnded {
        outcome: TurnOutcome,
        /// Every intent the turn answered; messages sent mid-turn join the running turn.
        intents: Vec<IntentId>,
        usage: Usage,
        cost_usd: Option<f64>,
    },
    #[serde(rename = "harness.exited")]
    HarnessExited { exit: Exit },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Generating,
    Waiting,
    Compacting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamKind {
    Text,
    Reasoning,
}

/// The harness needs a person: here, permission to run a tool.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ask {
    pub id: AskId,
    pub tool_use_id: Option<String>,
    pub tool_name: String,
    pub input: Value,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AskClosed {
    Answered,
    /// The harness withdrew it, as on an interrupt.
    Withdrawn,
    HarnessExited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Ok,
    Interrupted,
    Error,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

impl AddAssign for Usage {
    fn add_assign(&mut self, other: Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_input_tokens += other.cache_read_input_tokens;
        self.cache_creation_input_tokens += other.cache_creation_input_tokens;
    }
}

/// What this process's turns cost: the run's totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Totals {
    pub turns: u32,
    pub usage: Usage,
    pub cost_usd: f64,
    /// Turns whose cost the harness did not report.
    pub unpriced_turns: u32,
}

/// A stdio adapter: one pure step from a state and an input to the next state and outputs.
pub trait StdioMachine: Default + Sized {
    fn step(self, input: Input) -> (Self, Vec<Output>);
}
