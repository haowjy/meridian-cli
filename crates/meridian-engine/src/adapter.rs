//! What every CLI's adapter has in common: what the CLI can do, how to launch it, and a translator
//! between its lines and the engine's events. None of it does I/O but [`is_session_saved`].

use crate::claude::ClaudeAdapter;
use crate::codex::CodexAdapter;
pub use crate::codex::{Conversations, TuiLink};
use crate::events::HarnessEvent;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    Claude,
    Codex,
    /// A test program that takes [`FakeLine`]s and prints [`HarnessEvent`]s.
    Fake,
}

impl HarnessKind {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Fake];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Fake => "fake",
        }
    }

    /// What it sets in every shell command: the conversation that the command belongs to. Of a subagent's,
    /// the one that started it.
    pub fn session_variable(self) -> Option<&'static str> {
        match self {
            Self::Claude => Some("CLAUDE_CODE_SESSION_ID"),
            Self::Codex => Some("CODEX_SESSION_ID"),
            Self::Fake => None,
        }
    }
}

/// What this adapter can do with its CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessCapabilities {
    pub can_resume: bool,
    pub can_fork: bool,
    pub can_join_mid_execution: bool,
    pub can_interrupt: bool,
    pub supports_permissions: bool,
    /// Whether a TUI gives the result of a call to the conversation on the screen by then, and not to
    /// the one that made the call.
    pub late_results_follow_the_screen: bool,
    /// Whether a TUI is a client of a server that Meridian has to run beside it. The server then names
    /// each new conversation itself, and what it says tells where the TUI is.
    pub tui_has_server: bool,
    /// Whether an assignment's report is checked against the request once, before it ends.
    pub closing_check: bool,
    /// Absent where nothing says how long the CLI's cache lives.
    pub default_cache_lifetime_secs: Option<u64>,
    /// The oldest version it was recorded with.
    pub min_version: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMode {
    Fresh,
    /// This native session. If it can't be resumed that is an error, never a fresh one.
    Resume(String),
}

#[derive(Debug, Clone)]
pub struct LaunchRequest {
    pub kind: HarnessKind,
    pub mode: SessionMode,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: PathBuf,
    /// Added to the CLI's own.
    pub system_prompt: Option<String>,
    /// The same text on disk, for a CLI that takes it as an argument: one argument holds at most
    /// 128 KiB on Linux, and a whole command line 32 KiB on Windows.
    pub system_prompt_file: Option<PathBuf>,
    /// The host decides every permission: user settings that let the CLI approve are overridden.
    pub lockdown: bool,
    pub account_dir: Option<PathBuf>,
    pub extra_env: Vec<(OsString, OsString)>,
    /// Absent for the CLI's usual name, looked up on `PATH`.
    pub cli_path: Option<PathBuf>,
    /// As the CLI's `--version` prints it.
    pub cli_version: Option<String>,
}

impl LaunchRequest {
    pub fn new(kind: HarnessKind, mode: SessionMode, cwd: PathBuf) -> Self {
        Self {
            kind,
            mode,
            model: None,
            effort: None,
            cwd,
            system_prompt: None,
            system_prompt_file: None,
            lockdown: false,
            account_dir: None,
            extra_env: Vec::new(),
            cli_path: None,
            cli_version: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Set on top of the environment the host gives the CLI.
    pub env: Vec<(OsString, OsString)>,
    pub env_remove: Vec<OsString>,
    pub cache_lifetime_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsupportedVersion {
    pub found: String,
    pub oldest: &'static str,
}

impl fmt::Display for UnsupportedVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { found, oldest } = self;
        write!(f, "version {found} is too old: {oldest} or later is needed")
    }
}

impl std::error::Error for UnsupportedVersion {}

pub fn capabilities(kind: HarnessKind) -> HarnessCapabilities {
    match kind {
        HarnessKind::Claude => crate::claude::capabilities(),
        HarnessKind::Codex => crate::codex::capabilities(),
        HarnessKind::Fake => HarnessCapabilities {
            can_resume: true,
            can_fork: false,
            can_join_mid_execution: true,
            can_interrupt: true,
            supports_permissions: true,
            late_results_follow_the_screen: false,
            tui_has_server: false,
            closing_check: false,
            default_cache_lifetime_secs: None,
            min_version: "0",
        },
    }
}

/// A version that can't be read is let through: it is newer than what is known here.
pub fn plan_launch(request: &LaunchRequest) -> Result<LaunchPlan, UnsupportedVersion> {
    let oldest = capabilities(request.kind).min_version;
    if let Some(found) = &request.cli_version
        && version(found).is_some_and(|found| Some(found) < version(oldest))
    {
        let found = found.clone();
        return Err(UnsupportedVersion { found, oldest });
    }
    let (name, args, account_variable) = match request.kind {
        HarnessKind::Claude => (
            "claude",
            crate::claude::args(request),
            crate::claude::CONFIG_VARIABLE,
        ),
        HarnessKind::Codex => ("codex", crate::codex::args(request), "CODEX_HOME"),
        HarnessKind::Fake => ("fake_agent", fake_args(request), "FAKE_HOME"),
    };
    let mut env = request.extra_env.clone();
    if let Some(dir) = &request.account_dir {
        env.push((account_variable.into(), dir.into()));
    }
    let asked = env
        .iter()
        .rev()
        .find(|(name, _)| name == crate::claude::CACHE_VARIABLE);
    let cache_lifetime_secs = match (request.kind, asked) {
        (HarnessKind::Claude, Some((_, lifetime))) if lifetime == "1h" => Some(3600),
        _ => capabilities(request.kind).default_cache_lifetime_secs,
    };
    Ok(LaunchPlan {
        program: request.cli_path.clone().unwrap_or_else(|| name.into()),
        args,
        env,
        env_remove: vec![crate::claude::NESTED_VARIABLE.into()],
        cache_lifetime_secs,
    })
}

/// Why a spawn's CLI can't be given this message, for whoever sends it. The CLI's adapter refuses it too.
pub fn refuses_message(kind: HarnessKind, text: &str) -> Option<&'static str> {
    match kind {
        HarnessKind::Claude => crate::claude::refuses_message(text),
        HarnessKind::Codex | HarnessKind::Fake => None,
    }
}

/// Whether a CLI with this program's environment can resume the session. Claude saves one only once it has
/// a message, and until then its ID is free to begin one with.
pub fn is_session_saved(kind: HarnessKind, native_id: &str) -> io::Result<bool> {
    if kind != HarnessKind::Claude {
        return Ok(true);
    }
    let set = std::env::var_os(crate::claude::CONFIG_VARIABLE).filter(|it| !it.is_empty());
    let config = match set {
        Some(config) => PathBuf::from(config),
        None => std::env::home_dir().unwrap_or_default().join(".claude"),
    };
    let projects = match std::fs::read_dir(config.join("projects")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        projects => projects?,
    };
    // Which directory it is in follows from where the session works, by rules of Claude's own.
    let transcript = format!("{native_id}.jsonl");
    for project in projects {
        if project?.path().join(&transcript).exists() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A CLI that a person drives in their terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_remove: Vec<String>,
}

/// What a call of Meridian's MCP tool says of where it comes from.
pub struct ToolCaller {
    /// The conversation, by the harness that would have named it there.
    pub conversations: Vec<(HarnessKind, String)>,
    /// Claude's ID of the call, whose conversation Claude's hook has reported.
    pub tool_use_id: Option<String>,
}

pub fn caller_of_tool(params: &Value) -> ToolCaller {
    let codex = text(params, "/_meta/sessionId");
    let codex = codex.map(|id| (HarnessKind::Codex, id.to_owned()));
    let tool_use_id = text(params, "/_meta/claudecode~1toolUseId");
    ToolCaller {
        conversations: codex.into_iter().collect(),
        tool_use_id: tool_use_id.map(str::to_owned),
    }
}

/// What a hook of Claude's is told.
pub struct ClaudeHook {
    pub session_id: String,
    /// The conversation is now on the screen.
    pub shown: bool,
    /// The call of Meridian's tool that the conversation is about to make.
    pub tool_use_id: Option<String>,
}

/// `None` for an event or a payload that isn't known.
pub fn read_claude_hook(event: &str, payload: &Value) -> Option<ClaudeHook> {
    let session_id = text(payload, "/session_id").filter(|id| !id.is_empty())?;
    let (shown, tool_use_id) = match event {
        "session-start" => (true, None),
        "pre-tool-use" => (false, Some(text(payload, "/tool_use_id")?.to_owned())),
        _ => return None,
    };
    Some(ClaudeHook {
        session_id: session_id.to_owned(),
        shown,
        tool_use_id,
    })
}

#[derive(Debug, Clone, Copy)]
pub struct TuiServer<'a> {
    pub url: &'a str,
    /// The variable in the TUI's environment that holds the secret the server lets it in with.
    pub secret_variable: &'a str,
}

/// What a TUI is to do.
#[derive(Debug, Clone, Copy)]
pub struct TuiRequest<'a> {
    pub kind: HarnessKind,
    /// The session to go on with, or to begin. None where its server names a new one.
    pub native_id: Option<&'a str>,
    pub is_resume: bool,
    pub model: Option<&'a str>,
    /// The program that its hooks and its MCP server run.
    pub meridian: &'a str,
    /// Its server, once that listens.
    pub server: Option<TuiServer<'a>>,
    /// The person's own arguments.
    pub passed: &'a [String],
}

/// The error is for the person.
pub fn plan_tui(request: &TuiRequest) -> Result<TuiPlan, &'static str> {
    let args = match request.kind {
        HarnessKind::Claude => crate::claude::tui_args(request)?,
        HarnessKind::Codex => crate::codex::tui_args(request)?,
        // Any program may stand in for one, so it is told nothing that it could trip over.
        HarnessKind::Fake => request.passed.to_vec(),
    };
    Ok(TuiPlan {
        program: request.kind.name().into(),
        args,
        env_remove: vec![crate::claude::NESTED_VARIABLE.to_owned()],
    })
}

/// The server behind a TUI, on a port of this machine that it picks (`tui_server_port`). It lets in whoever
/// has the secret with this SHA-256. `variables` are the names of all in the server's environment, which
/// Meridian's MCP server gets too: what it starts runs in that. `None` for a CLI whose TUI needs no server.
pub fn plan_tui_server(
    kind: HarnessKind,
    secret_sha256: &str,
    meridian: &str,
    variables: &[&str],
) -> Option<TuiPlan> {
    let left_out = crate::claude::NESTED_VARIABLE;
    let variables = variables.iter().filter(|name| **name != left_out);
    let variables: Vec<_> = variables.copied().collect();
    let args = match kind {
        HarnessKind::Codex => crate::codex::server_args(secret_sha256, meridian, &variables),
        HarnessKind::Claude | HarnessKind::Fake => return None,
    };
    Some(TuiPlan {
        program: kind.name().into(),
        args,
        env_remove: vec![left_out.to_owned()],
    })
}

/// The port that a TUI's server listens on by now, from the line of its stderr that says so.
pub fn tui_server_port(kind: HarnessKind, line: &str) -> Option<u16> {
    match kind {
        HarnessKind::Codex => crate::codex::server_port(line),
        HarnessKind::Claude | HarnessKind::Fake => None,
    }
}

/// `codex-cli 0.180.0` and `2.1.358 (Claude Code)` alike.
fn version(text: &str) -> Option<Vec<u64>> {
    text.split_whitespace().find_map(|word| {
        let release = word.split(['-', '+']).next()?;
        release.split('.').map(|part| part.parse().ok()).collect()
    })
}

pub fn adapter(request: &LaunchRequest) -> Box<dyn StdioAdapter> {
    match request.kind {
        HarnessKind::Claude => Box::new(ClaudeAdapter::new(request)),
        HarnessKind::Codex => Box::new(CodexAdapter::new(request)),
        HarnessKind::Fake => Box::new(FakeAdapter),
    }
}

/// The host records the events before it writes the lines.
#[derive(Debug, Default, PartialEq)]
pub struct AdapterStep {
    /// Without their newline.
    pub lines_to_write: Vec<String>,
    pub events: Vec<HarnessEvent>,
    /// The CLI took no notice of its own protocol, or has none for this: signal it.
    pub request_signal_interrupt: bool,
}

pub trait StdioAdapter: Send {
    fn capabilities(&self) -> HarnessCapabilities;
    fn on_stdout_line(&mut self, line: &str) -> AdapterStep;
    /// `join_active` puts it into the execution that is running.
    fn on_send_message(&mut self, id: &str, text: &str, join_active: bool) -> AdapterStep;
    /// Nothing, when the request is no longer open.
    fn on_answer_permission(&mut self, id: &str, allow: bool, message: Option<&str>)
    -> AdapterStep;
    /// Interrupt the running execution.
    fn on_interrupt(&mut self) -> AdapterStep;
    /// Called every second or so, with a clock that only goes forward.
    fn on_tick(&mut self, now_ms: u64) -> AdapterStep;
    /// Only what the CLI's end tells about messages: the core settles the rest.
    fn on_process_exit(&mut self, _code: Option<i32>, _signal: Option<i32>) -> AdapterStep {
        AdapterStep::default()
    }
}

fn fake_args(request: &LaunchRequest) -> Vec<OsString> {
    match &request.mode {
        SessionMode::Resume(id) => vec!["--resume".into(), id.into()],
        SessionMode::Fresh => Vec::new(),
    }
}

/// What the fake CLI is told.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FakeLine {
    Message {
        id: String,
        text: String,
        join: bool,
    },
    Answer {
        id: String,
        allow: bool,
    },
    Interrupt,
}

struct FakeAdapter;

fn tell_fake(line: &FakeLine) -> AdapterStep {
    AdapterStep {
        lines_to_write: vec![json!(line).to_string()],
        ..Default::default()
    }
}

impl StdioAdapter for FakeAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        capabilities(HarnessKind::Fake)
    }

    fn on_stdout_line(&mut self, line: &str) -> AdapterStep {
        let event = serde_json::from_str(line)
            .unwrap_or_else(|_| HarnessEvent::unknown("unreadable", &json!(line)));
        AdapterStep {
            events: vec![event],
            ..Default::default()
        }
    }

    fn on_send_message(&mut self, id: &str, text: &str, join: bool) -> AdapterStep {
        let (id, text) = (id.to_owned(), text.to_owned());
        tell_fake(&FakeLine::Message { id, text, join })
    }

    fn on_answer_permission(&mut self, id: &str, allow: bool, _: Option<&str>) -> AdapterStep {
        let id = id.to_owned();
        tell_fake(&FakeLine::Answer { id, allow })
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        tell_fake(&FakeLine::Interrupt)
    }

    fn on_tick(&mut self, _: u64) -> AdapterStep {
        AdapterStep::default()
    }
}

impl AdapterStep {
    /// A line of the CLI's, or nothing and an event that says so.
    pub(crate) fn parse(&mut self, line: &str) -> Option<Value> {
        let parsed = serde_json::from_str(line).ok().filter(Value::is_object);
        if parsed.is_none() && !line.trim().is_empty() {
            // Half a JSON line can't be scrubbed, so only plain text is shown.
            let shown = match line.trim_start().starts_with(['{', '[']) {
                true => format!("{} bytes of broken JSON", line.len()),
                false => line.to_owned(),
            };
            self.report("unreadable", &json!(shown));
        }
        parsed
    }

    pub(crate) fn write(&mut self, line: Value) {
        self.lines_to_write.push(line.to_string());
    }

    pub(crate) fn stream(&mut self, piece: Option<&str>, reasoning: bool) {
        if let Some(text) = piece.filter(|piece| !piece.is_empty()) {
            let text = text.into();
            self.events.push(HarnessEvent::Stream { text, reasoning });
        }
    }

    /// A model call finished. One that was cut off before it counted anything didn't.
    pub(crate) fn respond(&mut self, usage: Usage) {
        if usage != Usage::default() {
            self.events.push(HarnessEvent::ResponseCompleted {
                input_tokens: usage.input,
                output_tokens: usage.output,
                cache_read_tokens: usage.cache_read,
                cache_write_tokens: usage.cache_write,
            });
        }
    }

    pub(crate) fn report(&mut self, kind: &str, line: &Value) {
        self.events.push(HarnessEvent::unknown(kind, line));
    }

    /// `known` lists, between spaces, what the CLI writes and the engine has no use for.
    pub(crate) fn report_unless(&mut self, known: &str, kind: &str, line: &Value) {
        if !known.split_whitespace().any(|it| it == kind) {
            self.report(kind, line);
        }
    }
}

/// The core fills in the text.
pub(crate) fn failed(reason: &str, detail: Option<String>) -> HarnessEvent {
    HarnessEvent::ExecutionError {
        reason: reason.into(),
        detail: detail.filter(|detail| !detail.is_empty()),
        text: String::new(),
    }
}

pub(crate) fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer)?.as_str()
}

/// A deadline set without a clock at hand: it runs from the first tick after.
#[derive(Debug, Default)]
pub(crate) enum Timer {
    #[default]
    Off,
    Armed(u64),
    Due(u64),
}

impl Timer {
    /// True once, when the time is up.
    pub fn fired(&mut self, now_ms: u64) -> bool {
        match *self {
            Self::Armed(limit_ms) => *self = Self::Due(now_ms + limit_ms),
            Self::Due(at) if now_ms >= at => {
                *self = Self::Off;
                return true;
            }
            _ => {}
        }
        false
    }
}

#[derive(Debug, Default)]
pub(crate) struct Phase {
    pub compacting: bool,
    last: Option<&'static str>,
}

impl Phase {
    /// Report the phase if it changed.
    pub fn update(&mut self, execution_running: bool, asking: bool, out: &mut AdapterStep) {
        let phase = match (execution_running, self.compacting, asking) {
            (false, ..) => None,
            (_, true, _) => Some("compacting"),
            (_, _, true) => Some("waiting"),
            _ => Some("generating"),
        };
        if phase != self.last {
            self.last = phase;
            out.events.extend(phase.map(|phase| HarnessEvent::Phase {
                phase: phase.into(),
            }));
        }
        self.compacting &= execution_running;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    /// Take over the counts that are there, named in the order of the fields.
    pub fn update(&mut self, counts: &Value, names: [&str; 4]) {
        let fields = [
            &mut self.input,
            &mut self.output,
            &mut self.cache_read,
            &mut self.cache_write,
        ];
        for (field, name) in fields.into_iter().zip(names) {
            *field = counts[name].as_u64().unwrap_or(*field);
        }
    }

    pub fn since(self, before: Self) -> Self {
        Self {
            input: self.input.saturating_sub(before.input),
            output: self.output.saturating_sub(before.output),
            cache_read: self.cache_read.saturating_sub(before.cache_read),
            cache_write: self.cache_write.saturating_sub(before.cache_write),
        }
    }
}
