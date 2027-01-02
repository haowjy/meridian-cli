//! Claude's TUI, and the hooks that tell Meridian where it is.

use super::{CHAT, Instructions, Plugin, Tui, TuiRequest, utf8};
use crate::claude::{Claude, NOT_THE_FIRST, be_an_agent, policy as claude_policy};
use serde_json::{Map, Value, json};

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

    fn split_permissions(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        let mut other = Vec::new();
        let mut perms = Vec::new();
        let mut args = passed.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                other.push(arg.clone());
                other.extend(args.cloned());
                break;
            }
            let (name, has_value) = match arg.split_once('=') {
                Some((name, _)) => (name, true),
                None => (arg.as_str(), false),
            };
            match name {
                "--permission-mode" => {
                    perms.push(arg.clone());
                    if !has_value && let Some(next) = args.next() {
                        perms.push(next.clone());
                    }
                }
                "--dangerously-skip-permissions" => perms.push(arg.clone()),
                _ => other.push(arg.clone()),
            }
        }
        (other, perms)
    }

    fn own_permissions(&self, passed: &[String]) -> Option<Map<String, Value>> {
        (!self.split_permissions(passed).1.is_empty()).then(Map::new)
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

    fn saves_late(&self) -> bool {
        true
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
        policy,
        policy_hook,
        passed,
        ..
    } = *request;
    let native_id = native_id.ok_or("Claude needs an ID for its session")?;
    if claude_policy::needs_hook(policy) && policy_hook.is_none() {
        return Err("nothing would hold this Claude to what its agent may do");
    }
    let is_settings = |arg: &String| arg == "--settings" || arg.starts_with("--settings=");
    if passed.iter().any(is_settings) {
        return Err(
            "Claude takes one --settings, and Meridian's hooks are in it. Put yours in \
             .claude/settings.local.json",
        );
    }
    let server = json!({ "command": meridian, "args": ["mcp"] });
    let servers = json!({ "mcpServers": { "meridian": server } }).to_string();
    let mut settings = hooks(meridian);
    claude_policy::merge(&mut settings, claude_policy::settings(policy, policy_hook));
    let settings = settings.to_string();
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
    let args = args.map(str::to_owned).chain(claude_policy::args(policy));
    let agent = request.agent.map(be_an_agent);
    let args = args.chain(agent.into_iter().flatten());
    Ok(args.chain(passed.iter().cloned()).collect())
}
