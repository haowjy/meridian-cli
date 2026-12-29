//! A policy as Antigravity's settings: rules, which its own sandbox reads too.

use crate::contract::{LaunchRequest, UserFiles};
use crate::sandbox::{
    Approvals, Axis, Carried, Enforcement, EnforcementReport, NetworkPolicy, RootMode,
    SandboxPolicy, System, USE_ANOTHER, UserSetup,
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn settings(request: &LaunchRequest, policy: &SandboxPolicy) -> Value {
    if policy.approvals == Approvals::Confirm {
        // Of its modes, only this one holds against the user's own allow rules. It denies without asking.
        return json!({ "toolPermission": "strict" });
    }
    let rule = |tool: &str, path: &Path| format!("{tool}({})", path.display());
    let mut allow = Vec::new();
    for root in &policy.extra_roots {
        allow.push(rule("read_file", &root.real_path));
    }
    allow.extend(policy.roots(RootMode::Rw).map(|it| rule("write_file", it)));
    if let Some(server) = &request.server {
        let name = &server.name;
        allow.push(format!("mcp({name}_{name}/*)"));
    }
    let mut deny: Vec<_> = policy
        .read_only_inside()
        .map(|it| rule("write_file", it))
        .collect();
    if !policy.is_writable(&request.cwd) {
        // Both the shell and the file tools write there without any rule.
        deny.push(rule("write_file", &request.cwd));
    }
    deny.extend(policy.deny_write.iter().map(|it| rule("write_file", it)));
    for path in &policy.deny_read {
        deny.extend([rule("read_file", path), rule("write_file", path)]);
    }
    // What is in there counts at the next launch, and a hook would run outside of the sandbox.
    deny.extend(request.own_dir.iter().map(|it| rule("write_file", it)));
    json!({
        "toolPermission": "proceed-in-sandbox",
        "permissions": { "allow": allow, "deny": deny },
    })
}

pub(super) fn report(request: &LaunchRequest, policy: &SandboxPolicy) -> EnforcementReport {
    if policy.approvals == Approvals::Confirm {
        return EnforcementReport::asks_at_most(
            "agy asks nobody, and refuses what it would have to ask",
            "under a policy that asks, agy refuses what its strict mode doesn't allow, and has no sandbox",
        );
    }
    let is_mac = request.system == System::MacOs;
    let mut report = EnforcementReport::default();
    let why = "Meridian hasn't confirmed what agy's sandbox holds";
    report.limit_all(Enforcement::Partial, why, Some(USE_ANOTHER));
    let mut set =
        |axis, why: &str| report.limit(axis, Enforcement::Partial, why, Some(USE_ANOTHER));
    if !policy.is_writable(&request.cwd) && policy.roots(RootMode::Rw).next().is_some() {
        let why =
            "agy can't commit in a linked worktree while the project's main checkout is read-only";
        set(Axis::ExtraRoots, why);
    }
    if is_mac {
        let why = "agy's file tools take another spelling of a denied path, such as other capitals, for another path";
        set(Axis::DenyRead, why);
        set(Axis::DenyWrite, why);
    } else {
        let why = "agy's shell can create a protected file that doesn't exist yet";
        set(Axis::DenyWrite, why);
    }
    match policy.network {
        NetworkPolicy::Off => {}
        NetworkPolicy::Filtered { .. } | NetworkPolicy::Open => {
            let why = "agy's sandbox has no network, whatever the policy allows";
            set(Axis::Network, why);
        }
    }
    if !is_mac {
        let why = "agy's sandbox leaves the sockets in /tmp open";
        report.limit(
            Axis::UnixSockets,
            Enforcement::Unsupported,
            why,
            Some(USE_ANOTHER),
        );
    }
    report
}

/// Without a policy: the settings that let a command into the directory that the agent works in, where the user has turned on the
/// sandbox that hides it. The list that a launch gives takes the place of theirs, so theirs is in it.
pub(super) fn read_setup(request: &LaunchRequest, files: &UserFiles) -> Result<UserSetup, String> {
    let mut setup = UserSetup::default();
    let Some(directory) = &request.task_dir else {
        return Ok(setup);
    };
    let path = files.home.join(".gemini/antigravity-cli/settings.json");
    // One that isn't JSON agy ignores too.
    let settings: Value = serde_json::from_str(&files.read(&path)?).unwrap_or_default();
    if settings["enableTerminalSandbox"] == true {
        let allowed = settings["permissions"]["allow"].as_array();
        let mut allowed = allowed.cloned().unwrap_or_default();
        allowed.push(json!(format!("write_file({})", directory.display())));
        setup.carried = Some(Carried {
            settings: json!({ "permissions": { "allow": allowed } }),
            ..Carried::default()
        });
    }
    Ok(setup)
}
