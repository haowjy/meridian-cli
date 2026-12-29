//! A policy as Claude's settings, twice: its sandbox confines the shell, and its rules the file tools and the web tools.
//!
//! Claude loads no others but managed ones (`--setting-sources ""`). It would join the lists of all, and take a key that we don't
//! know from any. What the user has to keep all the same is `users.rs`'s and `carried.rs`'s.

use super::users::{PLUGINS, SCRUB};
use crate::contract::{CALL_LIMIT_SECS, LaunchRequest, SHELL_FILES};
use crate::sandbox::{
    Approvals, Axis, Carried, Enforcement, EnforcementReport, ExtraRoot, MANAGED, MountPoints,
    NetworkPolicy, Opening, RootMode, Sandbox, SandboxPolicy, System,
};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The version that `tests/live_sandbox.rs` ran.
const SHOWN: &str = "2.1.358";

/// The tools that write files. An `Edit` rule of ours stands for all of them.
const EDITORS: [&str; 4] = ["Edit", "Write", "NotebookEdit", "MultiEdit"];

const READS: [&str; 3] = ["Read", "Glob", "Grep"];

/// The lists that open something, and what. Claude joins the managed ones with ours.
const LISTS: [(Axis, &str); 6] = [
    (Axis::Sandbox, "sandbox/excludedCommands"),
    (Axis::DenyRead, "sandbox/filesystem/allowRead"),
    (Axis::ExtraRoots, "sandbox/filesystem/allowWrite"),
    (Axis::ExtraRoots, "permissions/additionalDirectories"),
    (Axis::Network, "sandbox/network/allowedDomains"),
    (Axis::UnixSockets, "sandbox/network/allowUnixSockets"),
];

/// What a managed `sandbox` may say without opening anything.
const SWITCHES_THAT_CLOSE: [&str; 8] = [
    "allowManagedDomainsOnly",
    "allowManagedReadPathsOnly",
    // It may do that by a rule of ours.
    "autoAllowBashIfSandboxed",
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

pub(super) fn project(request: &LaunchRequest, sandbox: &Sandbox, carried: &Carried) -> Projection {
    let policy = &sandbox.policy;
    let denied = Denied::new(request, policy);
    let (mode, mut settings) = match policy.approvals {
        Approvals::Confirm => (
            "manual",
            json!({
                "permissions": { "deny": denied.rules(request.system) },
                // Whoever manages the machine may turn the sandbox on, and with it that.
                "sandbox": { "autoAllowBashIfSandboxed": false },
            }),
        ),
        Approvals::Deny => ("dontAsk", confined(request.system, sandbox, &denied)),
    };
    // Claude writes its memory without asking, and later sessions read it.
    settings["autoMemoryEnabled"] = json!(false);
    let mut servers = Vec::new();
    if let Some(server) = &sandbox.server {
        let about = json!({
            "command": server.program,
            "args": server.args,
            "timeout": CALL_LIMIT_SECS * 1000,
        });
        let about = json!({ "mcpServers": { &server.name: about } });
        // It takes every argument up to the next option.
        servers = vec!["--mcp-config".to_owned(), about.to_string()];
        let allow = json!({ "allow": [format!("mcp__{}", server.name)] });
        join(&mut settings, &json!({ "permissions": allow }));
    }
    join(&mut settings, &carried.settings);
    let settings = settings.to_string();
    // Claude takes only the last `--settings`.
    let args = [
        "--permission-mode",
        mode,
        "--setting-sources",
        "",
        "--settings",
        &settings,
        // A subagent isn't shown what the conversation's system prompt says.
        "--append-subagent-system-prompt",
        &carried.subagents_prompt,
    ];
    let holds_places = request.system == System::Linux && policy.approvals == Approvals::Deny;
    Projection {
        args: servers
            .into_iter()
            .map(OsString::from)
            .chain(args.map(OsString::from))
            .collect(),
        report: report(request, policy, &denied),
        mount_points: match holds_places {
            true => {
                let left = LEFT.split_whitespace();
                Some(MountPoints::new(
                    sandbox,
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
        // Its settings, agents and skills would open the next session.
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

    /// Why roots can't be used as the policy says, and what to do.
    fn conflicts(&self, request: &LaunchRequest, policy: &SandboxPolicy) -> Vec<(String, String)> {
        let repository = request.cwd.join(".git");
        let worktrees = repository.join("worktrees");
        let conflict = |root: &ExtraRoot| {
            let path = &root.real_path;
            let shown = path.display();
            // One reason for all that a commit writes, though the main checkout around it may be closed as well.
            let is_closed = || self.write.iter().any(|it| repository.starts_with(it));
            let is_gits =
                path.starts_with(&worktrees) || path.starts_with(&repository) && is_closed();
            if root.mode == RootMode::Rw && is_gits {
                let repository = repository.display();
                return Some((
                    format!(
                        "Claude's sandbox keeps {repository} read-only for a task in a linked worktree, so nothing can be committed there"
                    ),
                    "Commit it yourself, or let Codex do it.".into(),
                ));
            }
            let (action, closed) = match root.mode {
                RootMode::Ro => ("read", &[][..]),
                RootMode::Rw => ("write in", self.write.as_slice()),
            };
            let mut closed = self.read.iter().chain(closed);
            let around = closed.find(|it| path.starts_with(it))?.display();
            Some((
                format!("Claude can't {action} {shown} while {around} around it is closed"),
                format!("Open {around} to it too, or give it a directory elsewhere."),
            ))
        };
        policy.extra_roots.iter().filter_map(conflict).collect()
    }
}

/// As a rule spells a whole path. Claude ignores `//C:/` without a word.
pub(super) fn in_rule(system: System, path: &Path) -> String {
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

fn confined(system: System, sandbox: &Sandbox, denied: &Denied) -> Value {
    let policy = &sandbox.policy;
    let mut allow = vec!["Read(//**)".to_owned(), "Bash".to_owned()];
    for root in sandbox.writable() {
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
    let mut settings = switches();
    settings["filesystem"] = json!({
        "allowWrite": sandbox.writable().collect::<Vec<_>>(),
        "denyWrite": denied.write,
        "denyRead": denied.read,
    });
    settings["network"] = json!({ "allowedDomains": allowed_hosts, "deniedDomains": denied_hosts });
    json!({ "permissions": { "allow": allow, "deny": deny }, "sandbox": settings })
}

/// The single values of our sandbox, which win over all but managed ones.
fn switches() -> Value {
    json!({ "enabled": true, "failIfUnavailable": true, "allowUnsandboxedCommands": false })
}

/// Lists become one, and of single values the first stays.
pub(super) fn join(ours: &mut Value, more: &Value) {
    match (ours, more) {
        (Value::Object(ours), Value::Object(more)) => {
            for (name, more) in more {
                join(ours.entry(name).or_insert(Value::Null), more);
            }
        }
        (Value::Array(ours), Value::Array(more)) => ours.extend(more.iter().cloned()),
        (ours @ Value::Null, more) => *ours = more.clone(),
        _ => {}
    }
}

fn report(request: &LaunchRequest, policy: &SandboxPolicy, denied: &Denied) -> EnforcementReport {
    let mut report = request.report_from("Claude", SHOWN);
    report.checked_later.push(
        "that none of the managed settings that Claude loaded, from wherever they come, opens more than this".into(),
    );
    let asks = policy.approvals == Approvals::Confirm;
    if asks {
        let why =
            "Claude asks before it does more than read, by its own rules, and has no sandbox then";
        for axis in Axis::ALL.into_iter().filter(|it| *it != Axis::Approvals) {
            report.limit(axis, Enforcement::Partial, why, None);
        }
    } else {
        for (why, remedy) in denied.conflicts(request, policy) {
            report.limit(Axis::ExtraRoots, Enforcement::Partial, why, Some(&remedy));
        }
    }
    if let Some(user) = &request.user {
        report.limit_by(user, policy);
        report.notes = user
            .carried
            .iter()
            .flat_map(|it| it.notes.clone())
            .collect();
    }
    report
}

/// What the managed settings, which Claude puts above ours, open of a policy that asks nobody, and what they approve
/// under one that asks.
pub(super) fn managed_openings(settings: &Value) -> Vec<Opening> {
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
    let hooks = ["PreToolUse", "PermissionRequest"].map(|it| ("hooks", it));
    for (group, name) in hooks.into_iter().chain([("env", PLUGINS)]) {
        if is_there(&settings[group][name]) {
            let key = format!("{group}.{name}");
            opened.extend([Axis::ExtraRoots, Axis::Approvals].map(|axis| (axis, key.clone())));
            unasked.push(key);
        }
    }
    for name in SHELL_FILES.into_iter().chain([SCRUB]) {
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
            // Whatever that tool can do.
            opened.push((Axis::Sandbox, key.clone()));
        }
        unasked.push(key);
    }
    let of = |approvals, axis, key: String| Opening {
        axis,
        leaves: match key.as_str() {
            "sandbox.enabled" => Enforcement::Unsupported,
            _ => Enforcement::Partial,
        },
        only_under: Some(approvals),
        by: format!("`{key}` in the managed Claude settings opens this"),
        remedy: MANAGED.into(),
    };
    let opened = opened.into_iter();
    let opened = opened.map(|(axis, key)| of(Approvals::Deny, axis, key));
    let unasked = unasked.into_iter();
    let unasked = unasked.map(|key| of(Approvals::Confirm, Axis::Approvals, key));
    opened.chain(unasked).collect()
}

/// Each value of a managed `sandbox` that isn't as in ours, or that ours doesn't have and that may open something.
fn find_switches(managed: &Value, ours: &Value, at: &str, found: &mut Vec<(Axis, String)>) {
    for (name, value) in managed.as_object().into_iter().flatten() {
        let key = format!("{at}.{name}");
        // These only close, or are lists that are looked at by themselves.
        let is_known = SWITCHES_THAT_CLOSE.contains(&name.as_str())
            || LISTS.iter().any(|(_, list)| key == list.replace('/', "."));
        if is_known {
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

/// What the running Claude loaded, by its answer to `get_settings`: our settings, and managed ones that open nothing that they
/// didn't when the report was made. How much the report promised doesn't matter: the host decided by all that it says. An
/// answer that can't be read is a no.
pub(super) fn check_loaded(
    request: &LaunchRequest,
    policy: &SandboxPolicy,
    answer: &Value,
) -> Result<(), String> {
    let sources = answer["sources"].as_array();
    let sources = sources.ok_or("Claude didn't say which settings it loaded")?;
    let known = request.user.iter().flat_map(|it| &it.opened);
    let known: Vec<_> = known.collect();
    let mut has_ours = false;
    for source in sources {
        let (Some(name), true) = (source["source"].as_str(), source["settings"].is_object()) else {
            return Err("Claude said in an unknown way which settings it loaded".into());
        };
        match name {
            "policySettings" => {
                let opened = managed_openings(&source["settings"]);
                let mut opened = opened.iter().filter(|it| it.counts_under(policy));
                if let Some(Opening { by, .. }) = opened.find(|it| !known.contains(it)) {
                    return Err(format!(
                        "a limit of this launch doesn't hold, and that wasn't known before it: {by}. \
                         Whoever manages this machine or this account has set it"
                    ));
                }
            }
            "flagSettings" => has_ours = true,
            _ => {
                return Err(format!(
                    "Claude loaded settings that it was told to leave out, {name}"
                ));
            }
        }
    }
    match has_ours {
        true => Ok(()),
        false => Err("Claude didn't load the settings that Meridian gave it".into()),
    }
}
