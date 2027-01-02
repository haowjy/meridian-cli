//! A [`Policy`] as Antigravity's own arguments, settings and hook, headless and in a TUI.

use crate::policy::{Approval, HOOK_LIMIT_SECS, Policy, PolicyHook, undecided};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

/// Headless too, `auto` puts a command into a sandbox of its own, and a model decides on each that is to leave that. What it refuses
/// ends the turn.
pub(crate) fn args(policy: &Policy) -> Vec<String> {
    let mut args: Vec<String> = match policy.approval {
        Some(Approval::Open) => vec!["--dangerously-skip-permissions".into()],
        Some(Approval::Auto) => vec!["--mode".into(), "auto".into()],
        // Only a setting says it ([`add_settings`]).
        Some(Approval::Confirm) | None => Vec::new(),
    };
    if let Some(effort) = &policy.effort {
        args.extend(["--effort".into(), effort.clone()]);
    }
    args
}

pub(crate) fn needs_settings(policy: &Policy) -> bool {
    policy.asks() || denied(policy).next().is_some()
}

/// What its own rules can deny. They have a command as its beginning, without a pattern, and hold for what another hook makes of it too.
fn denied(policy: &Policy) -> impl Iterator<Item = String> {
    let commands = policy.denied_commands.iter();
    let beginnings = commands.filter_map(|it| it.strip_suffix(" *"));
    let beginnings = beginnings.filter(|it| !it.contains('*'));
    let commands = beginnings.map(|it| format!("command({it})"));
    policy.scoped_tools().map(str::to_owned).chain(commands)
}

/// `saved` is what the person's own file of settings has. A list that a launch gives takes the place of theirs, so theirs is in ours.
/// An error is for the person: something in `settings` isn't what `agy` takes there.
pub(crate) fn add_settings(
    settings: &mut Map<String, Value>,
    saved: &Value,
    policy: &Policy,
) -> Result<(), String> {
    if policy.asks() {
        // `always-proceed` runs everything whatever the mode says. The one that also asks about reading may stay.
        let is_stricter = saved["toolPermission"] == "strict";
        let asks = if is_stricter {
            "strict"
        } else {
            "request-review"
        };
        settings.insert("toolPermission".into(), json!(asks));
        for folder in policy.folders.iter().chain(&policy.repositories) {
            for tool in ["read_file", "write_file"] {
                let rule = format!("{tool}({})", folder.display());
                add_rule(settings, saved, "allow", rule)?;
            }
        }
        for closed in policy.closed() {
            let rule = format!("write_file({})", closed.display());
            add_rule(settings, saved, "deny", rule)?;
        }
    }
    if policy.approval == Some(Approval::Confirm) {
        // Its default is `auto`.
        settings.insert("agentMode".into(), json!(""));
    }
    for rule in denied(policy) {
        add_rule(settings, saved, "deny", rule)?;
    }
    Ok(())
}

/// Into the list with this name, which begins as the saved one.
pub(crate) fn add_rule(
    settings: &mut Map<String, Value>,
    saved: &Value,
    list: &str,
    rule: String,
) -> Result<(), String> {
    let permissions = settings.entry("permissions").or_insert_with(|| json!({}));
    let permissions = permissions.as_object_mut();
    let permissions = permissions.ok_or("the `permissions` in --settings are no object")?;
    let rules = permissions
        .entry(list)
        .or_insert_with(|| match &saved["permissions"][list] {
            Value::Array(saved) => json!(saved),
            _ => json!([]),
        });
    let rules = rules.as_array_mut();
    let rules = rules.ok_or_else(|| format!("`permissions.{list}` in --settings is no list"))?;
    let rule = Value::from(rule);
    if !rules.contains(&rule) {
        rules.push(rule);
    }
    Ok(())
}

pub(crate) fn needs_hook(policy: &Policy) -> bool {
    !policy.denied_commands.is_empty() || policy.whole_tools().next().is_some()
}

/// What `PreToolUse` in a file of hooks has. `permissions.deny` alone holds neither most of the tools nor what the person's hooks rewrite.
pub(crate) fn hook(policy: &Policy, hook: Option<&PolicyHook>) -> Option<Value> {
    let hook = hook.filter(|_| needs_hook(policy))?;
    let command = guarded(&hook.command("agy"), cfg!(windows));
    let run = json!([{ "type": "command", "command": command, "timeout": HOOK_LIMIT_SECS }]);
    Some(json!([{ "matcher": "*", "hooks": run }]))
}

/// `agy` lets a call run whose hook fails, so what follows `||` refuses it.
///
/// **It decides nothing without our marker**: a conversation remembers the directory with this hook for good, also when the person goes
/// on with it in `agy` alone, where Meridian may be gone.
fn guarded(command: &str, for_cmd: bool) -> String {
    let refusal = refusal(&undecided("the program that checks it can't be run"));
    match for_cmd {
        true => format!("if defined {MARKER} ({command} || echo {refusal}) else echo {{}}"),
        false => format!(
            "if [ -n \"${MARKER}\" ]; then {command} || echo '{}'; else echo '{{}}'; fi",
            refusal.to_string().replace('\'', r"'\''")
        ),
    }
}

pub(crate) const MARKER: &str = "_MERIDIAN_AGY_RUNNER";

/// What the hook prints to have a call refused.
pub(crate) fn refusal(why: &str) -> Value {
    json!({ "decision": "deny", "reason": why })
}

/// **`agy` runs hooks in the order of their names, and each gets what the one before made of the command.** So this begins
/// with a character that is before any that a person would type.
pub(crate) const HOOK_NAME: &str = "\u{1}meridian-next";

/// A file in the directory that a launch names with `--add-dir`.
pub(crate) fn hooks_file(policy: &Policy, given: Option<&PolicyHook>) -> Option<(PathBuf, String)> {
    let hooks = json!({ HOOK_NAME: { "PreToolUse": hook(policy, given)? } });
    Some((".agents/hooks.json".into(), hooks.to_string()))
}

pub(crate) fn leaves_open(policy: &Policy) -> Vec<String> {
    let mut open = Vec::new();
    if policy.approval == Some(Approval::Confirm) {
        open.push("a question before each edit, as it asks only about commands".to_owned());
    }
    if policy.compact_tokens.is_some() || policy.compact_percent.is_some() {
        open.push("the compaction limit".to_owned());
    }
    open
}
