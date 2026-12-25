mod machine;
pub mod wire;

pub use machine::{Ignored, Machine};

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::{Capabilities, Connection, Recipe};

pub const NAME: &str = "codex";

/// Stdio MCP server the thread is given on top of the user's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexMcpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

/// Process launch specification for `codex app-server --stdio`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexLaunchRequest {
    pub program: OsString,
    pub cwd: PathBuf,
    pub log_dir: Option<PathBuf>,
    /// Overrides the user's `config.toml` with [`LOCKDOWN_CONFIG`]. Set
    /// [`CodexSessionConfig::lockdown`] too: each half closes what the other can't reach.
    pub lockdown: bool,
    pub env: BTreeMap<String, OsString>,
    pub env_remove: Vec<String>,
}

impl Default for CodexLaunchRequest {
    fn default() -> Self {
        Self {
            program: OsString::from("codex"),
            cwd: PathBuf::new(),
            log_dir: None,
            lockdown: false,
            env: BTreeMap::new(),
            env_remove: Vec::new(),
        }
    }
}

/// Session-level configuration fed to [`Machine::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexSessionConfig {
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub base_instructions: Option<String>,
    pub resume_thread_id: Option<String>,
    /// Servers whose tool calls are accepted; a call to any other is declined.
    pub mcp_servers: Vec<CodexMcpServer>,
    /// Holds the thread read-only with no local environment, sends approvals here (where they
    /// are declined), and switches off every MCP server outside `mcp_servers`.
    /// Off, the thread runs with the user's own Codex settings.
    pub lockdown: bool,
    pub client_name: String,
    pub client_version: String,
}

impl Default for CodexSessionConfig {
    fn default() -> Self {
        Self {
            cwd: PathBuf::new(),
            model: None,
            effort: None,
            base_instructions: None,
            resume_thread_id: None,
            mcp_servers: Vec::new(),
            lockdown: false,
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
        sandbox: true,
        account: true,
    }
}

/// Settings that override the user's `config.toml` under lockdown.
const LOCKDOWN_CONFIG: &[&str] = &[
    // Approvals reach the client instead of Codex's own reviewer.
    "sandbox_mode=\"read-only\"",
    "approval_policy=\"on-request\"",
    "approvals_reviewer=\"user\"",
    // Built-in tools. `web_search` is the setting; `tools.web_search=false` leaves it on, and
    // the apps carry a second search tool.
    "features.shell_tool=false",
    "features.unified_exec=false",
    "features.view_image=false",
    "features.image_generation=false",
    "features.goals=false",
    "features.sleep_tool=false",
    "features.tool_suggest=false",
    "agents.max_depth=0",
    "tools.update_plan.enabled=false",
    "tools.experimental_request_user_input.enabled=false",
    "web_search=\"disabled\"",
    // The user's extensions: a trusted hook can approve a request before the client sees it.
    "features.plugins=false",
    "features.apps=false",
    "features.hooks=false",
    "notify=[]",
    // The user's instructions. The permissions block lists their approved command prefixes.
    "features.memories=false",
    "skills.include_instructions=false",
    "include_permissions_instructions=false",
    "developer_instructions=\"\"",
    "project_doc_max_bytes=0",
];

/// Plans a `codex app-server --stdio` launch, with the lockdown flags when asked for.
pub fn plan_launch(req: &CodexLaunchRequest) -> Recipe {
    let mut argv = vec![
        if req.program.is_empty() {
            OsString::from("codex")
        } else {
            req.program.clone()
        },
        OsString::from("app-server"),
        OsString::from("--stdio"),
    ];

    if let Some(log_dir) = &req.log_dir {
        argv.push(OsString::from("--log-dir"));
        argv.push(log_dir.as_os_str().to_os_string());
    }

    if req.lockdown {
        for flag in LOCKDOWN_CONFIG {
            argv.push(OsString::from("-c"));
            argv.push(OsString::from(flag));
        }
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
