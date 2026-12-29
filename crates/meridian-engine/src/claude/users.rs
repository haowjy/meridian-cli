//! What is taken from the user's settings, and from the project's, for a Claude that loads none of them: what they forbid, and
//! what signs the user in.

use super::carried::{Catalog, Forbidden, Places};
use super::sandbox::{in_rule, join, managed_openings};
use crate::contract::{LaunchRequest, SHELL_FILES, UserFiles};
use crate::sandbox::{Approvals, Axis, Carried, Enforcement, Opening, Sandbox, System, UserSetup};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Commands that sign the user in. Claude runs them itself, outside of the sandbox.
const HELPERS: [&str; 5] = [
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "proxyAuthHelper",
];

/// Variables that say who the user is and how to reach the model, by how they begin.
const SIGN_IN: &str = "ANTHROPIC_ AWS_ AZURE_ VERTEX_ CLAUDE_CODE_SKIP_BEDROCK_ CLAUDE_CODE_SKIP_VERTEX_ \
    CLAUDE_CODE_SKIP_FOUNDRY_ CLAUDE_CODE_SKIP_ANTHROPIC_ CLAUDE_CODE_OAUTH_ CLAUDE_CODE_CLIENT_ CLAUDE_CODE_CERT_ \
    CLAUDE_CODE_API_ CLOUD_ML_REGION CLOUDSDK_ GOOGLE_ GCLOUD_ HTTP_PROXY HTTPS_PROXY NO_PROXY http_proxy https_proxy \
    no_proxy NODE_EXTRA_CA_CERTS SSL_CERT_";

/// Each turns on a provider that signs in by its own files or programs, such as `credential_process` in `~/.aws/config`.
const PROVIDERS: [&str; 6] = [
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_GATEWAY",
];

/// Leads to plugins, which Claude loads though it loads no settings. Their hooks run outside of the sandbox and may approve
/// anything.
pub(super) const PLUGINS: &str = "CLAUDE_CODE_PLUGIN_DIRS";

/// With it a command writes wherever the user may, whatever the settings say of the sandbox.
pub(super) const SCRUB: &str = "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB";

/// None of these may reach a Claude with a policy from anywhere.
pub(super) const OPENERS: [&str; 2] = [PLUGINS, SCRUB];

/// What Claude runs for a command, and what is loaded into it. Whatever is in one of these runs before the sandbox is there, so
/// it is always what the host gives, also where a file of the user's changes after we read it. Beside each what does the same
/// as none, for a host that has none.
const RUNNERS: [(&str, &str); 16] = [
    ("PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"),
    ("SHELL", ""),
    ("CLAUDE_CODE_SHELL", ""),
    (PREFIX, ""),
    ("CLAUDE_CODE_USE_POWERSHELL_TOOL", ""),
    // A bash that is given `SHELLOPTS=xtrace` runs what stands in it. `SHELLOPTS` itself can't be set to nothing: a script would
    // hand its own options on to all that it calls.
    ("PS4", "+ "),
    ("LD_PRELOAD", ""),
    ("LD_AUDIT", ""),
    ("LD_LIBRARY_PATH", ""),
    // With a locale of its own, glibc loads a library for its characters.
    ("GCONV_PATH", ""),
    ("LOCPATH", ""),
    ("DYLD_INSERT_LIBRARIES", ""),
    ("DYLD_LIBRARY_PATH", ""),
    ("DYLD_FRAMEWORK_PATH", ""),
    ("DYLD_VERSIONED_LIBRARY_PATH", ""),
    ("DYLD_VERSIONED_FRAMEWORK_PATH", ""),
];

/// A program that Claude puts before each command.
const PREFIX: &str = "CLAUDE_CODE_SHELL_PREFIX";

const MANAGED: &str = "the managed";

/// The tools whose rules name a path. In another's, a `/` at the beginning is a program's.
const WITH_PATHS: [&str; 8] = [
    "Read",
    "Edit",
    "Write",
    "NotebookEdit",
    "MultiEdit",
    "Glob",
    "Grep",
    "Cd",
];

/// A file of settings.
struct Source {
    whose: &'static str,
    path: PathBuf,
    /// What its paths are relative to.
    base: PathBuf,
    may_sign_in: bool,
}

pub(super) fn read_setup(
    request: &LaunchRequest,
    files: &UserFiles,
    account: Option<PathBuf>,
) -> Result<UserSetup, String> {
    let read = |path: &Path| read(files, path);
    let Some(Sandbox {
        policy, temp_dir, ..
    }) = &request.sandbox
    else {
        // Claude reads the user's own settings itself.
        let task_dir = request.task_dir.as_deref();
        let settings = task_dir.map(|it| open_task_dir(request, files, it));
        return Ok(UserSetup {
            carried: settings.transpose()?.map(|settings| Carried {
                settings,
                ..Carried::default()
            }),
            ..UserSetup::default()
        });
    };
    let beside = account.clone().unwrap_or_else(|| files.home.into());
    let account = account.unwrap_or_else(|| files.home.join(".claude"));
    let account = (files.real)(&account);
    // Its place of old, which Claude still prefers.
    let mut state = read(&account.join(".config.json"))?;
    if state.is_null() {
        state = read(&beside.join(".claude.json"))?;
    }
    // Claude asks the system where it is, which only on Windows says it as it was given.
    let cwd = &(files.real)(&request.cwd);
    let project = match request.system {
        System::Windows => request.cwd.display().to_string().replace('\\', "/"),
        _ => cwd.display().to_string(),
    };
    let project = &state["projects"][&project];
    let is_project_trusted = project["hasTrustDialogAccepted"] == true;

    let directory = Path::new(match request.system {
        System::Linux => "/etc/claude-code",
        System::MacOs => "/Library/Application Support/ClaudeCode",
        System::Windows => r"C:\Program Files\ClaudeCode",
    });
    let mut all = vec![directory.join("managed-settings.json")];
    all.extend((files.names)(&directory.join("managed-settings.d"))?);
    all.retain(|it| it.extension().is_some_and(|it| it == "json"));
    // Claude joins them before anything counts, and the last one wins.
    let mut managed = Value::Null;
    for path in all.iter().rev() {
        join(&mut managed, &read(path)?);
    }
    let mut setup = UserSetup {
        is_project_trusted,
        opened: managed_openings(&managed),
        account_dir: Some(account.clone()),
        carried: None,
    };
    let root = checkout_of(files, cwd);
    let mut settings = nothing_forbidden();
    let mut signing = vec![(MANAGED, managed)];
    // The strongest first, since a rule with a `!` takes back what stands before it: so a project can't take back what the user
    // forbids.
    let mut sources = of_project(files, cwd, root, is_project_trusted);
    sources.push(Source {
        whose: "the user's",
        path: account.join("settings.json"),
        base: account.clone(),
        may_sign_in: true,
    });
    for source in sources {
        let found = read(&source.path)?;
        forbid(&mut settings, &found, &source, request.system);
        if source.may_sign_in {
            signing.push((source.whose, found));
        }
    }
    signing.push(("the state of", json!({ "env": state["env"] })));
    let signing = sign_in(files, &signing);
    for (name, value) in signing.helpers {
        settings[name] = value;
    }
    // Claude takes the variables of its state even where it loads no settings, and whatever runs outside of the sandbox gets
    // them. Ours win, so each is what it would be without.
    let given = |name: &str, none: &str| match (files.variable)(name) {
        Some(value) => json!(value.display().to_string()),
        None => json!(none),
    };
    let names = state["env"].as_object().into_iter().flatten();
    let names = names.map(|(name, _)| name.as_str());
    let names = names.filter(|it| !signs_in(it)).map(|it| (it, ""));
    for (name, none) in names.chain(RUNNERS) {
        settings["env"][name] = given(name, none);
    }
    for name in SHELL_FILES.into_iter().chain(OPENERS) {
        settings["env"][name] = json!("");
    }
    // Here zsh looks for its files, and in `/` if it is told of nothing.
    let home = files.home.display().to_string();
    settings["env"]["HOME"] = given("HOME", &home);
    let elsewhere = (files.variable)("ZDOTDIR");
    let elsewhere = elsewhere.filter(|it| {
        let real = (files.real)(it);
        !policy.is_writable(&real) && !real.starts_with(temp_dir)
    });
    settings["env"]["ZDOTDIR"] = json!(elsewhere.map_or(home, |it| it.display().to_string()));

    let forbidden = settings["permissions"]["deny"].as_array();
    let forbidden = forbidden.into_iter().flatten().filter_map(Value::as_str);
    let forbidden = Forbidden::new(forbidden, request.system, files, cwd);
    let places = Places {
        files,
        account: &account,
        cwd,
        root,
        closed: &policy.deny_read,
        forbidden: &forbidden,
        may_leave: project["hasClaudeMdExternalIncludesApproved"] == true,
    };
    let catalog = Catalog::read(&places);
    setup.opened.extend(signing.opened);
    setup.carried = Some(Carried {
        settings,
        prompt: catalog.prompt(),
        subagents_prompt: catalog.for_subagents(request.system),
        sign_in: signing.variables,
        notes: signing.notes.into_iter().chain(catalog.notes).collect(),
    });
    Ok(setup)
}

fn read(files: &UserFiles, path: &Path) -> Result<Value, String> {
    let text = files.read(path)?;
    let text = match text.trim_start_matches('\u{feff}') {
        it if it.trim().is_empty() => "null",
        it => it,
    };
    serde_json::from_str::<Value>(text)
        .map_err(|error| format!("can't read {}: {error}", path.display()))
}

/// The root of the repository or worktree around a directory, or itself outside of one.
fn checkout_of<'a>(files: &UserFiles, directory: &'a Path) -> &'a Path {
    let has_git = |it: &&Path| {
        let git = it.join(".git");
        !(files.names)(&git).unwrap_or_default().is_empty()
            || files.read(&git).is_ok_and(|it| !it.is_empty())
    };
    directory.ancestors().find(has_git).unwrap_or(directory)
}

/// The settings of a Claude without a policy whose agent works in another directory than it starts in. Else it asks before each
/// edit there, also in `acceptEdits`. An allow rule would let it edit unasked in every mode, and `--add-dir` would load what is in there.
///
/// What the project forbids by its place in the main checkout comes along, for the same place in the other. An error where
/// that can't be told: then nothing is to be opened.
fn open_task_dir(
    request: &LaunchRequest,
    files: &UserFiles,
    task_dir: &Path,
) -> Result<Value, String> {
    let (cwd, task) = ((files.real)(&request.cwd), (files.real)(task_dir));
    let checkouts = [checkout_of(files, &cwd), checkout_of(files, &task)];
    let [root, there] = checkouts;
    let further_in = cwd.strip_prefix(root).into_iter().flatten();
    // Joined with an empty path it would end in a slash.
    let same_place: PathBuf = there.iter().chain(further_in).collect();
    let mut settings = nothing_forbidden();
    for source in of_project(files, &cwd, root, false) {
        let found = read(files, &source.path)?;
        let unsure = |what: &dyn fmt::Display| {
            let path = source.path.display();
            format!(
                "can't tell what {what} in {path} forbids in {}",
                task.display()
            )
        };
        // What it asks before, by a list that no rule of ours can say again.
        let asks = "/sandbox/filesystem/ask";
        if found.pointer(asks).is_some_and(|it| *it != json!([])) {
            return Err(unsure(&asks));
        }
        for list in [
            "/permissions/deny",
            "/permissions/ask",
            "/sandbox/filesystem/denyRead",
            "/sandbox/filesystem/denyWrite",
            "/sandbox/credentials/files",
        ] {
            let entries = match found.pointer(list) {
                None | Some(Value::Null) => continue,
                Some(it) => it.as_array().ok_or_else(|| unsure(&list))?,
            };
            for entry in entries {
                let text = entry.as_str().or(entry["path"].as_str());
                text.filter(|it| !names_one_place(it, files, checkouts))
                    .ok_or_else(|| unsure(entry))?;
            }
        }
        let base = same_place.clone();
        forbid(
            &mut settings,
            &found,
            &Source { base, ..source },
            request.system,
        );
    }
    settings["permissions"]["additionalDirectories"] = json!([task_dir]);
    Ok(settings)
}

/// Whether a rule or a path covers something in the first checkout by its whole path, and not the same in the second.
fn names_one_place(text: &str, files: &UserFiles, [here, there]: [&Path; 2]) -> bool {
    let whole = match text.split_once('(') {
        // There a single `/` begins at the place of the file.
        Some((tool, path)) if WITH_PATHS.contains(&tool) => match path.strip_prefix('/') {
            Some(path) if !path.starts_with('/') => return false,
            Some(path) => path,
            None => path,
        },
        _ => text,
    };
    let whole = whole.trim_end_matches(')');
    let whole = match whole.strip_prefix("~/") {
        Some(rest) => files.home.join(rest),
        None => PathBuf::from(whole),
    };
    if !whole.has_root() {
        return false;
    }
    let is_wild = |it: &Component| it.as_os_str().to_string_lossy().contains(['*', '?', '[']);
    if !whole.is_absolute() {
        // On Windows, where a rule spells `C:/` as `//c/`: any such place may be this one.
        return whole.components().nth(1).is_some_and(|it| !is_wild(&it));
    }
    let mut parts = whole.components().peekable();
    let mut fixed = PathBuf::new();
    while let Some(part) = parts.next_if(|it| !is_wild(it)) {
        fixed.push(part);
    }
    let covers_all_below = parts.peek().is_none_or(|it| it.as_os_str() == "**");
    [(files.real)(&fixed), fixed].iter().any(|fixed| {
        let covers_both = covers_all_below && there.starts_with(fixed);
        fixed.starts_with(here) || (here.starts_with(fixed) && !covers_both)
    })
}

/// The project's, the strongest first.
fn of_project(files: &UserFiles, cwd: &Path, root: &Path, is_trusted: bool) -> Vec<Source> {
    let source = |whose, directory: &Path, name: &str, may_sign_in| Source {
        whose,
        path: directory.join(name),
        base: cwd.into(),
        may_sign_in,
    };
    const LOCAL: &str = ".claude/settings.local.json";
    let mut all = vec![
        source("the project's local", cwd, LOCAL, is_trusted),
        source("the project's", cwd, ".claude/settings.json", is_trusted),
    ];
    // Claude keeps the local ones at the root of the repository, or of its main checkout.
    let link = files.read(&root.join(".git")).unwrap_or_default();
    let git = link.strip_prefix("gitdir:");
    let git = git.map(|it| (files.real)(&root.join(it.trim())));
    let main = git.as_deref().and_then(|it| it.parent()?.parent());
    let main = main
        .filter(|it| it.ends_with(".git"))
        .and_then(Path::parent);
    // An agent may have written the link, and what is only forbidden does no harm.
    for (root, may_sign_in) in [(Some(root), is_trusted), (main, false)] {
        if let Some(root) = root.filter(|it| *it != cwd) {
            let whose = "the repository's local";
            all.insert(0, source(whose, root, LOCAL, may_sign_in));
        }
    }
    all
}

/// The lists of what is forbidden, with nothing in them.
fn nothing_forbidden() -> Value {
    json!({
        "permissions": { "deny": [], "ask": [] },
        "sandbox": {
            "filesystem": { "denyRead": [], "denyWrite": [] },
            "network": { "deniedDomains": [] },
            "credentials": { "envVars": [] },
        },
    })
}

fn forbid(joined: &mut Value, settings: &Value, source: &Source, system: System) {
    let texts = |at: &str| {
        let list = settings.pointer(at).and_then(Value::as_array);
        let texts = list.into_iter().flatten().filter_map(Value::as_str);
        texts.map(str::to_owned).collect::<Vec<_>>()
    };
    let mut join = |at: &str, more: Vec<Value>| {
        let list = joined.pointer_mut(at).and_then(Value::as_array_mut);
        list.into_iter().for_each(|it| it.extend(more.clone()));
    };
    for at in ["/permissions/deny", "/permissions/ask"] {
        let rules = texts(at).into_iter();
        join(
            at,
            rules
                .map(|it| json!(anchored(it, source, system)))
                .collect(),
        );
    }
    let whole = |path: String| match path.starts_with(['/', '~']) {
        true => json!(path),
        false => json!(source.base.join(path)),
    };
    for name in ["denyRead", "denyWrite"] {
        let at = format!("/sandbox/filesystem/{name}");
        join(&at, texts(&at).into_iter().map(whole).collect());
    }
    let at = "/sandbox/network/deniedDomains";
    join(at, texts(at).into_iter().map(Value::from).collect());
    let named = |at: &str, field: &str| {
        let list = settings.pointer(at).and_then(Value::as_array);
        let names = list.into_iter().flatten();
        let names = names.filter_map(|it| it[field].as_str().map(str::to_owned));
        names.collect::<Vec<_>>()
    };
    // Claude refuses all of ours over one entry that it can't read.
    let hidden = named("/sandbox/credentials/files", "path").into_iter();
    join("/sandbox/filesystem/denyRead", hidden.map(whole).collect());
    let at = "/sandbox/credentials/envVars";
    let hidden = named(at, "name").into_iter();
    join(
        at,
        hidden
            .map(|it| json!({ "name": it, "mode": "deny" }))
            .collect(),
    );
}

/// A rule that means in our settings what it means in its own: there a single `/` begins at the place of that file.
fn anchored(rule: String, source: &Source, system: System) -> String {
    match rule.split_once('(') {
        Some((tool, path))
            if WITH_PATHS.contains(&tool) && path.starts_with('/') && !path.starts_with("//") =>
        {
            format!("{tool}({}{path}", in_rule(system, &source.base))
        }
        _ => rule,
    }
}

fn signs_in(name: &str) -> bool {
    PROVIDERS.contains(&name) || SIGN_IN.split_whitespace().any(|it| name.starts_with(it))
}

/// What signs the user in, of all that Claude would take it from, the strongest first.
struct SignIn {
    /// For our settings.
    helpers: Vec<(&'static str, Value)>,
    /// For the CLI's environment.
    variables: Vec<(String, String)>,
    opened: Vec<Opening>,
    /// For the person: what no longer reaches a helper or a command.
    notes: Vec<String>,
}

fn sign_in(files: &UserFiles, sources: &[(&str, Value)]) -> SignIn {
    let given = |name: &str| {
        (files.variable)(name)
            .unwrap_or_default()
            .display()
            .to_string()
    };
    let variables = || {
        sources.iter().flat_map(|(whose, settings)| {
            let all = settings["env"].as_object().into_iter().flatten();
            all.map(move |(name, value)| {
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                (*whose, name.as_str(), text)
            })
        })
    };
    let is_on =
        |value: &str| !["", "0", "false", "no", "off"].contains(&&*value.trim().to_lowercase());
    let provider = PROVIDERS.into_iter().find(|provider| {
        is_on(&given(provider))
            || variables().any(|(_, name, value)| name == *provider && is_on(&value))
    });
    let mut found = SignIn {
        helpers: Vec::new(),
        variables: Vec::new(),
        opened: Vec::new(),
        notes: Vec::new(),
    };
    // An agent may have written what such a command reads.
    let mut runs = |what: String| {
        found.opened.push(Opening {
            axis: Axis::Sandbox,
            leaves: Enforcement::Reopened,
            only_under: Some(Approvals::Deny),
            by: format!("{what}, which runs outside of the sandbox"),
            remedy: "Nothing has to be done if no agent can write what that command reads.".into(),
        });
    };
    for name in HELPERS {
        if let Some((whose, settings)) = sources.iter().find(|(_, it)| it[name].is_string()) {
            runs(format!(
                "`{name}` in {whose} Claude settings signs in by a command"
            ));
            found.helpers.push((name, settings[name].clone()));
        }
    }
    if let Some(name) = provider {
        runs(format!(
            "`{name}` is set, and that provider may sign in by a command that its own files name"
        ));
    }
    let is_dropped = |(whose, name, value): &(&str, &str, String)| {
        *name == PREFIX && *whose != MANAGED && *value != given(name)
    };
    if let Some((whose, ..)) = variables().find(is_dropped) {
        found.notes.push(format!(
            "`{PREFIX}` in {whose} Claude settings isn't used for an agent with limits. If you want it, set it in the environment \
             that Meridian gives the agent."
        ));
    }
    let mut left_out = BTreeSet::new();
    for (whose, name, value) in variables() {
        if signs_in(name) {
            if !found.variables.iter().any(|(it, _)| it == name) {
                found.variables.push((name.to_owned(), value));
            }
        } else if whose != MANAGED && value != given(name) {
            left_out.insert(format!("`{name}`"));
        }
    }
    if let Some((helper, _)) = found.helpers.first().filter(|_| !left_out.is_empty()) {
        let names = left_out.into_iter().collect::<Vec<_>>().join(", ");
        found.notes.push(format!(
            "The command in `{helper}`, which signs in to Claude, runs without what `env` in the Claude settings says of {names}: \
             an agent with limits doesn't get that. If the command needs it, set it in the environment that Meridian gives the \
             agent."
        ));
    }
    found
}
