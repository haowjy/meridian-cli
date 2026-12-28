//! What Meridian needs of a CLI that a person drives in their terminal: how to open it, and what tells which
//! conversation is on its screen. Only [`is_session_saved`] does I/O.

mod claude;
mod codex;

pub use claude::{ClaudeHook, read_claude_hook};
pub use codex::{Conversations, TuiLink};

use crate::claude::{CONFIG_VARIABLE, Claude};
use crate::codex::Codex;
use crate::contract::{CliAdapter, Harness, HarnessKind, NESTED_VARIABLE, text};
use crate::fake::Fake;
use serde_json::Value;
use std::io;
use std::path::PathBuf;

/// Whether a CLI with this program's environment can resume the session. Claude saves one only once it has
/// a message, and until then its ID is free to begin one with.
pub fn is_session_saved(kind: HarnessKind, native_id: &str) -> io::Result<bool> {
    if kind != HarnessKind::Claude {
        return Ok(true);
    }
    let set = std::env::var_os(CONFIG_VARIABLE).filter(|it| !it.is_empty());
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
    let (name, args) = match request.kind {
        HarnessKind::Claude => (Claude.name(), claude::args(request)?),
        HarnessKind::Codex => (Codex.name(), codex::args(request)?),
        // Any program may stand in for one, so it is told nothing that it could trip over.
        HarnessKind::Fake => (Fake.name(), request.passed.to_vec()),
        _ => return Err("Meridian can't open a chat in this CLI's own screen yet"),
    };
    Ok(TuiPlan {
        program: name.into(),
        args,
        env_remove: vec![NESTED_VARIABLE.to_owned()],
    })
}

/// The arguments a person gave the TUI, for a headless run that goes on from its conversation.
pub fn headless_args(kind: HarnessKind, passed: &[String]) -> Vec<String> {
    match kind {
        HarnessKind::Codex => codex::headless_args(passed),
        // Claude ignores a first prompt there, and what is about the screen.
        _ => passed.to_vec(),
    }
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
    let left_out = NESTED_VARIABLE;
    let variables = variables.iter().filter(|name| **name != left_out);
    let variables: Vec<_> = variables.copied().collect();
    let (name, args) = match kind {
        HarnessKind::Codex => (
            Codex.name(),
            codex::server_args(secret_sha256, meridian, &variables),
        ),
        _ => return None,
    };
    Some(TuiPlan {
        program: name.into(),
        args,
        env_remove: vec![left_out.to_owned()],
    })
}

/// Drives a conversation that a person has open in a TUI, over a connection of its own to the TUI's server. `None`
/// for a CLI whose TUI has no server.
///
/// Nothing can be asked of it but that conversation, as every setting is the person's. The host connects, and
/// again whenever the connection is lost. It tells the engine of each with [`StreamState::line`], in order with
/// the server's messages, and gives those as lines. `harness.exited` then says that the adapter gave up, or, from
/// `Engine::exited`, that the host did: the host closes its connection, and the TUI goes on.
///
/// An execution that began without a message of the engine's is the person's (`Execution::began_alone`). An
/// interrupt of it does nothing, also where it names a message that joined, and what it asks for is left to the
/// person. One that began with a message of ours can be interrupted, also once the person has typed into it: the
/// CLI then drops what it hasn't taken of theirs. Whoever offers an interrupt here has to say so, or not offer it.
///
/// [`StreamState::line`]: crate::contract::StreamState::line
pub fn attach_to_tui(kind: HarnessKind, native_id: &str) -> Option<Box<dyn CliAdapter>> {
    match kind {
        HarnessKind::Codex => Some(crate::codex::attach(native_id)),
        _ => None,
    }
}

/// The port that a TUI's server listens on by now, from the line of its stderr that says so.
pub fn tui_server_port(kind: HarnessKind, line: &str) -> Option<u16> {
    match kind {
        HarnessKind::Codex => codex::server_port(line),
        _ => None,
    }
}
