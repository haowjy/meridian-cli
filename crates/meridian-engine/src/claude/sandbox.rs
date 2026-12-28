//! A policy as Claude's settings, twice: its sandbox confines the shell, and its rules the file tools and the web tools.

use crate::contract::{LaunchRequest, UserFiles};
use crate::sandbox::{
    Approvals, Axis, Enforcement, EnforcementReport, MountPoints, NetworkPolicy, RootMode,
    SandboxPolicy, System, UserSetup,
};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The version that `tests/live_sandbox.rs` ran.
const SHOWN: &str = "2.1.358";

/// The tools that write files. An `Edit` rule of ours stands for all of them.
const EDITORS: [&str; 4] = ["Edit", "Write", "NotebookEdit", "MultiEdit"];

/// Claude holds the place of what its sandbox protects, in the directory it starts in, by empty files that can only be
/// read. One that is killed during a command leaves them.
const LEFT: &str = ".bash_profile .bashrc .gitconfig .gitmodules .idea .mcp.json .profile .ripgreprc .vscode .zprofile \
    .zshrc .claude/agents .claude/commands .claude/hooks .claude/launch.json .claude/loop.md .claude/output-styles \
    .claude/routines .claude/scheduled_tasks.json .claude/settings.json .claude/settings.local.json .claude/skills \
    .claude/workflows .git/config.lock";

pub(super) struct Projection {
    pub args: Vec<OsString>,
    pub report: EnforcementReport,
    pub mount_points: Option<MountPoints>,
}

pub(super) fn project(request: &LaunchRequest, policy: &SandboxPolicy) -> Projection {
    let denied = Denied::new(request, policy);
    let user = request.user.as_ref();
    let mut args: Vec<OsString> = Vec::new();
    let mut flag = |name: &str, value: &str| args.extend([name.into(), value.into()]);
    let (settings, sources) = match policy.approvals {
        Approvals::Confirm => {
            flag("--permission-mode", "manual");
            // The user's and the project's settings hold the allow rules and the hooks that approve.
            (
                json!({ "permissions": { "deny": denied.rules(request.system) } }),
                Some(""),
            )
        }
        Approvals::Deny => {
            flag("--permission-mode", "dontAsk");
            let is_trusted = user.is_some_and(|it| it.is_project_trusted);
            // Without a screen Claude takes the settings of a project that nobody trusts, and what they put into its
            // environment runs outside the sandbox.
            (
                confined(request, policy, &denied),
                (!is_trusted).then_some("user"),
            )
        }
    };
    // Claude takes only the last one.
    flag("--settings", &settings.to_string());
    if let Some(sources) = sources {
        flag("--setting-sources", sources);
    }
    if policy.approvals == Approvals::Confirm {
        args.push("--strict-mcp-config".into());
    }
    let holds_places = request.system == System::Linux && policy.approvals == Approvals::Deny;
    Projection {
        args,
        report: report(request, policy, &denied),
        mount_points: match holds_places {
            true => {
                let left = LEFT.split_whitespace();
                Some(MountPoints::new(
                    policy,
                    left.map(|name| request.cwd.join(name)),
                ))
            }
            false => None,
        },
    }
}

/// Whatever is in them is denied, also what the policy grants further in: with Claude a denial always wins.
struct Denied {
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
}

impl Denied {
    fn new(request: &LaunchRequest, policy: &SandboxPolicy) -> Self {
        let mut write = policy.deny_write.clone();
        write.extend(policy.read_only_inside().map(Path::to_owned));
        if policy.approvals == Approvals::Deny && !policy.is_writable(&request.cwd) {
            // The shell could write there without any rule. Where the host is asked, it may allow that.
            write.push(request.cwd.clone());
        }
        let read = policy.deny_read.clone();
        Self { read, write }
    }

    fn rules(&self, system: System) -> Vec<String> {
        let mut rules = Vec::new();
        for path in &self.read {
            let path = in_rule(system, path);
            rules.extend([format!("Read({path})"), format!("Read({path}/**)")]);
        }
        // A `Write` rule does nothing.
        for path in self.write.iter().chain(&self.read) {
            let path = in_rule(system, path);
            rules.extend([format!("Edit({path})"), format!("Edit({path}/**)")]);
        }
        rules
    }

    /// A directory that can't be written though the policy says so, and why.
    fn conflict(&self, request: &LaunchRequest, policy: &SandboxPolicy) -> Option<String> {
        let worktrees = request.cwd.join(".git").join("worktrees");
        policy.roots(RootMode::Rw).find_map(|root| {
            if root.starts_with(&worktrees) {
                return Some(format!(
                    "Claude's sandbox keeps {} read-only, so nothing can be committed in that worktree",
                    root.display()
                ));
            }
            let mut all = self.read.iter().chain(&self.write);
            let around = all.find(|path| root.starts_with(path))?;
            let (root, around) = (root.display(), around.display());
            Some(format!(
                "Claude can't write in {root} while {around} around it is closed"
            ))
        })
    }
}

/// As a rule spells a whole path. Claude ignores `//C:/` without a word.
fn in_rule(system: System, path: &Path) -> String {
    let path = path.display().to_string();
    if system != System::Windows {
        return format!("/{path}");
    }
    let path = path.replace('\\', "/");
    match path.split_once(':') {
        Some((drive, rest)) => format!("//{}{rest}", drive.to_ascii_lowercase()),
        None => path,
    }
}

fn confined(request: &LaunchRequest, policy: &SandboxPolicy, denied: &Denied) -> Value {
    let system = request.system;
    let mut allow = vec!["Read(//**)".to_owned(), "Bash".to_owned()];
    for root in policy.roots(RootMode::Rw) {
        allow.push(format!("Edit({}/**)", in_rule(system, root)));
    }
    for link in &policy.allowed_symlink_patterns {
        let base = in_rule(system, &link.base);
        allow.push(format!("Edit({base}/{})", link.relative_glob));
    }
    let mut deny = denied.rules(system);
    // They hold for the shell alone, and the rules for the web tools alone.
    let (allowed_hosts, denied_hosts) = match &policy.network {
        NetworkPolicy::Off => {
            deny.extend(["WebFetch", "WebSearch"].map(String::from));
            (Vec::new(), vec!["*".to_owned()])
        }
        NetworkPolicy::Open => {
            allow.extend(["WebFetch", "WebSearch"].map(String::from));
            (vec!["*".to_owned()], Vec::new())
        }
        NetworkPolicy::Filtered {
            allow_hosts,
            deny_hosts,
        } => {
            deny.push("WebSearch".into());
            deny.extend(deny_hosts.iter().map(|it| format!("WebFetch(domain:{it})")));
            let is_plain = |host: &&String| !host.starts_with("*.") && !is_named(deny_hosts, host);
            let plain = allow_hosts.iter().filter(is_plain);
            allow.extend(plain.map(|it| format!("WebFetch(domain:{it})")));
            (allow_hosts.clone(), deny_hosts.clone())
        }
    };
    let mut settings = json!({ "permissions": { "allow": allow, "deny": deny } });
    if system != System::Windows {
        settings["sandbox"] = json!({
            "enabled": true,
            "failIfUnavailable": true,
            "allowUnsandboxedCommands": false,
            "autoAllowBashIfSandboxed": true,
            "enableWeakerNestedSandbox": false,
            "enableWeakerNetworkIsolation": false,
            "filesystem": {
                "allowWrite": policy.roots(RootMode::Rw).collect::<Vec<_>>(),
                "denyWrite": denied.write,
                "denyRead": denied.read,
            },
            "network": {
                "allowAllUnixSockets": false,
                "allowedDomains": allowed_hosts,
                "deniedDomains": denied_hosts,
            },
        });
    }
    settings
}

/// Whether a list of hosts has this one, itself or by a `*.` before the end of its name.
fn is_named(hosts: &[String], host: &str) -> bool {
    hosts.iter().any(|it| match it.strip_prefix('*') {
        Some(end) => host.ends_with(end),
        None => it == host,
    })
}

fn report(request: &LaunchRequest, policy: &SandboxPolicy, denied: &Denied) -> EnforcementReport {
    let mut report = request.report_from("Claude", SHOWN);
    if policy.approvals == Approvals::Confirm {
        let why =
            "Claude asks before it does more than read, by its own rules, and has no sandbox then";
        for axis in Axis::ALL.into_iter().filter(|it| *it != Axis::Approvals) {
            report.limit(axis, Enforcement::Partial(why.into()));
        }
        return report;
    }
    if let Some(why) = denied.conflict(request, policy) {
        report.limit(Axis::ExtraRoots, Enforcement::Partial(why));
    }
    if let NetworkPolicy::Filtered { allow_hosts, .. } = &policy.network
        && let Some(host) = allow_hosts.iter().find(|it| it.starts_with("*."))
    {
        let why = format!("Claude's own tool for web pages can't be given {host}, only its shell");
        report.limit(Axis::Network, Enforcement::Partial(why));
    }
    let Some(user) = &request.user else {
        let why = "the user's Claude settings weren't read";
        report.limit_all(&Enforcement::Partial(why.into()));
        return report;
    };
    for (axis, why) in &user.reopened {
        // Of the network, those settings name hosts. With none allowed they change nothing.
        let is_closed = *axis == Axis::Network && policy.network == NetworkPolicy::Off;
        let is_open = *axis == Axis::Network && policy.network == NetworkPolicy::Open;
        if !is_closed && !is_open {
            report.limit(*axis, Enforcement::Reopened(why.clone()));
        }
    }
    if let Some(why) = user.reopened.get(&Axis::Sandbox) {
        report.limit_all(&Enforcement::Reopened(why.clone()));
    }
    report
}

/// The user's settings, those of whoever manages the machine, and the project's, which count once it is trusted.
pub(super) fn read_setup(
    request: &LaunchRequest,
    files: &UserFiles,
    account: Option<PathBuf>,
) -> Result<UserSetup, String> {
    let read = |path: &Path| {
        let text = (files.text)(path)?;
        let text = if text.trim().is_empty() {
            "null"
        } else {
            &text
        };
        serde_json::from_str::<Value>(text)
            .map_err(|error| format!("can't read {}: {error}", path.display()))
    };
    let state = account.as_deref().unwrap_or(files.home);
    let state = read(&state.join(".claude.json"))?;
    let mut project = request.cwd.display().to_string();
    if request.system == System::Windows {
        project = project.replace('\\', "/");
    }
    let is_project_trusted = state["projects"][&project]["hasTrustDialogAccepted"] == true;
    let account = account.unwrap_or_else(|| files.home.join(".claude"));
    let managed = Path::new(match request.system {
        System::Linux => "/etc/claude-code",
        System::MacOs => "/Library/Application Support/ClaudeCode",
        System::Windows => r"C:\Program Files\ClaudeCode",
    });
    let mut all = vec![
        ("the user's", account.join("settings.json")),
        ("the managed", managed.join("managed-settings.json")),
    ];
    if is_project_trusted {
        // Claude doesn't load those of another (`--setting-sources user`).
        let project = request.cwd.join(".claude");
        all.push(("the project's", project.join("settings.json")));
        all.push(("the project's local", project.join("settings.local.json")));
    }
    let mut setup = UserSetup {
        is_project_trusted,
        ..UserSetup::default()
    };
    for (name, path) in all {
        for (axis, key) in reopens(&read(&path)?) {
            let why = format!("`{key}` in {name} Claude settings");
            setup.reopened.entry(axis).or_insert(why);
        }
    }
    Ok(setup)
}

/// The keys that open again what our settings close, all of them seen to. Claude joins the lists of all its settings.
fn reopens(settings: &Value) -> Vec<(Axis, String)> {
    let has = |pointer: &str| {
        let list = settings.pointer(pointer).and_then(Value::as_array);
        list.is_some_and(|it| !it.is_empty())
    };
    let mut found = Vec::new();
    for (axis, key) in [
        (Axis::Sandbox, "sandbox/excludedCommands"),
        (Axis::DenyRead, "sandbox/filesystem/allowRead"),
        (Axis::ExtraRoots, "sandbox/filesystem/allowWrite"),
        (Axis::ExtraRoots, "permissions/additionalDirectories"),
        (Axis::Network, "sandbox/network/allowedDomains"),
        (Axis::UnixSockets, "sandbox/network/allowUnixSockets"),
    ] {
        if has(&format!("/{key}")) {
            found.push((axis, key.replace('/', ".")));
        }
    }
    let rules = settings
        .pointer("/permissions/allow")
        .and_then(Value::as_array);
    for rule in rules.into_iter().flatten().filter_map(Value::as_str) {
        let (tool, pattern) = match rule.split_once('(') {
            Some((tool, pattern)) => (tool, pattern.trim_end_matches(')')),
            None => (rule, ""),
        };
        // One that begins with a name is for the directory that Claude starts in, which the policy settles.
        let is_elsewhere =
            pattern.is_empty() || pattern.starts_with(['/', '~', '*']) || pattern.contains("..");
        if EDITORS.contains(&tool) && is_elsewhere {
            found.push((Axis::ExtraRoots, format!("permissions.allow: {rule}")));
        }
        if tool == "WebFetch" {
            found.push((Axis::Network, format!("permissions.allow: {rule}")));
        }
    }
    found
}
