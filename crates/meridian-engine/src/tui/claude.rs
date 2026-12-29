//! Claude's TUI, and the hooks that tell Meridian where it is.

use super::{CHAT, Instructions, Plugin, Sessions, Tui, TuiRequest, utf8};
use crate::claude::{CONFIG_VARIABLE, Claude, NOT_THE_FIRST};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const FILES: [(&str, &str); 4] = [
    (
        ".claude-plugin/plugin.json",
        include_str!("../../clients/claude/plugin.json"),
    ),
    (
        "hooks/hooks.json",
        include_str!("../../clients/claude/hooks.json"),
    ),
    (
        "hooks/register.ts",
        include_str!("../../clients/claude/register.ts"),
    ),
    ("hooks/chat.ts", CHAT),
];

impl Tui for Claude {
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str> {
        args(request)
    }

    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::ByOption("--append-system-prompt-file"))
    }

    fn plugin(&self) -> Option<Plugin> {
        Some(Plugin {
            files: &FILES,
            program: "hooks/program.ts",
        })
    }

    fn has_hook(&self) -> bool {
        true
    }

    fn takes_new_session_id(&self) -> bool {
        true
    }

    fn sessions(&self, home: &Path, set: &dyn Fn(&str) -> Option<PathBuf>) -> Option<Sessions> {
        let config = set(CONFIG_VARIABLE).unwrap_or_else(|| home.join(".claude"));
        Some(Sessions {
            directory: config.join("projects"),
            by_project: true,
            is_of: |name, native_id| name.strip_suffix(".jsonl") == Some(native_id),
        })
    }
}

/// The hooks that tell Meridian which conversation is on the screen, and which one a call of its tool
/// comes from. Claude starts them itself, without a shell, so each is a child of the TUI's own process.
/// The MCP server can't tell by itself: its environment names the first conversation for good.
fn hooks(meridian: &str) -> Value {
    let hook = |event: &str| {
        json!([{
            "type": "command",
            "command": meridian,
            "args": ["hook", "claude", event],
            "timeout": 30,
        }])
    };
    json!({ "hooks": {
        "SessionStart": [{ "hooks": hook("session-start") }],
        "PreToolUse": [{
            "matcher": "mcp__meridian__meridian",
            "hooks": hook("pre-tool-use"),
        }],
    }})
}

fn args(request: &TuiRequest) -> Result<Vec<String>, &'static str> {
    let TuiRequest {
        native_id,
        model,
        meridian,
        plugin,
        instructions_changed,
        passed,
        ..
    } = *request;
    let native_id = native_id.ok_or("Claude needs an ID for its session")?;
    let is_settings = |arg: &String| arg == "--settings" || arg.starts_with("--settings=");
    if passed.iter().any(is_settings) {
        return Err(
            "Claude takes one --settings, and Meridian's hooks are in it. Put yours in \
             .claude/settings.local.json",
        );
    }
    let server = json!({ "command": meridian, "args": ["mcp"] });
    let servers = json!({ "mcpServers": { "meridian": server } }).to_string();
    let settings = hooks(meridian).to_string();
    let session = if request.is_resume {
        "--resume"
    } else {
        "--session-id"
    };
    let plugin = plugin.map(utf8).transpose()?;
    let model = model.into_iter().flat_map(|model| ["--model", model]);
    // The first takes every argument up to the next option.
    let ours = ["--mcp-config", &servers, "--settings", &settings];
    let plugin = plugin.into_iter().flat_map(|it| ["--plugin-dir", it]);
    let args = ours.into_iter().chain(plugin);
    let changed = instructions_changed.then_some(NOT_THE_FIRST);
    let args = args.chain([session, native_id]).chain(model);
    let args = args.chain(changed.into_iter().flatten());
    let args = args.map(str::to_owned);
    Ok(args.chain(passed.iter().cloned()).collect())
}
