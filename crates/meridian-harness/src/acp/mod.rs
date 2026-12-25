mod machine;
pub mod wire;

pub use machine::{Ignored, Machine};
pub use wire::{
    ConfigOption, PermissionOption, PermissionToolCall, SessionCreatedResult, is_mcp_tool_allowed,
    parse_session_created_result,
};

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use serde::Serialize;

use crate::{Capabilities, Connection, Recipe};

pub const NAME: &str = "acp";

/// Delimiter separating prepended system instructions from a process's first user turn
/// on generic ACP CLIs without a native system-prompt channel.
pub const INSTRUCTIONS_END: &str = "<!-- meridian:instructions-end -->";

/// Environment variable entry matching ACP v1 `session/new.mcpServers[].env`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpEnvVar {
    pub name: String,
    pub value: String,
}

/// Stdio MCP server definition matching ACP v1 `session/new.mcpServers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpMcpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<AcpEnvVar>,
}

/// Process launch specification for any ACP v1 stdio CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpLaunchRequest {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, OsString>,
    pub env_remove: Vec<String>,
}

/// Session-level configuration fed to [`Machine::new`].
#[derive(Debug, Clone, PartialEq)]
pub struct AcpSessionConfig {
    pub cwd: PathBuf,
    pub mcp_servers: Vec<AcpMcpServer>,
    pub allowed_mcp_servers: Vec<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub resume_session_id: Option<String>,
    /// Vendor-specific `_meta` object attached to `session/new` and `session/load` params
    /// (ignored when `None` or `Value::Null`).
    pub session_meta: Option<serde_json::Value>,
    /// Fallback system prompt for CLIs without a system-prompt channel, prepended to the first
    /// turn this process runs. Resumed sessions get it too: the prompt may have changed since.
    pub initial_system_prompt: Option<String>,
    pub client_name: String,
    pub client_version: String,
}

impl Default for AcpSessionConfig {
    fn default() -> Self {
        Self {
            cwd: PathBuf::new(),
            mcp_servers: Vec::new(),
            allowed_mcp_servers: Vec::new(),
            model: None,
            effort: None,
            resume_session_id: None,
            session_meta: None,
            initial_system_prompt: None,
            client_name: "meridian-harness".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

pub fn describe() -> Capabilities {
    Capabilities {
        resume: true,
        fork: false,
        mid_turn_message: false,
        interrupt: true,
        asks: false,
        draft: false,
        attach_tui: false,
        sandbox: false,
        account: false,
    }
}

/// Plans an ACP v1 stdio launch. Never emits `--dangerously-skip-permissions`
/// and never writes or modifies user global settings.
pub fn plan_launch(req: &AcpLaunchRequest) -> Recipe {
    let mut argv = Vec::with_capacity(1 + req.args.len());
    argv.push(req.program.clone());
    for arg in &req.args {
        if arg.to_str() == Some("--dangerously-skip-permissions") {
            continue;
        }
        argv.push(arg.clone());
    }
    Recipe {
        argv,
        cwd: req.cwd.clone(),
        env: req.env.clone(),
        env_remove: req.env_remove.clone(),
        files: Vec::new(),
        connection: Connection::Stdio,
        cache_ttl_secs: None,
    }
}
