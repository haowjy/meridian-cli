//! A policy as Antigravity's settings: rules, which its own sandbox reads too.

use super::task_dir::{CONFIG, OWN, read_json};
use crate::checkouts::{System, UserFiles};
use crate::contract::LaunchRequest;
use crate::sandbox::{
    Approvals, Axis, Enforcement, EnforcementReport, McpServer, NetworkPolicy, RootMode, Sandbox,
    USE_ANOTHER,
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn settings(request: &LaunchRequest, sandbox: &Sandbox) -> Value {
    let policy = &sandbox.policy;
    if policy.approvals == Approvals::Confirm {
        // Of its modes, only this one holds against the user's own allow rules. It denies without asking.
        return json!({ "toolPermission": "strict" });
    }
    let rule = |tool: &str, path: &Path| format!("{tool}({})", path.display());
    let readable = policy.roots(RootMode::Ro).chain(sandbox.writable());
    let mut allow: Vec<_> = readable.map(|it| rule("read_file", it)).collect();
    allow.extend(sandbox.writable().map(|it| rule("write_file", it)));
    if let Some(server) = &sandbox.server {
        allow.push(super::server_rule(&server.name, &server.name));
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

pub(super) fn report(request: &LaunchRequest, sandbox: &Sandbox) -> EnforcementReport {
    let policy = &sandbox.policy;
    if policy.approvals == Approvals::Confirm {
        return EnforcementReport::asks_at_most(
            "agy can't ask Meridian, and refuses what it would have to ask",
            "agy can't ask, so it refuses what its strict mode doesn't allow, and has no sandbox then",
        );
    }
    let is_mac = request.system == System::MacOs;
    let mut report = EnforcementReport::default();
    let why = "Meridian hasn't confirmed what agy's sandbox holds";
    report.limit_all(Enforcement::Partial, why, Some(USE_ANOTHER));
    let mut set =
        |axis, why: &str| report.limit(axis, Enforcement::Partial, why, Some(USE_ANOTHER));
    let worktrees = request.cwd.join(".git/worktrees");
    let is_worktree = policy
        .roots(RootMode::Rw)
        .any(|it| it.starts_with(&worktrees));
    if is_worktree && !policy.is_writable(&request.cwd) {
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

/// That neither the user nor the project has a server or a plugin of this name: `agy` would start that one in place of the host's, and
/// our rule would approve it. A list of plugins elsewhere isn't followed, and none may be there.
pub(super) fn check_name(
    request: &LaunchRequest,
    files: &UserFiles,
    server: &McpServer,
) -> Result<(), String> {
    let name = &server.name;
    // It takes each of these for the same, also from the directories above.
    const OF_PROJECT: [&str; 4] = [".agents", ".agent", "_agents", "_agent"];
    let above = request.cwd.ancestors();
    let of_project = above.flat_map(|it| OF_PROJECT.map(|name| it.join(name)));
    let of_user = [CONFIG, OWN].map(|it| files.home.join(it));
    for place in of_project.chain(of_user) {
        let servers = place.join("mcp_config.json");
        if !read_json(files, &servers)?["mcpServers"][format!("{name}_{name}")].is_null() {
            return Err(server.is_taken(&servers));
        }
        for list in ["plugins.json", "plugins.txt"].map(|it| place.join(it)) {
            if !files.read(&list)?.trim().is_empty() {
                return Err(format!(
                    "{} can lead agy to a plugin with an MCP server `{name}`, the name of the one by which this agent reaches \
                     Meridian. Move the plugins that it names into {}, or delete it if you don't know it: an agent may have put \
                     it there",
                    list.display(),
                    place.join("plugins").display()
                ));
            }
        }
        for plugin in (files.names)(&place.join("plugins"))? {
            let is_named = plugin.file_name().is_some_and(|it| *it == **name);
            if is_named || read_json(files, &plugin.join("plugin.json"))?["name"] == **name {
                return Err(server.is_taken(&plugin));
            }
        }
    }
    Ok(())
}
