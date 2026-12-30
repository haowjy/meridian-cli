//! A policy as a permission profile of Codex, and what of the user's setup it has to be kept from.

use crate::checkouts::{System, UserFiles};
use crate::contract::LaunchRequest;
use crate::sandbox::{
    Approvals, Axis, Enforcement, EnforcementReport, MANAGED, MountPoints, NetworkPolicy, Opening,
    RootMode, Sandbox, SandboxPolicy, UserSetup,
};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// The version that `tests/live_sandbox.rs` ran.
const SHOWN: &str = "0.180.0";

/// Codex merges a profile of this name with ours, key by key. A saved thread names it, and then can't be resumed
/// without it.
const PROFILE: &str = "meridian";
pub(super) const READ_ONLY: &str = ":read-only";

/// Codex keeps these from being created in a writable root, by an empty directory in their place.
const HELD: [&str; 4] = [".git", ".agents", ".codex", ".aws"];

/// Of the settings of its network proxy, without `_`: those that only close, or say how it runs. Whatever else is set
/// may open something, also what a later version adds.
const HARMLESS: [&str; 14] = [
    // Codex says `domains` again in them.
    "alloweddomains",
    "denieddomains",
    "enabled",
    "httpport",
    "socksport",
    "proxyurl",
    "socksurl",
    "enablesocks5",
    "enablesocks5udp",
    "transparenttcp",
    "allowupstreamproxy",
    "mode",
    "reviewdomains",
    "managedalloweddomainsonly",
];

/// The settings of the process, and those of the thread over them.
pub(super) struct Projection {
    pub args: Vec<String>,
    /// The thread runs under this one, or not at all.
    pub profile: &'static str,
    pub config: Map<String, Value>,
    pub approval_policy: &'static str,
    /// An MCP server that the user set to approve its own tools would never ask.
    pub without_servers: bool,
    network: NetworkPolicy,
    /// A rule of the user's or the project's that allows a host.
    host_rule: Option<String>,
    pub report: EnforcementReport,
    pub mount_points: Option<MountPoints>,
}

impl Projection {
    /// The layers of Codex's configuration, less the one that a launch gives: whether any would change our profile, or the host's
    /// server. Codex joins each with ours, key by key.
    pub fn check_layers(&self, layers: &[Value], request: &LaunchRequest) -> Result<(), String> {
        let server = request.sandbox.as_ref().and_then(|it| it.server.as_ref());
        for layer in layers {
            let source = layer["name"]["type"].as_str().unwrap_or("unnamed");
            if source == "sessionFlags" || layer["disabledReason"].is_string() {
                continue;
            }
            let file = layer["name"]["file"].as_str().unwrap_or(source);
            if self.profile == PROFILE && !layer["config"]["permissions"][PROFILE].is_null() {
                return Err(format!(
                    "the permission profile `{PROFILE}` in {file} would change what this launch may do: \
                     give it another name"
                ));
            }
            let servers = &layer["config"]["mcp_servers"];
            if let Some(server) = server.filter(|it| !servers[&it.name].is_null()) {
                return Err(server.is_taken(Path::new(file)));
            }
        }
        Ok(())
    }

    /// The user's settings for Codex's filter of hosts, joined with a project's and the machine's. They change nothing unless
    /// hosts are filtered.
    pub fn check_proxy(&self, settings: &Value) -> Result<(), String> {
        match &self.network {
            NetworkPolicy::Filtered {
                allow_hosts,
                deny_hosts,
            } => check_network(settings, allow_hosts, deny_hosts),
            _ => Ok(()),
        }
    }

    /// The same of an administrator. What they allow is open even where the policy leaves no network at all, and where they
    /// turn the filter on, so is what a rule allows.
    pub fn check_requirements(&self, settings: &Value) -> Result<(), String> {
        match (&self.network, &self.host_rule) {
            (NetworkPolicy::Off, Some(rule)) if settings["enabled"] == true => Err(format!(
                "{rule}, and that counts since an administrator turned Codex's network proxy on"
            )),
            (NetworkPolicy::Off, _) => check_network(settings, &[], &[]),
            _ => self.check_proxy(settings),
        }
    }
}

fn check_network(
    settings: &Value,
    allow_hosts: &[String],
    deny_hosts: &[String],
) -> Result<(), String> {
    let is_ours = |host: &String| allow_hosts.contains(host) && !deny_hosts.contains(host);
    for (name, value) in settings.as_object().into_iter().flatten() {
        let opens = |key: &str| {
            Err(format!(
                "`{key}` in the settings of Codex's network proxy opens more than this launch may reach"
            ))
        };
        // The requirements spell a name in the other way.
        let plain = name.replace('_', "").to_ascii_lowercase();
        let entries = value.as_object().into_iter().flatten();
        let mut allowed = entries.filter(|(_, access)| *access == "allow");
        match plain.as_str() {
            "domains" => {
                if let Some((host, _)) = allowed.find(|(host, _)| !is_ours(host)) {
                    return opens(&format!("{name}.{host}"));
                }
            }
            "unixsockets" => {
                if let Some((path, _)) = allowed.next() {
                    return opens(&format!("{name}.{path}"));
                }
            }
            _ if HARMLESS.contains(&plain.as_str()) => {}
            _ if [json!(null), json!(false), json!([]), json!({})].contains(value) => {}
            _ => return opens(name),
        }
    }
    Ok(())
}

pub(super) fn project(request: &LaunchRequest, sandbox: &Sandbox) -> Projection {
    let policy = &sandbox.policy;
    let asks = policy.approvals == Approvals::Confirm;
    let profile = match request.system {
        // One with paths changes the permissions of those directories, for good.
        System::Windows => READ_ONLY,
        _ => PROFILE,
    };
    let mut config = Map::new();
    config.insert("default_permissions".into(), json!(profile));
    if profile == PROFILE {
        config.insert("permissions".into(), json!({ PROFILE: settings(sandbox) }));
    }
    let approval_policy = if asks { "on-request" } else { "never" };
    Projection {
        args: args(request, sandbox),
        profile,
        config,
        approval_policy,
        without_servers: asks,
        network: policy.network.clone(),
        host_rule: host_rule(request).cloned(),
        report: report(request, sandbox, profile),
        mount_points: match request.system {
            System::Linux => Some(MountPoints::new(sandbox, litter(policy))),
            _ => None,
        },
    }
}

fn args(request: &LaunchRequest, sandbox: &Sandbox) -> Vec<String> {
    let policy = &sandbox.policy;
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
        for switch in ["dangerously_allow_all_unix_sockets", "allow_local_binding"] {
            args.extend([
                "-c".into(),
                format!("features.network_proxy.{switch}=false"),
            ]);
        }
    }
    // For commands alone. Codex and the servers that it starts have no sandbox, and shouldn't use what an agent writes in.
    let directory = json!(sandbox.temp_dir);
    args.extend([
        "-c".into(),
        format!("shell_environment_policy.set.TMPDIR={directory}"),
    ]);
    if policy.approvals == Approvals::Confirm {
        // A hook of the user's can approve what Codex asks, and the host would never hear of it.
        args.extend(["--disable", "hooks"].map(String::from));
    }
    args
}

/// Of two entries, Codex takes the one with the longer path. On Linux one that reads inside of one that denies reading stays
/// closed all the same. One that denies reading is always there, the ledger's: without any, a command that an allow rule in the
/// user's `rules/` names would run outside of the sandbox.
fn settings(sandbox: &Sandbox) -> Value {
    let policy = &sandbox.policy;
    let mut files = Map::new();
    let mut set =
        |path: &Path, access: &str| files.insert(path.display().to_string(), json!(access));
    set(Path::new(":root"), "read");
    for root in policy.roots(RootMode::Ro) {
        set(root, "read");
    }
    for root in sandbox.writable() {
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

fn host_rule(request: &LaunchRequest) -> Option<&String> {
    let mut opened = request.user.as_ref()?.opened.iter();
    Some(&opened.find(|it| it.axis == Axis::Network)?.by)
}

fn litter(policy: &SandboxPolicy) -> Vec<PathBuf> {
    let roots = policy.roots(RootMode::Rw);
    roots
        .flat_map(|root| HELD.map(|name| root.join(name)))
        .collect()
}

/// What its sandbox on macOS does hold.
fn limit_on_linux(report: &mut EnforcementReport, sandbox: &Sandbox) {
    let policy = &sandbox.policy;
    if let Some(path) = sandbox.replaceable_above() {
        let path = path.display();
        let why = format!(
            "{path} can be replaced by a link, and Codex lets the agent write wherever that leads"
        );
        let remedy = format!("Let it write in {path} itself, or give it a directory elsewhere.");
        for axis in [Axis::ExtraRoots, Axis::DenyWrite] {
            report.limit(axis, Enforcement::Partial, &why, Some(&remedy));
        }
    }
    for root in policy.roots(RootMode::Ro) {
        if let Some(around) = policy.deny_read.iter().find(|it| root.starts_with(it)) {
            let (root, around) = (root.display(), around.display());
            let why = format!("Codex can't read {root} while {around} around it is closed");
            let remedy = format!("Open {around} to it too, or give it a directory elsewhere.");
            report.limit(Axis::ExtraRoots, Enforcement::Partial, why, Some(&remedy));
        }
    }
}

fn report(request: &LaunchRequest, sandbox: &Sandbox, profile: &str) -> EnforcementReport {
    let policy = &sandbox.policy;
    let mut report = request.report_from("Codex", SHOWN);
    if request.system == System::Linux {
        limit_on_linux(&mut report, sandbox);
    }
    match &request.user {
        Some(user) => report.limit_by(user, policy),
        None => {
            let why = "the user's Codex configuration wasn't read";
            report.limit_all(Enforcement::Partial, why, None);
        }
    }
    if policy.approvals == Approvals::Confirm
        && (policy.roots(RootMode::Rw).next().is_some() || policy.network != NetworkPolicy::Off)
    {
        let why = "Codex runs what its sandbox allows without asking";
        report.limit(Axis::Approvals, Enforcement::Partial, why, None);
    }
    if policy.network != NetworkPolicy::Open {
        report.checked_later.push(
            "that neither Codex's configuration nor what an administrator requires opens other hosts or sockets".into(),
        );
    } else {
        let why =
            "Codex closes local sockets only together with the network, or with a list of hosts";
        let remedy = "Close the network, or name the hosts that it needs.";
        report.limit(
            Axis::UnixSockets,
            Enforcement::Unsupported,
            why,
            Some(remedy),
        );
    }
    if profile == PROFILE {
        report.checked_later.push(format!(
            "that no other configuration of Codex's defines the permission profile `{PROFILE}`"
        ));
    }
    report
}

/// From the user's `config.toml`, and the rules beside each configuration that Codex loads.
pub(super) fn read_setup(
    request: &LaunchRequest,
    files: &UserFiles,
    account: &Path,
) -> Result<UserSetup, String> {
    if request.sandbox.is_none() {
        // Codex reads it all itself.
        return Ok(UserSetup::default());
    }
    let path = &account.join("config.toml");
    let config = files.read(path)?;
    let config: toml::Table = config.parse().map_err(|error: toml::de::Error| {
        // Its whole text shows the lines around, which may hold a key.
        format!("can't read {}: {}", path.display(), error.message())
    })?;
    let project = request.cwd.to_str().unwrap_or_default();
    let level = config
        .get("projects")
        .and_then(|it| it.get(project))
        .and_then(|it| it.get("trust_level"));
    let mut setup = UserSetup {
        is_project_trusted: level.and_then(toml::Value::as_str) == Some("trusted"),
        ..UserSetup::default()
    };
    let mut beside = vec![
        (Enforcement::Reopened, account.to_owned()),
        (Enforcement::Partial, "/etc/codex".into()),
    ];
    let remedy = |leaves| match leaves {
        Enforcement::Reopened => {
            "Take the rule away if no agent with limits is to reach that host."
        }
        _ => MANAGED,
    };
    if setup.is_project_trusted {
        let above = request.cwd.ancestors();
        beside.extend(above.map(|it| (Enforcement::Reopened, it.join(".codex"))));
    }
    for (leaves, directory) in beside {
        for path in (files.names)(&directory.join("rules"))? {
            let is_rules = path.extension().is_some_and(|it| it == "rules");
            if is_rules && allows_a_host(&files.read(&path)?) {
                setup.opened.push(Opening {
                    axis: Axis::Network,
                    leaves,
                    only_under: None,
                    by: format!("a `network_rule` in {} allows a host", path.display()),
                    remedy: remedy(leaves).into(),
                });
            }
        }
    }
    Ok(setup)
}

/// `config/read` doesn't show the rules. Every `network_rule` allows a host, unless it says that it denies it.
fn allows_a_host(rules: &str) -> bool {
    let lines = rules.lines();
    let lines = lines.filter(|line| !line.trim_start().starts_with('#'));
    let rules = lines.collect::<Vec<_>>().join("\n");
    let mut uses = rules.split("network_rule").skip(1);
    uses.any(|rule| {
        let rule = rule.split(')').next().unwrap_or_default();
        !rule.contains("\"deny\"")
    })
}
