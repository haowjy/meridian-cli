//! A policy as a permission profile of Codex, and what of the user's setup it has to be kept from.

use crate::contract::{LaunchRequest, UserFiles};
use crate::sandbox::{
    Approvals, Axis, Enforcement, EnforcementReport, MountPoints, NetworkPolicy, RootMode,
    SandboxPolicy, System, UserSetup,
};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// The version that `tests/live_sandbox.rs` ran.
const SHOWN: &str = "0.180.0";

/// Codex merges a profile of this name with ours, key by key. A saved thread names it, and then can't be resumed
/// without it, so a policy that needs no paths takes a profile of Codex's own.
const PROFILE: &str = "meridian";
const READ_ONLY: &str = ":read-only";

/// Codex keeps these from being created in a writable root, by an empty directory in their place.
const HELD: [&str; 4] = [".git", ".agents", ".codex", ".aws"];

/// The settings of the process, and those of the thread over them.
pub(super) struct Projection {
    pub args: Vec<String>,
    /// The thread runs under this one, or not at all.
    pub profile: &'static str,
    pub config: Map<String, Value>,
    pub approval_policy: &'static str,
    /// An MCP server that the user set to approve its own tools would never ask.
    pub without_servers: bool,
    pub report: EnforcementReport,
    pub mount_points: MountPoints,
}

impl Projection {
    /// Whether it depends on a profile that somebody else may define too.
    pub fn needs_own_profile(&self) -> bool {
        self.profile == PROFILE
    }
}

pub(super) fn project(request: &LaunchRequest, policy: &SandboxPolicy) -> Projection {
    let asks = policy.approvals == Approvals::Confirm;
    let has_roots = policy.roots(RootMode::Rw).next().is_some();
    let profile = match request.system {
        // One with paths changes the permissions of those directories, for good.
        System::Windows if has_roots => ":workspace",
        System::Windows => READ_ONLY,
        _ if !has_roots && policy.deny_read.is_empty() && policy.network == NetworkPolicy::Off => {
            READ_ONLY
        }
        _ => PROFILE,
    };
    let mut config = Map::new();
    config.insert("default_permissions".into(), json!(profile));
    if profile == PROFILE {
        config.insert("permissions".into(), json!({ PROFILE: settings(policy) }));
    }
    let approval_policy = if asks { "on-request" } else { "never" };
    Projection {
        args: args(request, policy),
        profile,
        config,
        approval_policy,
        without_servers: asks,
        report: report(request, policy, profile),
        mount_points: match request.system {
            System::Linux => MountPoints::new(policy, litter(policy)),
            _ => MountPoints::default(),
        },
    }
}

fn args(request: &LaunchRequest, policy: &SandboxPolicy) -> Vec<String> {
    let mut args = Vec::new();
    let mut set = |setting: String| args.extend(["-c".to_owned(), setting]);
    // Where the user has profiles and no default, Codex can't even read its configuration.
    set(format!("default_permissions={}", json!(READ_ONLY)));
    set(r#"approvals_reviewer="user""#.into());
    if !request
        .user
        .as_ref()
        .is_some_and(|it| it.is_project_trusted)
    {
        // Codex would write down that the user trusts it, once it can be written, and load its settings and servers.
        let project = json!(request.cwd);
        set(format!(
            r#"projects={{{project}={{trust_level="untrusted"}}}}"#
        ));
    }
    if policy.network != NetworkPolicy::Open {
        set(r#"web_search="disabled""#.into());
        // They carry a second web search, which doesn't ask.
        args.extend(["--disable", "apps"].map(String::from));
    }
    if matches!(policy.network, NetworkPolicy::Filtered { .. }) {
        // Without it Codex ignores the lists in silence.
        args.extend(["--enable", "network_proxy"].map(String::from));
    }
    if policy.approvals == Approvals::Confirm {
        // A hook of the user's can approve what Codex asks, and the host would never hear of it.
        args.extend(["--disable", "hooks"].map(String::from));
    }
    args
}

/// Codex takes the entry with the longer path too.
fn settings(policy: &SandboxPolicy) -> Value {
    let mut files = Map::new();
    let mut set =
        |path: &Path, access: &str| files.insert(path.display().to_string(), json!(access));
    set(Path::new(":root"), "read");
    for root in policy.roots(RootMode::Ro) {
        set(root, "read");
    }
    for root in policy.roots(RootMode::Rw) {
        set(root, "write");
    }
    for path in &policy.deny_write {
        set(path, "read");
    }
    for path in &policy.deny_read {
        set(path, "deny");
    }
    let network = match &policy.network {
        NetworkPolicy::Off => json!({ "enabled": false }),
        NetworkPolicy::Open => json!({ "enabled": true }),
        NetworkPolicy::Filtered {
            allow_hosts,
            deny_hosts,
        } => {
            let allowed = allow_hosts.iter().map(|it| (it.clone(), json!("allow")));
            let denied = deny_hosts.iter().map(|it| (it.clone(), json!("deny")));
            let domains: Map<_, _> = allowed.chain(denied).collect();
            json!({ "enabled": true, "domains": domains })
        }
    };
    json!({ "filesystem": files, "network": network })
}

fn litter(policy: &SandboxPolicy) -> Vec<PathBuf> {
    let roots = policy.roots(RootMode::Rw);
    roots
        .flat_map(|root| HELD.map(|name| root.join(name)))
        .collect()
}

fn report(request: &LaunchRequest, policy: &SandboxPolicy, profile: &str) -> EnforcementReport {
    let mut report = request.report_from("Codex", SHOWN);
    let partial = |why: &str| Enforcement::Partial(why.into());
    if request.user.is_none() {
        report.limit_all(&partial("the user's Codex configuration wasn't read"));
    }
    if policy.deny_read.is_empty() {
        // With a denied directory Codex keeps those commands in the sandbox too.
        report.limit_all(&partial(
            "a command that an allow rule in the user's `rules/` names runs outside Codex's sandbox, \
             unless the policy denies reading some directory",
        ));
    }
    if policy.approvals == Approvals::Confirm
        && (policy.roots(RootMode::Rw).next().is_some() || policy.network != NetworkPolicy::Off)
    {
        report.limit(
            Axis::Approvals,
            partial("Codex runs what its sandbox allows without asking"),
        );
    }
    if policy.network == NetworkPolicy::Open {
        let why =
            "Codex closes local sockets only together with the network, or with a list of hosts";
        report.limit(Axis::UnixSockets, Enforcement::Unsupported(why.into()));
    }
    if profile == PROFILE {
        report.checked_later.push(format!(
            "that no other configuration of Codex's defines the permission profile `{PROFILE}`"
        ));
    }
    report
}

/// The layers of Codex's configuration, less the one that a launch gives: whether any would change our profile.
pub(super) fn check_layers(layers: &[Value]) -> Result<(), String> {
    for layer in layers {
        let source = layer["name"]["type"].as_str().unwrap_or("unnamed");
        let is_ours = source == "sessionFlags";
        let is_off = layer["disabledReason"].is_string();
        if !is_ours && !is_off && !layer["config"]["permissions"][PROFILE].is_null() {
            let file = layer["name"]["file"].as_str().unwrap_or(source);
            return Err(format!(
                "the permission profile `{PROFILE}` in {file} would change what this launch may do: \
                 give it another name"
            ));
        }
    }
    Ok(())
}

/// From the user's `config.toml`.
pub(super) fn read_setup(
    request: &LaunchRequest,
    files: &UserFiles,
    path: &Path,
) -> Result<UserSetup, String> {
    let config = (files.text)(path)?;
    let config: toml::Table = config.parse().map_err(|error: toml::de::Error| {
        // Its whole text shows the lines around, which may hold a key.
        format!("can't read {}: {}", path.display(), error.message())
    })?;
    let project = request.cwd.to_str().unwrap_or_default();
    let level = config
        .get("projects")
        .and_then(|it| it.get(project))
        .and_then(|it| it.get("trust_level"));
    Ok(UserSetup {
        is_project_trusted: level.and_then(toml::Value::as_str) == Some("trusted"),
        ..UserSetup::default()
    })
}
