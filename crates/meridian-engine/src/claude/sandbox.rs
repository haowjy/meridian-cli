//! A policy as Claude's settings, twice: its sandbox confines the shell, and its rules the file tools and the web tools.

use crate::contract::{LaunchRequest, SHELL_FILES, UserFiles};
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

const READS: [&str; 3] = ["Read", "Glob", "Grep"];

/// The lists that open something, and what.
const LISTS: [(Axis, &str); 6] = [
    (Axis::Sandbox, "sandbox/excludedCommands"),
    (Axis::DenyRead, "sandbox/filesystem/allowRead"),
    (Axis::ExtraRoots, "sandbox/filesystem/allowWrite"),
    (Axis::ExtraRoots, "permissions/additionalDirectories"),
    (Axis::Network, "sandbox/network/allowedDomains"),
    (Axis::UnixSockets, "sandbox/network/allowUnixSockets"),
];

/// What a managed `sandbox` may say without opening anything.
const SWITCHES_THAT_CLOSE: [&str; 7] = [
    "allowManagedDomainsOnly",
    "allowManagedReadPathsOnly",
    "credentials",
    "deniedDomains",
    "denyRead",
    "denyWrite",
    "strictAllowlist",
];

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
    let (mut settings, sources) = match policy.approvals {
        Approvals::Confirm => {
            flag("--permission-mode", "manual");
            // The user's and the project's settings hold the allow rules and the hooks that approve.
            let settings = json!({
                "permissions": { "deny": denied.rules(request.system) },
                // Whoever manages the machine may turn the sandbox on, and with it that.
                "sandbox": { "autoAllowBashIfSandboxed": false },
            });
            (settings, Some(""))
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
    // Claude writes its memory without asking, and later sessions read it. Off, it still writes where the user's own
    // setting leads.
    settings["autoMemoryEnabled"] = json!(false);
    settings["autoMemoryDirectory"] = json!(request.ledger.join("memory"));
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
                    &request.ledger,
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
        // Its settings, agents and skills would open this session, or the next.
        let user = request.user.as_ref().and_then(|it| it.account_dir.as_ref());
        write.extend(user.or(request.account_dir.as_ref()).cloned());
        let read = policy.deny_read.clone();
        Self { read, write }
    }

    fn rules(&self, system: System) -> Vec<String> {
        // Claude makes the worktree itself, in a `.claude` that nobody may write.
        let mut rules = vec!["EnterWorktree".to_owned()];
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
            // Claude lets it fetch from hosts of its own choice, whatever the lists say.
            deny.extend(["WebFetch", "WebSearch"].map(String::from));
            (allow_hosts.clone(), deny_hosts.clone())
        }
    };
    let mut settings = json!({ "permissions": { "allow": allow, "deny": deny } });
    if system != System::Windows {
        let mut sandbox = switches();
        sandbox["filesystem"] = json!({
            "allowWrite": policy.roots(RootMode::Rw).collect::<Vec<_>>(),
            "denyWrite": denied.write,
            "denyRead": denied.read,
        });
        sandbox["network"]["allowedDomains"] = json!(allowed_hosts);
        sandbox["network"]["deniedDomains"] = json!(denied_hosts);
        settings["sandbox"] = sandbox;
    }
    settings
}

/// The single values of our sandbox, which win over all but managed ones.
fn switches() -> Value {
    json!({
        "enabled": true,
        "failIfUnavailable": true,
        "allowUnsandboxedCommands": false,
        "autoAllowBashIfSandboxed": true,
        "enableWeakerNestedSandbox": false,
        "enableWeakerNetworkIsolation": false,
        "network": { "allowAllUnixSockets": false },
    })
}

fn report(request: &LaunchRequest, policy: &SandboxPolicy, denied: &Denied) -> EnforcementReport {
    let mut report = request.report_from("Claude", SHOWN);
    report.checked_later.push(
        "that none of the managed settings that Claude loaded, from wherever they come, opens more than this".into(),
    );
    let unread = Enforcement::Partial("the user's Claude settings weren't read".into());
    if policy.approvals == Approvals::Confirm {
        let why =
            "Claude asks before it does more than read, by its own rules, and has no sandbox then";
        for axis in Axis::ALL.into_iter().filter(|it| *it != Axis::Approvals) {
            report.limit(axis, Enforcement::Partial(why.into()));
        }
        match &request.user {
            None => report.limit(Axis::Approvals, unread),
            Some(UserSetup {
                unasked: Some(why), ..
            }) => report.limit(Axis::Approvals, Enforcement::Reopened(why.clone())),
            Some(_) => {}
        }
        return report;
    }
    if let Some(why) = denied.conflict(request, policy) {
        report.limit(Axis::ExtraRoots, Enforcement::Partial(why));
    }
    let Some(user) = &request.user else {
        report.limit_all(&unread);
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
    let mut setup = UserSetup {
        is_project_trusted,
        account_dir: Some((files.real)(&account)),
        ..UserSetup::default()
    };
    let mut all = vec![("the user's", account.join("settings.json"))];
    if is_project_trusted {
        // Claude doesn't load those of another (`--setting-sources user`).
        let project = request.cwd.join(".claude");
        all.push(("the project's", project.join("settings.json")));
        all.push(("the project's local", project.join("settings.local.json")));
    }
    for (name, path) in all {
        note(&mut setup, name, lists_that_open(&read(&path)?));
    }
    let managed = Path::new(match request.system {
        System::Linux => "/etc/claude-code",
        System::MacOs => "/Library/Application Support/ClaudeCode",
        System::Windows => r"C:\Program Files\ClaudeCode",
    });
    let mut all = vec![managed.join("managed-settings.json")];
    all.extend((files.names)(&managed.join("managed-settings.d"))?);
    for path in all {
        if path.extension().is_some_and(|it| it == "json") {
            take_in_managed(&mut setup, &read(&path)?);
        }
    }
    Ok(setup)
}

fn note(setup: &mut UserSetup, whose: &str, opened: Vec<(Axis, String)>) {
    for (axis, key) in opened {
        let why = format!("`{key}` in {whose} Claude settings");
        setup.reopened.entry(axis).or_insert(why);
    }
}

/// What the managed settings, which Claude puts above ours, open of a policy that asks nobody, and what they approve
/// under one that asks.
fn take_in_managed(setup: &mut UserSetup, settings: &Value) {
    let mut opened = lists_that_open(settings);
    let mut unasked = Vec::new();
    find_switches(&settings["sandbox"], &switches(), "sandbox", &mut opened);
    if settings["sandbox"]["enabled"] == true
        && settings["sandbox"]["autoAllowBashIfSandboxed"] == true
    {
        unasked.push("sandbox.autoAllowBashIfSandboxed".to_owned());
    }
    if settings["autoMemoryEnabled"] == true || settings["autoMemoryDirectory"].is_string() {
        opened.push((Axis::ExtraRoots, "autoMemoryEnabled".into()));
        unasked.push("autoMemoryEnabled".into());
    }
    for event in ["PreToolUse", "PermissionRequest"] {
        if is_there(&settings["hooks"][event]) {
            let key = format!("hooks.{event}");
            opened.extend([Axis::ExtraRoots, Axis::Approvals].map(|axis| (axis, key.clone())));
            unasked.push(key);
        }
    }
    for name in SHELL_FILES {
        if is_there(&settings["env"][name]) {
            opened.push((Axis::Sandbox, format!("env.{name}")));
        }
    }
    if settings["allowManagedPermissionRulesOnly"] == true {
        // Then ours don't count.
        opened.push((Axis::Sandbox, "allowManagedPermissionRulesOnly".into()));
    }
    for rule in allow_rules(settings) {
        let tool = rule.split('(').next().unwrap_or_default();
        if READS.contains(&tool) {
            continue;
        }
        let key = format!("permissions.allow: {rule}");
        // The policy lets the shell do what it does, and denies the web tools or lets them do all. An MCP server runs
        // outside of the sandbox anyway.
        let is_settled = ["Bash", "WebFetch", "WebSearch"].contains(&tool)
            || EDITORS.contains(&tool)
            || tool.starts_with("mcp__");
        if !is_settled {
            opened.extend([Axis::ExtraRoots, Axis::Network].map(|axis| (axis, key.clone())));
        }
        unasked.push(key);
    }
    note(setup, "the managed", opened);
    if let (None, Some(key)) = (&setup.unasked, unasked.first()) {
        setup.unasked = Some(format!("`{key}` in the managed Claude settings"));
    }
}

/// Each value of a managed `sandbox` that isn't as in ours, or that ours doesn't have and that may open something.
fn find_switches(managed: &Value, ours: &Value, at: &str, found: &mut Vec<(Axis, String)>) {
    for (name, value) in managed.as_object().into_iter().flatten() {
        let key = format!("{at}.{name}");
        // These only close, or are lists that are looked at by themselves.
        let is_known = SWITCHES_THAT_CLOSE.contains(&name.as_str())
            || LISTS.iter().any(|(_, list)| key == list.replace('/', "."));
        if is_known || (name == "autoAllowBashIfSandboxed" && *value == false) {
            continue;
        }
        if value.is_object() {
            find_switches(value, &ours[name], &key, found);
        } else if *value != ours[name] && is_there(value) || (ours[name] == true && *value == false)
        {
            let is_sockets = name == "allowAllUnixSockets";
            let axis = if is_sockets {
                Axis::UnixSockets
            } else {
                Axis::Sandbox
            };
            found.push((axis, key));
        }
    }
}

fn is_there(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Array(list) => !list.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        _ => true,
    }
}

fn allow_rules(settings: &Value) -> impl Iterator<Item = &str> {
    let rules = settings.pointer("/permissions/allow");
    let rules = rules.and_then(Value::as_array);
    rules.into_iter().flatten().filter_map(Value::as_str)
}

/// The lists that open again what our settings close, all of them seen to. Claude joins the lists of all its settings.
fn lists_that_open(settings: &Value) -> Vec<(Axis, String)> {
    let is_open = |key: &str| settings.pointer(&format!("/{key}")).is_some_and(is_there);
    let lists = LISTS.iter().filter(|(_, key)| is_open(key));
    let mut found: Vec<_> = lists
        .map(|(axis, key)| (*axis, key.replace('/', ".")))
        .collect();
    for rule in allow_rules(settings) {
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
    }
    found
}

/// What the running Claude loaded, by its answer to `get_settings`: whether a source that isn't ours opens more than the
/// report says. An answer that can't be read is a no.
pub(super) fn check_loaded(
    request: &LaunchRequest,
    policy: &SandboxPolicy,
    answer: &Value,
) -> Result<(), String> {
    let sources = answer["sources"].as_array();
    let sources = sources.ok_or("Claude didn't say which settings it loaded")?;
    let mut request = request.clone();
    let denied = Denied::new(&request, policy);
    let promised = report(&request, policy, &denied);
    let Some(setup) = &mut request.user else {
        return Ok(());
    };
    for source in sources {
        let (Some(name), true) = (source["source"].as_str(), source["settings"].is_object()) else {
            return Err("Claude said in an unknown way which settings it loaded".into());
        };
        match name {
            "policySettings" => take_in_managed(setup, &source["settings"]),
            // Ours, and those that the report was made from.
            "flagSettings" | "userSettings" | "projectSettings" | "localSettings" => {}
            _ => return Err(format!("Claude loaded settings of an unknown kind, {name}")),
        }
    }
    let held = report(&request, policy, &denied);
    let weaker = Axis::ALL.into_iter().find(|axis| {
        *promised.get(*axis) == Enforcement::Native && *held.get(*axis) != Enforcement::Native
    });
    match weaker.and_then(|axis| held.get(axis).reason()) {
        Some(why) => Err(format!(
            "{why} opens what this launch has to keep closed. Whoever manages this machine or this account has set it"
        )),
        None => Ok(()),
    }
}
