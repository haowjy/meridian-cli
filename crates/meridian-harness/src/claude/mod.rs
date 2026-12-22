mod machine;
mod wire;

pub use machine::{Ignored, Machine};

use std::collections::BTreeMap;
use std::ffi::OsString;

use crate::{
    Capabilities, Connection, FileToWrite, LaunchRequest, NativeSession, PermissionMode,
    PromptCache, Recipe,
};

pub const NAME: &str = "claude";

pub fn describe() -> Capabilities {
    Capabilities {
        resume: true,
        fork: true,
        mid_turn_message: true,
        interrupt: true,
        asks: true,
        draft: false,
        attach_tui: false,
        sandbox: true,
        account: true,
    }
}

pub fn plan_launch(request: &LaunchRequest) -> Recipe {
    let mut argv: Vec<OsString> = [
        NAME,
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]
    .map(OsString::from)
    .to_vec();
    if request.permission_prompt_stdio {
        flag(&mut argv, "--permission-prompt-tool", "stdio".into());
    }
    if request.include_partial_messages {
        argv.push("--include-partial-messages".into());
    }
    if let Some(model) = &request.model {
        flag(&mut argv, "--model", model.into());
    }
    if let Some(effort) = &request.effort {
        flag(&mut argv, "--effort", effort.into());
    }
    if let Some(agent) = &request.agent {
        // A main-thread agent's prompt replaces Claude's default system prompt, and an
        // empty one restores it, so the stub's prompt is a fixed non-empty line.
        let stub = serde_json::json!({ agent: {
            "description": "Meridian agent profile",
            "prompt": "Follow the agent profile in the appended system prompt.",
        }});
        flag(&mut argv, "--agent", agent.into());
        flag(&mut argv, "--agents", stub.to_string().into());
    }
    match &request.session {
        NativeSession::New { id: Some(id) } => flag(&mut argv, "--session-id", id.into()),
        NativeSession::New { id: None } => {}
        NativeSession::Resume { id, fork } => {
            flag(&mut argv, "--resume", id.into());
            if *fork {
                argv.push("--fork-session".into());
            }
        }
    }
    if let Some(path) = &request.replace_system_prompt_file {
        flag(&mut argv, "--system-prompt-file", path.into());
        // By default `--resume` replays the prompt recorded on the session's first request
        // and silently ignores this file.
        flag(&mut argv, "--system-prompt-snapshot", "off".into());
    }
    if let Some(path) = &request.system_prompt_file {
        flag(&mut argv, "--append-system-prompt-file", path.into());
    }
    let mut files = Vec::new();
    if let Some(dir) = &request.lockdown_dir {
        let path = dir.join("claude-settings.json");
        files.push(FileToWrite {
            path: path.clone(),
            contents: r#"{"disableAllHooks":true,"enabledPlugins":{}}"#.into(),
        });
        let mcp = dir.join("claude-mcp.json");
        files.push(FileToWrite {
            path: mcp.clone(),
            contents: r#"{"mcpServers":{}}"#.into(),
        });
        flag(&mut argv, "--tools", "".into());
        flag(&mut argv, "--permission-mode", "dontAsk".into());
        flag(&mut argv, "--setting-sources", "".into());
        flag(&mut argv, "--mcp-config", mcp.into());
        argv.extend([
            "--strict-mcp-config".into(),
            "--disable-slash-commands".into(),
        ]);
        flag(&mut argv, "--settings", path.into());
    } else {
        if let Some(sources) = &request.setting_sources {
            flag(&mut argv, "--setting-sources", sources.into());
        }
        if let Some(path) = &request.mcp_config {
            flag(&mut argv, "--mcp-config", path.into());
        }
        if request.strict_mcp_config {
            argv.push("--strict-mcp-config".into());
        }
        flag(
            &mut argv,
            "--permission-mode",
            permission_mode(request.permission_mode).into(),
        );
        if let Some(tools) = &request.tools {
            flag(&mut argv, "--tools", tools.join(",").into());
        }
        if !request.allowed_tools.is_empty() {
            flag(
                &mut argv,
                "--allowedTools",
                request.allowed_tools.join(",").into(),
            );
        }
        if !request.disallowed_tools.is_empty() {
            flag(
                &mut argv,
                "--disallowedTools",
                request.disallowed_tools.join(",").into(),
            );
        }
        // Claude keeps only the last --settings.
        if let Some(path) = &request.settings_file {
            flag(&mut argv, "--settings", path.into());
        }
    }

    let mut env = BTreeMap::new();
    let cache_ttl_secs = match request.prompt_cache {
        PromptCache::HarnessDefault => None,
        PromptCache::FiveMinutes => {
            env.insert("CLAUDE_CODE_PROMPT_CACHE_TTL".into(), "5m".into());
            Some(300)
        }
        PromptCache::OneHour => {
            env.insert("CLAUDE_CODE_PROMPT_CACHE_TTL".into(), "1h".into());
            Some(3600)
        }
    };
    if let Some(pct) = request.autocompact_pct {
        env.insert(
            "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE".into(),
            pct.to_string().into(),
        );
    }
    if let Some(dir) = &request.account_dir {
        env.insert("CLAUDE_CONFIG_DIR".into(), dir.into());
    }

    Recipe {
        argv,
        cwd: request.cwd.clone(),
        env,
        // Claude refuses to start as a child of a Claude Code session that set it.
        env_remove: vec!["CLAUDECODE".into()],
        files,
        connection: Connection::Stdio,
        cache_ttl_secs,
    }
}

fn flag(argv: &mut Vec<OsString>, name: &str, value: OsString) {
    argv.push(name.into());
    argv.push(value);
}

fn permission_mode(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "default",
        PermissionMode::AcceptEdits => "acceptEdits",
        PermissionMode::Plan => "plan",
        PermissionMode::Auto => "auto",
        PermissionMode::DontAsk => "dontAsk",
        PermissionMode::BypassPermissions => "bypassPermissions",
    }
}
