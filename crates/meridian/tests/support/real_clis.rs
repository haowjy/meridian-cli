//! The five real CLIs with a scripted model, for a person with a home of their own: none needs a sign-in, or costs anything.

#![allow(dead_code, reason = "not every test needs all of it")]

use crate::scripted_model::Call;
use serde_json::{Value, json};

/// What the person has told Codex for good.
pub const OWN: &str = "Mine-of-old";

pub struct Cli {
    pub name: &'static str,
    pub model: Option<&'static str>,
    /// By which the agent runs a command.
    pub shell: fn(&str) -> Call,
    /// Of the person: each file below their home, with what it holds. The argument is where the model is.
    pub settings: fn(&str) -> Vec<(&'static str, String)>,
    /// With `~` for that home, and `URL` for where the model is.
    pub env: &'static [(&'static str, &'static str)],
}

pub const CLAUDE: Cli = Cli {
    name: "claude",
    model: Some("haiku"),
    shell: |command| ("Bash", json!({ "command": command, "description": "try" })),
    settings: |_| {
        // In auto mode it would ask a server that isn't there.
        let settings =
            json!({ "permissions": { "allow": ["Bash"], "defaultMode": "acceptEdits" } });
        vec![(".claude/settings.json", settings.to_string())]
    },
    env: &[
        ("ANTHROPIC_BASE_URL", "URL"),
        ("ANTHROPIC_API_KEY", "none"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("DISABLE_AUTOUPDATER", "1"),
    ],
};

pub const CODEX: Cli = Cli {
    name: "codex",
    model: None,
    shell: |command| {
        let arguments = json!({ "cmd": command, "yield_time_ms": 30_000 });
        ("exec_command", arguments)
    },
    settings: |url| {
        let config = format!(
            "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\nmodel = \"gpt-5.6-luna\"\n\
             model_provider = \"scripted\"\ndeveloper_instructions = \"{OWN}\"\n\
             check_for_update_on_startup = false\n\n[model_providers.scripted]\nname = \"scripted\"\n\
             base_url = \"{url}/v1\"\nwire_api = \"responses\"\nenv_key = \"SCRIPTED_KEY\"\n\
             [features]\nplugins = false\n"
        );
        vec![(".codex/config.toml", config)]
    },
    env: &[("SCRIPTED_KEY", "none")],
};

pub const AGY: Cli = Cli {
    name: "agy",
    model: Some("gemini-4-neon"),
    shell: |command| {
        let arguments = json!({
            "CommandLine": command, "WaitMsBeforeAsync": 10_000, "toolSummary": "try",
        });
        ("run_command", arguments)
    },
    settings: |_| {
        let settings = json!({ "modelProvider": "gemini", "toolPermission": "always-proceed" });
        let file = ".gemini/antigravity-cli/settings.json";
        vec![
            (file, settings.to_string()),
            (".gemini/GEMINI.md", "Rule-of-the-person".into()),
        ]
    },
    env: &[
        ("GEMINI_API_KEY", "none"),
        ("GOOGLE_GEMINI_BASE_URL", "URL"),
        ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
        // Low enough for a few long answers of a tool.
        ("AGY_CLI_AUTO_COMPACT_OVERRIDE", "40K"),
    ],
};

pub const OPENCODE: Cli = Cli {
    name: "opencode",
    model: Some("fake/m"),
    shell: |command| ("shell", json!({ "command": command, "description": "try" })),
    settings: |url| {
        let model = json!({
            "name": "m", "tool_call": true, "limit": { "context": 100_000, "output": 4_096 },
        });
        let provider: Value = json!({
            "npm": "@ai-sdk/openai-compatible", "models": { "m": model },
            "options": { "baseURL": format!("{url}/v1"), "apiKey": "none" },
        });
        let config = json!({
            "model": "fake/m", "autoupdate": false, "provider": { "fake": provider },
        });
        vec![(".config/opencode/opencode.json", config.to_string())]
    },
    env: &[],
};

pub const PI: Cli = Cli {
    name: "pi",
    model: Some("fake/m"),
    shell: |command| ("bash", json!({ "command": command })),
    settings: |url| {
        let provider = json!({
            "baseUrl": format!("{url}/v1"), "api": "openai-completions", "apiKey": "none",
            "models": [{ "id": "m" }],
        });
        let models = json!({ "providers": { "fake": provider } });
        let settings = json!({ "defaultProvider": "fake", "defaultModel": "m" });
        vec![
            (".pi/agent/models.json", models.to_string()),
            (".pi/agent/settings.json", settings.to_string()),
        ]
    },
    env: &[("PI_OFFLINE", "1"), ("PI_CODING_AGENT_DIR", "~/.pi/agent")],
};
