//! A [`Policy`] as Claude's own arguments, headless and in a TUI.

use crate::policy::{Approval, HOOK_LIMIT_SECS, Policy, PolicyHook};
use serde_json::{Value, json};

/// The tools that run a command in a shell, each with it as `command`.
const SHELLS: &str = "Bash|PowerShell|Monitor";
/// What `--autocompact` takes. Claude refuses to start with less.
const COMPACT_TOKENS: std::ops::RangeInclusive<u32> = 100_000..=1_000_000;
const COMPACT_PERCENT: &str = "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE";
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub(crate) fn args(policy: &Policy) -> Vec<String> {
    let mut args: Vec<String> = match policy.approval {
        None => Vec::new(),
        Some(Approval::Open) => vec!["--dangerously-skip-permissions".into()],
        Some(Approval::Auto) => vec!["--permission-mode".into(), "auto".into()],
        Some(Approval::Confirm) => vec!["--permission-mode".into(), "manual".into()],
    };
    let mut denied: Vec<_> = policy.denied_tools.iter().map(String::as_str).collect();
    if !policy.allow_native_subagents {
        denied.extend([
            "Agent(Explore)",
            "Agent(Plan)",
            "Agent(General-purpose)",
            "Agent(general-purpose)",
        ]);
    }
    if !denied.is_empty() {
        // In one argument, as it takes every one that follows for another tool. It holds in all modes.
        let denied = denied.join(",");
        args.push(format!("--disallowedTools={denied}"));
    }
    if let Some(effort) = policy.effort.as_deref().filter(|it| EFFORTS.contains(it)) {
        args.extend(["--effort".into(), effort.to_owned()]);
    }
    let tokens = policy.compact_tokens;
    if let Some(tokens) = tokens.filter(|it| COMPACT_TOKENS.contains(it)) {
        args.extend(["--autocompact".into(), tokens.to_string()]);
    }
    args
}

pub(crate) fn needs_hook(policy: &Policy) -> bool {
    !(policy.denied_commands.is_empty() && policy.asked_commands.is_empty())
}

/// What the hook prints to have the person asked, or Meridian for them. It holds with `--dangerously-skip-permissions` too.
pub(crate) fn question(why: &str) -> Value {
    json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "ask",
        "permissionDecisionReason": why,
    } })
}

/// Null where there is nothing. Claude counts only the last `--settings`, so this goes into whatever else is given ([`merge`]).
pub(crate) fn settings(policy: &Policy, hook: Option<&PolicyHook>) -> Value {
    let mut settings = Value::Null;
    if let Some(hook) = hook.filter(|_| needs_hook(policy)) {
        let command = hook.refusing_command("claude");
        let hook = json!([{ "type": "command", "command": command, "timeout": HOOK_LIMIT_SECS }]);
        let hooks = json!({ "PreToolUse": [{ "matcher": SHELLS, "hooks": hook }] });
        merge(&mut settings, json!({ "hooks": hooks }));
    }
    // Those for commands are for what another hook makes of one, and where hooks are turned off.
    let commands = |patterns: &[String]| -> Vec<_> {
        let rules = patterns.iter().map(|it| format!("Bash({it})"));
        rules.collect()
    };
    let asked = [&policy.asked_tools[..], &commands(&policy.asked_commands)].concat();
    for (list, rules) in [("deny", commands(&policy.denied_commands)), ("ask", asked)] {
        if !rules.is_empty() {
            merge(&mut settings, json!({ "permissions": { list: rules } }));
        }
    }
    if !policy.folders.is_empty() {
        let folders = json!({ "additionalDirectories": policy.folders });
        merge(&mut settings, json!({ "permissions": folders }));
    }
    if let Some(percent) = policy.compact_percent {
        let env = json!({ COMPACT_PERCENT: percent.to_string() });
        merge(&mut settings, json!({ "env": env }));
    }
    settings
}

/// Two lists of the same name become one, as Claude does with those of its files.
pub(crate) fn merge(into: &mut Value, more: Value) {
    match (into, more) {
        (_, Value::Null) => {}
        (Value::Object(into), Value::Object(more)) => {
            for (name, value) in more {
                merge(into.entry(name).or_insert(Value::Null), value);
            }
        }
        (Value::Array(into), Value::Array(more)) => into.extend(more),
        (into, more) => *into = more,
    }
}

pub(crate) fn leaves_open(policy: &Policy) -> Vec<String> {
    let tokens = policy.compact_tokens;
    let tokens = tokens.filter(|it| !COMPACT_TOKENS.contains(it));
    let tokens = tokens
        .map(|it| format!("the limit of {it} tokens, as it takes one from 100000 to 1000000 only"));
    let effort = policy.effort.as_deref().filter(|it| !EFFORTS.contains(it));
    let effort = effort.map(|it| {
        format!(
            "the effort `{it}`, as Claude takes only {}",
            EFFORTS.join(", ")
        )
    });
    tokens.into_iter().chain(effort).collect()
}
