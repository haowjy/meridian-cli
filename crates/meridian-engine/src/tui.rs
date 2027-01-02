//! What Meridian needs of a CLI that a person drives in their terminal: how to open it, and what tells which
//! conversation is on its screen. Only [`is_session_saved`], [`tui_resumes_by`] and [`codex::Look::read`] do I/O.

pub mod agy;
mod claude;
pub mod codex;
pub mod opencode;
mod pi;

use crate::agy::Agy;
use crate::claude::Claude;
use crate::codex::Codex;
pub use crate::contract::Surroundings;
use crate::contract::{Harness, HarnessKind, NESTED_VARIABLE, text};
use crate::fake::Fake;
use crate::opencode::OpenCode;
use crate::pi::Pi;
use crate::policy::{Policy, PolicyHook};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io;
use std::path::{Path, PathBuf};

/// What became of something that was given to an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Arrived,
    /// It is proved that it didn't.
    NotArrived,
    Unknown,
}

/// What Meridian needs of one CLI's TUI. A CLI leaves out what it has nothing of.
trait Tui: Harness {
    /// The person's own arguments go after Meridian's. The error is for the person.
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str>;

    /// Adds the server's address to arguments already planned for this TUI, once that server listens.
    fn add_server(&self, _args: &mut Vec<String>, _server: TuiServer, _is_resume: bool) {}

    /// How its agent is given instructions without taking a setting of the person's away, if it can be.
    fn instructions(&self) -> Option<Instructions> {
        None
    }

    fn plugin(&self) -> Option<Plugin> {
        None
    }

    /// Whether Meridian's hook runs in it, started by the CLI or by the plugin.
    fn has_hook(&self) -> bool {
        false
    }

    /// Whether a new session gets its ID from the host. The others name it themselves.
    fn takes_new_session_id(&self) -> bool {
        false
    }

    /// It saves a session only once that has a message.
    fn saves_late(&self) -> bool {
        false
    }

    /// What of `passed` a headless run takes, and what it leaves out.
    fn headless_args(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        (passed.to_vec(), Vec::new())
    }

    /// Splits `passed` into `(other_args, permission_args)`, stopping at `--`.
    fn split_permissions(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        (passed.to_vec(), Vec::new())
    }

    /// Where these arguments say what the agent may do unasked, what the CLI's requests have to name of that. They count then, and ours
    /// leave it out.
    fn own_permissions(&self, _passed: &[String]) -> Option<Map<String, Value>> {
        None
    }

    /// Of the CLI's environment, what a host that itself runs in one has, and a new one mustn't.
    fn env_remove(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// The variable in which it looks for the secret that lets it into its server. None if it is told which one.
    fn secret_variable(&self) -> Option<&'static str> {
        None
    }

    /// For the person, once it has ended: how this conversation goes on without the host, where the TUI itself has just named
    /// a command that can't work. `shell` is where they type the next one, which may look for sessions elsewhere.
    fn resumes_by(
        &self,
        _native_id: &str,
        _cli: Surroundings,
        _shell: Surroundings,
    ) -> Option<String> {
        None
    }

    /// The port of the server behind it, from the line that says so.
    fn server_port(&self, _line: &str) -> Option<u16> {
        None
    }
}

enum Instructions {
    /// By this option, with the file that holds them.
    ByOption(&'static str),
    /// By the server behind it, as it opens a conversation ([`codex::TuiLink::open`], [`opencode::instruct`]).
    ByServer,
    /// By a file in the launch's own directory ([`agy::plugin`]).
    InOwnDir,
}

/// `None` for a program that has no TUI.
fn tui_of(kind: HarnessKind) -> Option<&'static dyn Tui> {
    match kind {
        HarnessKind::Agy => Some(&Agy),
        HarnessKind::Claude => Some(&Claude),
        HarnessKind::Codex => Some(&Codex),
        HarnessKind::OpenCode => Some(&OpenCode),
        HarnessKind::Pi => Some(&Pi),
        HarnessKind::Fake => Some(&Fake),
        _ => None,
    }
}

/// Any program may stand in for one, so it is told nothing that it could trip over.
impl Tui for Fake {
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str> {
        Ok(request.passed.to_vec())
    }

    fn takes_new_session_id(&self) -> bool {
        true
    }
}

/// Meridian's plugin for a CLI: `clients/` has them, with `clients/chat.ts` for what they do alike.
struct Plugin {
    /// By their paths in the plugin's directory, with what is in them.
    files: &'static [(&'static str, &'static str)],
    /// The path of the one that names the program that the plugin runs.
    program: &'static str,
}

const CHAT: &str = include_str!("../clients/chat.ts");

/// The files of Meridian's plugin for this CLI, by their paths in the plugin's directory. `meridian` is the program that it
/// runs. None for a CLI that has no plugin.
pub fn tui_plugin(kind: HarnessKind, meridian: &str) -> Vec<(&'static str, String)> {
    let Some(plugin) = tui_of(kind).and_then(Tui::plugin) else {
        return Vec::new();
    };
    let program = format!("export const MERIDIAN = {};\n", Value::from(meridian));
    let files = plugin.files.iter();
    let files = files.map(|(path, contents)| (*path, (*contents).to_owned()));
    files.chain([(plugin.program, program)]).collect()
}

/// Whether a CLI that is started like this can resume the session. Until it has saved one, its ID is free to begin one with.
pub fn is_session_saved(kind: HarnessKind, native_id: &str, cli: Surroundings) -> io::Result<bool> {
    let late = tui_of(kind).filter(|it| it.saves_late());
    let Some((store, how)) = late.and_then(|it| it.store(cli).zip(it.conversations())) else {
        return Ok(true);
    };
    Ok(!how.files_of(&store, native_id)?.is_empty())
}

/// What a person is told as their TUI ends, where the command that it printed can't work. `shell` is where they
/// type the next one.
pub fn tui_resumes_by(
    kind: HarnessKind,
    native_id: &str,
    cli: Surroundings,
    shell: Surroundings,
) -> Option<String> {
    tui_of(kind)?.resumes_by(native_id, cli, shell)
}

pub fn tui_takes_instructions(kind: HarnessKind) -> bool {
    tui_of(kind).is_some_and(|it| it.instructions().is_some())
}

pub fn takes_new_session_id(kind: HarnessKind) -> bool {
    tui_of(kind).is_some_and(Tui::takes_new_session_id)
}

/// What Meridian's hook in a TUI is told, by Claude itself or by Meridian's extension in Pi.
pub struct TuiHook {
    pub session_id: String,
    /// The conversation is now on the screen.
    pub shown: bool,
    /// The call of Meridian's tool that the conversation is about to make.
    pub tool_use_id: Option<String>,
    pub instructions: Option<HookedInstructions>,
    /// The person has just begun it, afresh or as a copy, and hasn't gone back to an older one.
    pub begins: bool,
}

/// Which instructions a conversation goes by that comes on the screen, where the CLI says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookedInstructions {
    /// Those that the TUI was started with: it begins, or was just summarized.
    OfTheTui,
    /// Those of the conversation before it on the screen, whose copy it is.
    OfTheOneBefore,
}

/// `None` for a CLI, an event or a payload that isn't known.
pub fn read_tui_hook(kind: HarnessKind, event: &str, payload: &Value) -> Option<TuiHook> {
    tui_of(kind).filter(|it| it.has_hook())?;
    let session_id = text(payload, "/session_id").filter(|id| !id.is_empty())?;
    let (shown, tool_use_id) = match event {
        "session-start" => (true, None),
        "pre-tool-use" => (false, Some(text(payload, "/tool_use_id")?.to_owned())),
        _ => return None,
    };
    let source = text(payload, "/source").filter(|_| shown);
    Some(TuiHook {
        session_id: session_id.to_owned(),
        shown,
        tool_use_id,
        instructions: match source {
            Some("startup" | "clear" | "compact") => Some(HookedInstructions::OfTheTui),
            Some("fork") => Some(HookedInstructions::OfTheOneBefore),
            _ => None,
        },
        begins: match source {
            Some(source) => ["startup", "clear", "compact", "fork"].contains(&source),
            None => shown && payload["begins"] == true,
        },
    })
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
    // A subagent has one of its own, and works for the one on the screen.
    let agy = text(params, "/_meta/antigravity.google~1root_conversation_id");
    let agy = agy.or_else(|| text(params, "/_meta/antigravity.google~1conversation_id"));
    let agy = agy.map(|id| (HarnessKind::Agy, id.to_owned()));
    let opencode = text(params, "/_meta/ai.opencode~1sessionID");
    let opencode = opencode.map(|id| (HarnessKind::OpenCode, id.to_owned()));
    let tool_use_id = text(params, "/_meta/claudecode~1toolUseId");
    ToolCaller {
        conversations: codex.into_iter().chain(agy).chain(opencode).collect(),
        tool_use_id: tool_use_id.map(str::to_owned),
    }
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
    /// The session to go on with, or to begin. None where the CLI names a new one itself.
    pub native_id: Option<&'a str>,
    pub is_resume: bool,
    pub model: Option<&'a str>,
    /// The program that its hooks and its MCP server run.
    pub meridian: &'a str,
    /// The directory with the files of its plugin ([`tui_plugin`]).
    pub plugin: Option<&'a Path>,
    /// The launch's own directory, where the TUI has one ([`ChatClient::Starter`]).
    pub own_dir: Option<&'a Path>,
    /// The file with Meridian's instructions for its agent.
    pub instructions: Option<&'a Path>,
    /// As in [`LaunchRequest::agent`](crate::contract::LaunchRequest::agent).
    pub agent: Option<&'a str>,
    /// The conversation that goes on may not have these.
    pub instructions_changed: bool,
    pub policy: &'a Policy,
    pub policy_hook: Option<&'a PolicyHook>,
    /// The person's own arguments.
    pub passed: &'a [String],
    /// The person's first prompt is there already, and the host's client gives it to the conversation.
    pub has_prompt: bool,
}

/// The error is for the person.
pub fn plan_tui(request: &TuiRequest) -> Result<TuiPlan, &'static str> {
    let tui = tui_of(request.kind);
    let tui = tui.ok_or("an ACP agent has no screen of its own")?;
    let mut passed = Vec::new();
    if let (Some(Instructions::ByOption(option)), Some(file)) =
        (tui.instructions(), request.instructions)
    {
        passed.extend([option.to_owned(), utf8(file)?.to_owned()]);
    }
    passed.extend_from_slice(request.passed);
    let args = tui.args(&TuiRequest {
        passed: &passed,
        ..*request
    })?;
    let env_remove = [NESTED_VARIABLE].into_iter().chain(tui.env_remove());
    Ok(TuiPlan {
        program: tui.name().into(),
        args,
        env_remove: env_remove.map(str::to_owned).collect(),
    })
}

fn utf8(path: &Path) -> Result<&str, &'static str> {
    path.to_str()
        .ok_or("Meridian's home has a path that isn't UTF-8")
}

/// Adds the server's address to arguments already planned by [`plan_tui`], once that server listens.
pub fn tui_add_server(
    kind: HarnessKind,
    args: &mut Vec<String>,
    server: TuiServer,
    is_resume: bool,
) {
    if let Some(tui) = tui_of(kind) {
        tui.add_server(args, server, is_resume);
    }
}

/// What of `passed` a headless run takes, and what it leaves out.
pub fn headless_args(kind: HarnessKind, passed: &[String]) -> (Vec<String>, Vec<String>) {
    let tui = tui_of(kind);
    tui.map_or_else(
        || (passed.to_vec(), Vec::new()),
        |it| it.headless_args(passed),
    )
}

/// Splits CLI arguments into `(other_args, permission_args)`, stopping at `--`.
pub fn split_permissions(kind: HarnessKind, passed: &[String]) -> (Vec<String>, Vec<String>) {
    let tui = tui_of(kind);
    tui.map_or_else(
        || (passed.to_vec(), Vec::new()),
        |it| it.split_permissions(passed),
    )
}

/// Where the CLI's own arguments, as somebody passed them, say what its agent may do unasked: what [`Policy::own_permissions`] is then.
pub fn own_permissions(kind: HarnessKind, passed: &[String]) -> Option<Map<String, Value>> {
    tui_of(kind)?.own_permissions(passed)
}

/// What a conversation is opened with, and what goes on record of that. It is settled before the conversation opens.
#[derive(Debug, Clone, Default)]
pub struct Telling {
    /// Ours for its agent, if there are any.
    pub instructions: Option<String>,
    /// As in [`LaunchRequest::agent`](crate::contract::LaunchRequest::agent).
    pub agent: Option<String>,
    /// What the host calls them. Empty where there are none.
    pub name: String,
    /// The thread whose instructions they are, unless it is the TUI's own.
    pub told_by: Option<String>,
    /// The conversation goes on, and may go by others.
    pub is_changed: bool,
    /// What its agent is held to, where a conversation keeps that itself, as in OpenCode. Codex's server has one for all
    /// ([`codex::Held`]).
    pub policy: Policy,
}

/// What the server behind a TUI is started with. It has secrets, so it is never printed.
#[derive(Clone, Copy)]
pub struct TuiServerRequest<'a> {
    pub kind: HarnessKind,
    /// Of the secret that lets a TUI in.
    pub secret_sha256: &'a str,
    /// The program that its MCP server runs.
    pub meridian: &'a str,
    /// What the server is given. Meridian's MCP server gets it too, as what that starts runs in it.
    pub env: &'a [(String, String)],
    /// Of a conversation that begins there, where only the server can say it.
    pub model: Option<&'a str>,
    pub policy: &'a Policy,
    pub policy_hook: Option<&'a PolicyHook>,
    /// Where it is started.
    pub cwd: &'a Path,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TuiServerPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(&'static str, String)>,
    pub env_remove: Vec<&'static str>,
    pub connection: TuiConnection,
}

/// How the TUI talks with its server, and Meridian with that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiConnection {
    /// One WebSocket ([`codex`]). The server lets in who has the TUI's secret, and ends when it is interrupted.
    WebSocket,
    /// HTTP ([`opencode`]). The server has a password of its own, in this variable, and ends with its stdin.
    Http { password_variable: &'static str },
}

/// The server behind a TUI, on a port of this machine that it picks ([`tui_server_port`]). The error is for the person.
pub fn plan_tui_server(request: &TuiServerRequest) -> Result<TuiServerPlan, &'static str> {
    let mut plan = match request.kind {
        HarnessKind::Codex => codex::server_plan(request),
        HarnessKind::OpenCode => opencode::server_plan(request)?,
        _ => return Err("this CLI's own screen has no server"),
    };
    plan.env_remove.push(NESTED_VARIABLE);
    Ok(plan)
}

/// The variable in the environment of this CLI's TUI that has to hold the secret. None if it takes any ([`TuiServer`]).
pub fn tui_secret_variable(kind: HarnessKind) -> Option<&'static str> {
    tui_of(kind)?.secret_variable()
}

/// The port that a TUI's server listens on by now, from the line that says so.
pub fn tui_server_port(kind: HarnessKind, line: &str) -> Option<u16> {
    tui_of(kind)?.server_port(line)
}
