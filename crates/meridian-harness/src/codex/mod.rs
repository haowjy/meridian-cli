mod machine;
pub mod wire;

pub use machine::{Ignored, Machine};
pub use wire::is_mcp_server_allowed;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::PathBuf;

use crate::{Capabilities, Connection, Recipe};

pub const NAME: &str = "codex";

/// Stdio MCP server definition injected via `-c mcp_servers.<name>.*` flags.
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
    pub mcp_servers: Vec<CodexMcpServer>,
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
            mcp_servers: Vec::new(),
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
    pub allowed_mcp_servers: Vec<String>,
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
            allowed_mcp_servers: Vec::new(),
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

/// Plans a `codex app-server --stdio` launch with optional MCP server overrides
/// and read-only / no-shell lockdown flags.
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

    for server in &req.mcp_servers {
        let key = toml_key(&server.name);
        argv.push(OsString::from("-c"));
        argv.push(OsString::from(format!(
            "mcp_servers.{key}.command={}",
            toml_string(&server.command)
        )));
        argv.push(OsString::from("-c"));
        argv.push(OsString::from(format!(
            "mcp_servers.{key}.args={}",
            toml_string_array(&server.args)
        )));
    }

    if req.lockdown {
        for flag in [
            "sandbox_mode=\"read-only\"",
            "approval_policy=\"on-request\"",
            "features.shell_tool=false",
            "features.unified_exec=false",
            "tools.web_search=false",
            "features.plugins=false",
            "features.apps=false",
        ] {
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

fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_owned()
    } else {
        toml_string(key)
    }
}

fn toml_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7F}' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn toml_string_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&toml_string(item));
    }
    out.push(']');
    out
}
