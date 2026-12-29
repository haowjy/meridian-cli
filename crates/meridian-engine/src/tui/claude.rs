//! Claude's TUI, and the hooks that tell Meridian where it is.

use super::TuiRequest;
use crate::contract::text;
use serde_json::{Value, json};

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

/// The person's own arguments go after these.
pub(super) fn args(request: &TuiRequest) -> Result<Vec<String>, &'static str> {
    let TuiRequest {
        native_id,
        model,
        meridian,
        plugins,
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
    let plugin = plugins.join("claude");
    let plugin = plugin.to_str().map(str::to_owned);
    let plugin = plugin.ok_or("Meridian's home has a path that isn't UTF-8")?;
    let model = model.into_iter().flat_map(|model| ["--model", model]);
    // The first takes every argument up to the next option.
    let ours = [
        "--mcp-config",
        &servers,
        "--settings",
        &settings,
        "--plugin-dir",
        &plugin,
    ];
    let args = ours.into_iter().chain([session, native_id]).chain(model);
    let args = args.map(str::to_owned);
    Ok(args.chain(passed.iter().cloned()).collect())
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
