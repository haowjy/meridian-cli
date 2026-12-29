//! What Meridian needs of a CLI that a person drives in their terminal: how to open it, and what tells which
//! conversation is on its screen. Only [`is_session_saved`] does I/O.

mod claude;
mod codex;
mod pi;

pub use codex::{Conversations, TuiLink};

use crate::claude::{CONFIG_VARIABLE, Claude};
use crate::codex::Codex;
use crate::contract::{CliAdapter, Harness, HarnessKind, NESTED_VARIABLE, text};
use crate::fake::Fake;
use crate::pi::Pi;
use serde_json::Value;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

/// Whether a CLI with this program's environment can resume the session. Claude and Pi save one only once it has
/// a message, and until then its ID is free to begin one with.
pub fn is_session_saved(kind: HarnessKind, native_id: &str) -> io::Result<bool> {
    let set = |name: &str| std::env::var_os(name).filter(|it| !it.is_empty());
    let home = || std::env::home_dir().unwrap_or_default();
    // Which of the directories it is in follows from where the session works, by rules of the CLI's own.
    match kind {
        HarnessKind::Claude => {
            let config = set(CONFIG_VARIABLE).map(PathBuf::from);
            let config = config.unwrap_or_else(|| home().join(".claude"));
            let transcript = format!("{native_id}.jsonl");
            any_in(&config.join("projects"), |project| {
                Ok(project.join(&transcript).exists())
            })
        }
        // One that Pi's settings put elsewhere isn't found, and Pi then opens it all the same: it knows it by its ID.
        HarnessKind::Pi => {
            let is_it = |path: &Path| {
                let name = path.file_name().and_then(OsStr::to_str);
                name.is_some_and(|it| pi::is_transcript(it, native_id))
            };
            if let Some(sessions) = set("PI_CODING_AGENT_SESSION_DIR") {
                return any_in(sessions.as_ref(), |file| Ok(is_it(file)));
            }
            let config = set("PI_CODING_AGENT_DIR").map(PathBuf::from);
            let config = config.unwrap_or_else(|| home().join(".pi").join("agent"));
            any_in(&config.join("sessions"), |project| {
                Ok(project.is_dir() && any_in(project, |file| Ok(is_it(file)))?)
            })
        }
        _ => Ok(true),
    }
}

/// Nothing is in a directory that isn't there.
fn any_in(directory: &Path, is_it: impl Fn(&Path) -> io::Result<bool>) -> io::Result<bool> {
    let entries = match std::fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        entries => entries?,
    };
    for entry in entries {
        if is_it(&entry?.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a new session of the CLI's TUI gets its ID from the host. The others name it themselves: Codex's server
/// does, and Pi warns of an ID that it doesn't know.
pub fn takes_new_session_id(kind: HarnessKind) -> bool {
    matches!(kind, HarnessKind::Claude | HarnessKind::Fake)
}

/// What Meridian's hook in a TUI is told, by Claude itself or by Meridian's extension in Pi.
pub struct TuiHook {
    pub session_id: String,
    /// The conversation is now on the screen.
    pub shown: bool,
    /// The call of Meridian's tool that the conversation is about to make.
    pub tool_use_id: Option<String>,
}

/// `None` for an event or a payload that isn't known.
pub fn read_tui_hook(event: &str, payload: &Value) -> Option<TuiHook> {
    let session_id = text(payload, "/session_id").filter(|id| !id.is_empty())?;
    let (shown, tool_use_id) = match event {
        "session-start" => (true, None),
        "pre-tool-use" => (false, Some(text(payload, "/tool_use_id")?.to_owned())),
        _ => return None,
    };
    Some(TuiHook {
        session_id: session_id.to_owned(),
        shown,
        tool_use_id,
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
    /// The session to go on with, or to begin. None where the CLI names a new one itself.
    pub native_id: Option<&'a str>,
    pub is_resume: bool,
    pub model: Option<&'a str>,
    /// The program that its hooks and its MCP server run.
    pub meridian: &'a str,
    /// Meridian's plugins, each in the directory with its CLI's name.
    pub plugins: &'a Path,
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
        HarnessKind::Pi => (Pi.name(), pi::args(request)?),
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

/// An adapter for a conversation that a person has open in a TUI. For [`crate::core::Engine::attached`].
pub(crate) fn attach_to_tui(kind: HarnessKind, native_id: &str) -> Option<Box<dyn CliAdapter>> {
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
