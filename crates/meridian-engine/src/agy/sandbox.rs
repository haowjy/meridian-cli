//! A policy as Antigravity's settings: rules, which its own sandbox reads too.

use crate::contract::LaunchRequest;
use crate::sandbox::{
    Approvals, Axis, Enforcement, EnforcementReport, NetworkPolicy, RootMode, SandboxPolicy, System,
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
    json!({
        "toolPermission": "proceed-in-sandbox",
        "permissions": { "allow": allow, "deny": deny },
    })
}

pub(super) fn report(request: &LaunchRequest, policy: &SandboxPolicy) -> EnforcementReport {
    if policy.approvals == Approvals::Confirm {
        let mut report = EnforcementReport::unsupported(
            "agy asks nobody: under a policy that asks it refuses what its strict mode doesn't allow, without a sandbox",
        );
        let why = "agy asks nobody, and refuses what it would have to ask";
        report
            .axes
            .insert(Axis::Approvals, Enforcement::Partial(why.into()));
        return report;
    }
    if request.system == System::Windows {
        return EnforcementReport::unsupported("agy's sandbox was never tried on Windows");
    }
    let is_mac = request.system == System::MacOs;
    let mut report = EnforcementReport::all(Enforcement::Partial(
        "Meridian hasn't confirmed what agy's sandbox holds".into(),
    ));
    let mut set = |axis, why: &str| report.axes.insert(axis, Enforcement::Partial(why.into()));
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
        report
            .axes
            .insert(Axis::UnixSockets, Enforcement::Unsupported(why.into()));
    }
    report
}
