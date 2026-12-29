//! What is taken from the user's settings, and from the project's, for a Claude that loads none of them: what they forbid, and
//! what signs the user in.

use super::carried::Places;
use super::sandbox::{in_rule, managed_openings};
use crate::contract::{LaunchRequest, UserFiles};
use crate::sandbox::{Approvals, Axis, Carried, Enforcement, Opening, System, UserSetup};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Commands that sign the user in. Claude runs them itself, outside of the sandbox.
const HELPERS: [&str; 5] = [
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "proxyAuthHelper",
];

/// Variables that say who the user is and how to reach the model, by how they begin.
const SIGN_IN: &str = "ANTHROPIC_ AWS_ AZURE_ VERTEX_ CLAUDE_CODE_USE_ CLAUDE_CODE_SKIP_ CLAUDE_CODE_OAUTH_ \
    CLAUDE_CODE_CLIENT_ CLAUDE_CODE_CERT_ CLAUDE_CODE_API_ CLOUD_ML_REGION CLOUDSDK_ GOOGLE_ GCLOUD_ HTTP_PROXY HTTPS_PROXY \
    NO_PROXY http_proxy https_proxy no_proxy NODE_EXTRA_CA_CERTS SSL_CERT_";

/// Of those, the ones that name a file in which a command may stand.
const NAME_COMMANDS: [&str; 3] = [
    "AWS_CONFIG_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "GOOGLE_APPLICATION_CREDENTIALS",
];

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
    let cwd = &request.cwd;
    let mut project = cwd.display().to_string();
    if request.system == System::Windows {
        project = project.replace('\\', "/");
    }
    let project = &state["projects"][&project];
    let is_project_trusted = project["hasTrustDialogAccepted"] == true;
    let account = account.unwrap_or_else(|| files.home.join(".claude"));
    let account = (files.real)(&account);

    let managed = Path::new(match request.system {
        System::Linux => "/etc/claude-code",
        System::MacOs => "/Library/Application Support/ClaudeCode",
        System::Windows => r"C:\Program Files\ClaudeCode",
    });
    let mut opened = Vec::new();
    let mut all = vec![managed.join("managed-settings.json")];
    all.extend((files.names)(&managed.join("managed-settings.d"))?);
    for path in all {
        if path.extension().is_some_and(|it| it == "json") {
            opened.extend(managed_openings(&read(&path)?));
        }
    }

    let mut carried = Carried::default();
    if let Some(policy) = &request.sandbox {
        let is_root = |it: &&Path| {
            !(files.names)(&it.join(".git"))
                .unwrap_or_default()
                .is_empty()
        };
        let has_link = |it: &&Path| (files.text)(&it.join(".git")).is_ok_and(|it| !it.is_empty());
        let root = cwd.ancestors().find(|it| is_root(it) || has_link(it));
        let root = root.unwrap_or(cwd);
        let mut settings = nothing_forbidden();
        for source in sources(files, &account, cwd, root, is_project_trusted) {
            let found = read(&source.path)?;
            forbid(&mut settings, &found, &source, request.system);
            if source.may_sign_in {
                sign_in(&found, &source, &mut settings, &mut carried, &mut opened);
            }
        }
        // Claude takes these even where it loads no settings, and whatever runs outside of the sandbox gets them. Ours win, so
        // each is what it would be without.
        for (name, _) in state["env"].as_object().into_iter().flatten() {
            if !signs_in(name) {
                let value = (files.variable)(name).unwrap_or_default();
                settings["env"][name] = json!(value.display().to_string());
            }
        }
        let places = Places {
            files,
            account: &account,
            cwd,
            root,
            closed: &policy.deny_read,
            may_leave: project["hasClaudeMdExternalIncludesApproved"] == true,
        };
        carried.settings = settings;
        carried.instructions = places.instructions();
        carried.agents = places.agents();
    }
    Ok(UserSetup {
        is_project_trusted,
        account_dir: Some(account),
        opened,
        carried,
    })
}

/// The strongest first, since a rule with a `!` takes back what stands before it: so a project can't take back what the user
/// forbids.
fn sources(
    files: &UserFiles,
    account: &Path,
    cwd: &Path,
    root: &Path,
    is_trusted: bool,
) -> Vec<Source> {
    let source = |whose, directory: &Path, name: &str, base: &Path, may_sign_in| Source {
        whose,
        path: directory.join(name),
        base: base.into(),
        may_sign_in,
    };
    const LOCAL: &str = ".claude/settings.local.json";
    let mut all = vec![
        source("the project's local", cwd, LOCAL, cwd, is_trusted),
        source(
            "the project's",
            cwd,
            ".claude/settings.json",
            cwd,
            is_trusted,
        ),
        source("the user's", account, "settings.json", account, true),
    ];
    // Claude keeps the local ones at the root of the repository, or of its main checkout.
    let link = (files.text)(&root.join(".git")).unwrap_or_default();
    let main = link.strip_prefix("gitdir:").map(str::trim);
    let main = main.and_then(|it| it.split_once("/.git/worktrees/"));
    let main = main.map(|(main, _)| Path::new(main));
    // An agent may have written the link, and what is only forbidden does no harm.
    for (root, may_sign_in) in [(Some(root), is_trusted), (main, false)] {
        if let Some(root) = root.filter(|it| *it != cwd) {
            let whose = "the repository's local";
            all.insert(0, source(whose, root, LOCAL, cwd, may_sign_in));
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
    SIGN_IN.split_whitespace().any(|it| name.starts_with(it))
}

fn sign_in(
    settings: &Value,
    source: &Source,
    joined: &mut Value,
    carried: &mut Carried,
    opened: &mut Vec<Opening>,
) {
    let whose = source.whose;
    let mut runs = |what: String| {
        opened.push(Opening {
            axis: Axis::Sandbox,
            leaves: Enforcement::Reopened,
            only_under: Some(Approvals::Deny),
            by: format!("{what} in {whose} Claude settings, which signs the user in by a command outside of the sandbox"),
        });
    };
    for name in HELPERS {
        // The strongest came first.
        if settings[name].is_string() && joined[name].is_null() {
            joined[name] = settings[name].clone();
            runs(format!("`{name}`"));
        }
    }
    for (name, value) in settings["env"].as_object().into_iter().flatten() {
        let value = match value {
            Value::String(value) => value.clone(),
            other => other.to_string(),
        };
        if signs_in(name) && !carried.sign_in.iter().any(|(it, _)| it == name) {
            carried.sign_in.push((name.clone(), value));
            if NAME_COMMANDS.contains(&name.as_str()) {
                runs(format!("`env.{name}`"));
            }
        }
    }
}
