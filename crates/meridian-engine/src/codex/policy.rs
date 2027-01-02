//! A [`Policy`] as settings of Codex's app-server, and in the requests that open a conversation there ([`add_to`]). What a
//! person's own arguments say of that goes there too, in the place of ours.

use crate::policy::{Approval, HOOK_LIMIT_SECS, Policy, PolicyHook};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Where Codex says that a hook is which it was given as an argument.
const HOOK_KEY: &str = "/<session-flags>/config.toml:pre_tool_use:0:0";
/// The name that the hook is told for a command in a shell.
const SHELL: &str = "Bash";
/// Our own name for the permissions of an agent that asks.
const PERMISSIONS: &str = "meridian";

/// The tools that a setting takes away. `web_search` and `image_generation` run at the provider, where no hook sees them. Of the others
/// the model then doesn't hear.
const SWITCHES: [(&str, &[(&str, &str)]); 6] = [
    ("web_search", &[("web_search", "\"disabled\"")]),
    (
        "image_generation",
        &[("features.image_generation", "false")],
    ),
    ("view_image", &[("features.view_image", "false")]),
    ("update_plan", &[("tools.update_plan.enabled", "false")]),
    (
        "request_user_input",
        &[("tools.experimental_request_user_input.enabled", "false")],
    ),
    // Without the second Codex goes back to an older set of these tools.
    (
        "spawn_agent",
        &[
            ("features.multi_agent_v2", "false"),
            ("agents.max_depth", "0"),
        ],
    ),
];

/// `-c` and a setting, in turns.
pub(crate) fn args(policy: &Policy, hook: Option<&PolicyHook>, cwd: &Path) -> Vec<String> {
    let mut args = Vec::new();
    let mut set = |name: &str, value: &str| {
        args.extend(["-c".to_owned(), format!("{name}={value}")]);
    };
    match policy.approval.map(reviewer) {
        None => {}
        Some(None) => {
            set("approval_policy", "\"never\"");
            set("sandbox_mode", "\"danger-full-access\"");
        }
        Some(Some(reviewer)) => {
            set("approval_policy", "\"on-request\"");
            set("approvals_reviewer", &toml(&json!(reviewer)));
            // Not `sandbox_mode`, which knows nothing that would let an agent commit in a main checkout.
            set("default_permissions", &toml(&json!(PERMISSIONS)));
            let name = format!("permissions.{PERMISSIONS}");
            set(&name, &toml(&permissions(policy, cwd)));
        }
    }
    if let Some(effort) = &policy.effort {
        set("model_reasoning_effort", &toml(&json!(effort)));
    }
    if let Some(tokens) = policy.compact_tokens {
        set("model_auto_compact_token_limit", &tokens.to_string());
    }
    if let Some(percent) = policy.compact_percent {
        let name = "model_post_turn_compact_threshold_percent";
        set(name, &percent.to_string());
    }
    for (tool, settings) in SWITCHES {
        if policy.whole_tools().any(|it| it == tool) {
            settings.iter().for_each(|(name, value)| set(name, value));
        }
    }
    if let Some((definition, hash)) = policy_hook(policy, hook) {
        set("hooks.PreToolUse", &toml(&definition));
        let state = json!({ HOOK_KEY: { "trusted_hash": hash } });
        set("hooks.state", &toml(&state));
    }
    args
}

/// For a request that opens a conversation. **One that is resumed or copied has the permissions and the effort that were saved with it**, whatever
/// the server's arguments say: an agent could wake an open one and get around its own.
pub(crate) fn add_to(params: &mut Value, policy: &Policy) {
    if let Some(reviewer) = policy.approval.map(reviewer) {
        let asks = if reviewer.is_some() {
            "on-request"
        } else {
            "never"
        };
        params["approvalPolicy"] = json!(asks);
        params["approvalsReviewer"] = json!(reviewer.unwrap_or("user"));
        // Codex takes one of the two only.
        let (sandbox, permissions) = match reviewer {
            None => (json!("danger-full-access"), Value::Null),
            Some(_) => (Value::Null, json!(PERMISSIONS)),
        };
        params["sandbox"] = sandbox;
        params["permissions"] = permissions;
    }
    for (name, value) in &policy.own_permissions {
        match (&mut params[name], value) {
            // The TUI sends settings of its person's that way too.
            (Value::Object(there), Value::Object(own)) => there.extend(own.clone()),
            (there, own) => *there = own.clone(),
        }
    }
    if let Some(effort) = &policy.effort {
        params["config"]["model_reasoning_effort"] = json!(effort);
    }
}

fn reviewer(approval: Approval) -> Option<&'static str> {
    match approval {
        Approval::Open => None,
        Approval::Auto => Some("auto_review"),
        Approval::Confirm => Some("user"),
    }
}

/// Codex's own sandbox around the directory that it starts in and temporary ones, with the network and with what the agent
/// works in besides. **Without the network it could reach no socket**, so it could neither spawn nor send a message.
///
/// Codex closes each `.git` unless a rule opens it, and a linked worktree's own part of it once more. The rules
/// have whole paths, since one below `:workspace_roots` fails where `.git` is a file.
fn permissions(policy: &Policy, cwd: &Path) -> Value {
    let mut rules = Map::new();
    let mut rule = |path: &Path, access: &str| {
        rules.insert(path.to_string_lossy().into_owned(), json!(access));
    };
    rule(cwd, "write");
    for folder in &policy.folders {
        rule(folder, "write");
    }
    for repository in &policy.repositories {
        rule(repository, "write");
    }
    for closed in policy.closed() {
        rule(&closed, "read");
    }
    json!({
        "extends": ":workspace",
        "filesystem": rules,
        "network": { "enabled": true },
    })
}

/// The hook as the settings have it, and the hash by which Codex trusts it. It leaves out a hook that it doesn't trust, without
/// a word ([`check`]).
fn policy_hook(policy: &Policy, hook: Option<&PolicyHook>) -> Option<(Value, String)> {
    let hook = hook.filter(|_| needs_hook(policy))?;
    let matcher = match by_hook(policy).next() {
        Some(_) => "*",
        None => SHELL,
    };
    let command = hook.refusing_command("codex");
    let mut handler = json!({ "type": "command", "command": command, "timeout": HOOK_LIMIT_SECS });
    let definition = json!([{ "matcher": matcher, "hooks": [handler] }]);
    handler["async"] = json!(false);
    // As Codex writes it down for itself: compact JSON with keys sorted, even when `serde_json/preserve_order` is on.
    let mut identity = json!({
        "event_name": "pre_tool_use",
        "hooks": [handler],
        "matcher": matcher,
    });
    identity.sort_all_objects();
    let digest = Sha256::digest(identity.to_string());
    let digest: String = digest.iter().map(|it| format!("{it:02x}")).collect();
    Some((definition, format!("sha256:{digest}")))
}

pub(crate) fn needs_hook(policy: &Policy) -> bool {
    !policy.denied_commands.is_empty() || by_hook(policy).next().is_some()
}

/// The tools that only the hook can refuse. Codex tells it every tool of its own by the name.
fn by_hook(policy: &Policy) -> impl Iterator<Item = &str> {
    let whole = policy.whole_tools();
    whole.filter(|it| SWITCHES.iter().all(|(tool, _)| tool != it))
}

/// The question whether Codex runs our hook in this directory, by its method. None where there is no hook of ours.
pub(crate) const LIST: &str = "hooks/list";

pub(crate) fn list_params(cwd: &Value) -> Value {
    match cwd {
        Value::Null => json!({}),
        cwd => json!({ "cwds": [cwd] }),
    }
}

/// Whether its answer has our hook once, as one that runs. **Codex starts without a word when it doesn't**, and then nothing is
/// refused: a later version may hash it in another way, and an argument of the person's may turn hooks off.
pub(crate) fn check(
    policy: &Policy,
    hook: Option<&PolicyHook>,
    answer: &Value,
) -> Result<(), String> {
    let Some((_, hash)) = policy_hook(policy, hook) else {
        return Ok(());
    };
    let directories = answer["data"].as_array().into_iter().flatten();
    let hooks = directories
        .filter_map(|it| it["hooks"].as_array())
        .flatten();
    let runs = hooks.filter(|it| {
        it["source"] == "sessionFlags"
            && it["eventName"] == "preToolUse"
            && it["trustStatus"] == "trusted"
            && it["enabled"] == true
            && it["currentHash"] == *hash
    });
    match runs.count() {
        1 => Ok(()),
        count => Err(format!(
            "Codex would let this agent do what its profile denies: of Meridian's hook that refuses it, it runs {count} and not 1. \
             An argument may turn hooks off, or this version of Codex is too new for this Meridian"
        )),
    }
}

/// JSON's strings, numbers and lists are TOML's too.
fn toml(value: &Value) -> String {
    match value {
        Value::Object(all) => {
            let all = all.iter();
            let all = all.map(|(name, value)| format!("{}={}", json!(name), toml(value)));
            format!("{{{}}}", all.collect::<Vec<_>>().join(","))
        }
        Value::Array(all) => {
            let all: Vec<_> = all.iter().map(toml).collect();
            format!("[{}]", all.join(","))
        }
        other => other.to_string(),
    }
}
