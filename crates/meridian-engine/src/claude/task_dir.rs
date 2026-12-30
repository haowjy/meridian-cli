//! What lets Claude's agent work in another directory than Claude starts in, and all that Claude loads settings from.

use crate::checkouts::{Checkouts, System, UserFiles};
use crate::contract::LaunchRequest;
use serde_json::{Value, json};
use std::fmt;
use std::path::{Component, Path, PathBuf};

pub(super) const MANAGED: &str = "the managed";
const USERS: &str = "the user's";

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
pub(super) struct Source {
    pub whose: &'static str,
    pub path: PathBuf,
    /// What its paths are relative to.
    pub base: PathBuf,
    pub may_sign_in: bool,
}

pub(super) fn read(files: &UserFiles, path: &Path) -> Result<Value, String> {
    let text = files.read(path)?;
    let text = match text.trim_start_matches('\u{feff}') {
        it if it.trim().is_empty() => "null",
        it => it,
    };
    serde_json::from_str::<Value>(text)
        .map_err(|error| format!("can't read {}: {error}", path.display()))
}

/// The settings of a Claude without a policy whose agent works in another directory than it starts in. Else it asks before each
/// edit there, also in `acceptEdits`. An allow rule would let it edit unasked in every mode, and `--add-dir` would load what is in there.
///
/// What is forbidden by its place in the first checkout comes along, for the same place in the other. An error where that can't be
/// told: then nothing is to be opened.
pub(super) fn settings(
    request: &LaunchRequest,
    files: &UserFiles,
    account: &Path,
    task_dir: &Path,
) -> Result<Value, String> {
    let checkouts = Checkouts::new(files, &request.cwd, task_dir)?;
    let cwd = (files.real)(&request.cwd);
    let further_in = cwd.strip_prefix(&checkouts.first).into_iter().flatten();
    // Joined with an empty path it would end in a slash.
    let same_place: PathBuf = checkouts.second.iter().chain(further_in).collect();
    let mut repeated = json!({
        "permissions": { "deny": [], "ask": [], "additionalDirectories": [task_dir] },
        "sandbox": { "filesystem": { "denyRead": [], "denyWrite": [] } },
    });
    let sources = sources(request, files, &cwd, &checkouts.first, account, false)?;
    // The user's own mean the same in a Claude that they start in the other checkout.
    for source in sources.iter().filter(|it| it.whose != USERS) {
        let found = read(files, &source.path)?;
        let unsure = |what: &dyn fmt::Display| {
            let path = source.path.display();
            format!(
                "can't tell what {what} in {path} forbids in {}",
                task_dir.display()
            )
        };
        // By the first ones, what we repeat doesn't count. No rule of ours can say what the last asks before.
        for name in [
            "/allowManagedPermissionRulesOnly",
            "/policyHelper",
            "/policyHelpers",
            "/sandbox/filesystem/ask",
        ] {
            let nothing = [Value::Null, json!(false), json!([])];
            if found.pointer(name).is_some_and(|it| !nothing.contains(it)) {
                return Err(unsure(&name));
            }
        }
        // Of the hooks, those that can refuse a call. Nothing of ours can make one's `if` count elsewhere.
        for event in ["PreToolUse", "PermissionRequest"] {
            let groups = found["hooks"][event].as_array().into_iter().flatten();
            let hooks = groups.filter_map(|it| it["hooks"].as_array()).flatten();
            for only_if in hooks.filter_map(|it| it["if"].as_str()) {
                if !matches!(reach(only_if, true, files, &checkouts), Reach::Both) {
                    return Err(unsure(&format!("a hook's `{only_if}`")));
                }
            }
        }
        for (list, closes) in [
            ("/permissions/deny", "/permissions/deny"),
            ("/permissions/ask", "/permissions/ask"),
            (
                "/sandbox/filesystem/denyRead",
                "/sandbox/filesystem/denyRead",
            ),
            (
                "/sandbox/filesystem/denyWrite",
                "/sandbox/filesystem/denyWrite",
            ),
            ("/sandbox/credentials/files", "/sandbox/filesystem/denyRead"),
        ] {
            let entries = match found.pointer(list) {
                None | Some(Value::Null) => continue,
                Some(it) => it.as_array().ok_or_else(|| unsure(&list))?,
            };
            for entry in entries {
                let text = entry.as_str().or(entry["path"].as_str());
                let text = text.ok_or_else(|| unsure(entry))?;
                let is_rule = list.starts_with("/permissions");
                let again = match reach(text, is_rule, files, &checkouts) {
                    Reach::Both | Reach::EachDirectory => continue,
                    // Such as `mask`, which hides a file and doesn't close it.
                    Reach::Moves if entry.is_object() && entry["mode"] != "deny" => {
                        return Err(unsure(entry));
                    }
                    Reach::Moves if is_rule => {
                        // Of a relative one, as if it began at the place of the file.
                        let rule = match text.split_once('(') {
                            Some((tool, path)) if !path.starts_with('/') => {
                                format!("{tool}(/{}", path.trim_start_matches("./"))
                            }
                            _ => text.into(),
                        };
                        json!(anchored(rule, &same_place, request.system))
                    }
                    Reach::Moves => json!(same_place.join(text)),
                    Reach::Unsure => return Err(unsure(entry)),
                };
                let list = repeated.pointer_mut(closes).and_then(Value::as_array_mut);
                list.into_iter().for_each(|it| it.push(again.clone()));
            }
        }
    }
    Ok(repeated)
}

/// Where an entry of a file of settings counts.
enum Reach {
    /// In both checkouts alike, or in neither.
    Both,
    /// A name, which a rule closes in the directory that the CLI starts in and in each that is opened. A hook's `if` means only the
    /// first.
    EachDirectory,
    /// At a place that is counted from the directory that the CLI starts in.
    Moves,
    /// It may close something in the first that it leaves open in the second.
    Unsure,
}

fn reach(text: &str, is_rule: bool, files: &UserFiles, checkouts: &Checkouts) -> Reach {
    let path = match text.split_once('(') {
        _ if !is_rule => text,
        Some((tool, path)) if WITH_PATHS.contains(&tool) => match path.strip_suffix(')') {
            Some(path) => path,
            None => return Reach::Unsure,
        },
        Some(("WebFetch", _)) => return Reach::Both,
        _ if checkouts.is_first_in(text) => return Reach::Unsure,
        _ => return Reach::Both,
    };
    // One with a `!` opens what another before it closed.
    if path.starts_with('!') || path.split(['/', '\\']).any(|it| it == "..") {
        return Reach::Unsure;
    }
    let whole = match (path.strip_prefix("~/"), path.strip_prefix('/')) {
        (Some(rest), _) => files.home.join(rest),
        _ if path.starts_with('~') => return Reach::Unsure,
        // There a single `/` begins at the place of the file.
        (_, Some(rest)) if is_rule && !rest.starts_with('/') => return Reach::Moves,
        (_, Some(rest)) if is_rule => PathBuf::from(rest),
        _ => PathBuf::from(path),
    };
    if !whole.has_root() {
        return match is_rule {
            // Claude counts it from the opened directory too, which may be further in or out than the one it starts in.
            true if path.contains('/') => Reach::Moves,
            true if cfg!(windows) && path.contains('\\') => Reach::Unsure,
            true => Reach::EachDirectory,
            false => Reach::Moves,
        };
    }
    let is_plain = |it: &Component| {
        let text = it.as_os_str().to_string_lossy();
        !text.contains(['*', '?', '[', ']', '{', '}', '\\'])
            || matches!(it, Component::Prefix(_) | Component::RootDir)
    };
    let mut parts = whole.components().peekable();
    let mut fixed = PathBuf::new();
    while let Some(part) = parts.next_if(is_plain) {
        fixed.push(part);
    }
    let rest: PathBuf = parts.collect();
    let holds_both = checkouts.first.starts_with(&fixed) && checkouts.second.starts_with(&fixed);
    let is_everything = fixed.parent().is_none();
    if rest.as_os_str() == "**" && (holds_both || is_everything) {
        return Reach::Both;
    }
    // On Windows a rule spells `C:/` as `//c/`: any such place may be the first.
    match fixed.is_absolute() && !checkouts.may_be_in_first(&fixed) {
        true => Reach::Both,
        false => Reach::Unsure,
    }
}

/// All that Claude would load settings from, the strongest first. Whoever takes some of them has to say which it leaves out.
pub(super) fn sources(
    request: &LaunchRequest,
    files: &UserFiles,
    cwd: &Path,
    root: &Path,
    account: &Path,
    is_trusted: bool,
) -> Result<Vec<Source>, String> {
    let source = |whose, path, may_sign_in| Source {
        whose,
        path,
        base: cwd.into(),
        may_sign_in,
    };
    let directory = Path::new(match request.system {
        System::Linux => "/etc/claude-code",
        System::MacOs => "/Library/Application Support/ClaudeCode",
        System::Windows => r"C:\Program Files\ClaudeCode",
    });
    let mut managed = vec![directory.join("managed-settings.json")];
    managed.extend((files.names)(&directory.join("managed-settings.d"))?);
    managed.retain(|it| it.extension().is_some_and(|it| it == "json"));
    // Of these the last one wins.
    let managed = managed.into_iter().rev();
    let mut all: Vec<_> = managed.map(|it| source(MANAGED, it, true)).collect();

    // Claude keeps the project's local ones at the root of the repository too, or of its main checkout.
    let link = files.read(&root.join(".git")).unwrap_or_default();
    let git = link.strip_prefix("gitdir:");
    let git = git.map(|it| (files.real)(&root.join(it.trim())));
    let main = git.as_deref().and_then(|it| it.parent()?.parent());
    let main = main
        .filter(|it| it.ends_with(".git"))
        .and_then(Path::parent);
    const LOCAL: &str = ".claude/settings.local.json";
    // An agent may have written the link, and what is only forbidden does no harm.
    for (root, may_sign_in) in [(main, false), (Some(root), is_trusted)] {
        if let Some(root) = root.filter(|it| *it != cwd) {
            let whose = "the repository's local";
            all.push(source(whose, root.join(LOCAL), may_sign_in));
        }
    }
    let shared = cwd.join(".claude/settings.json");
    all.extend([
        source("the project's local", cwd.join(LOCAL), is_trusted),
        source("the project's", shared, is_trusted),
        Source {
            whose: USERS,
            path: account.join("settings.json"),
            base: account.into(),
            may_sign_in: true,
        },
    ]);
    Ok(all)
}

/// A rule that means in our settings what it means in its own: there a single `/` begins at its base.
pub(super) fn anchored(rule: String, base: &Path, system: System) -> String {
    match rule.split_once('(') {
        Some((tool, path))
            if WITH_PATHS.contains(&tool) && path.starts_with('/') && !path.starts_with("//") =>
        {
            format!("{tool}({}{path}", in_rule(system, base))
        }
        _ => rule,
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
