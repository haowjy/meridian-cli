//! What lets Antigravity's agent read in another directory than it starts in.

use crate::checkouts::{Checkouts, System, UserFiles, check_path};
use crate::contract::LaunchRequest;
use crate::sandbox::{Carried, UserSetup};
use serde_json::{Value, json};
use std::path::Path;

/// Where agy keeps the user's settings, below the home. The second is where it keeps its own, with plugins too.
pub(super) const CONFIG: &str = ".gemini/config";
pub(super) const OWN: &str = ".gemini/antigravity-cli";

/// Empty is nothing.
pub(super) fn read_json(files: &UserFiles, path: &Path) -> Result<Value, String> {
    let text = files.read(path)?;
    let text = match text.trim() {
        "" => "null",
        text => text,
    };
    serde_json::from_str(text).map_err(|error| format!("can't read {}: {error}", path.display()))
}

/// Without a policy: the settings that let a command read in the directory that the agent works in, where the user has turned on
/// the sandbox that hides it. In the main checkout a command reads everything unasked in that mode, and writes nothing. In
/// another mode the file tools would read there what they ask about in the main checkout. The list that a launch gives takes the
/// place of theirs, so theirs is in it.
pub(super) fn read_setup(request: &LaunchRequest, files: &UserFiles) -> Result<UserSetup, String> {
    let mut setup = UserSetup::default();
    // Nobody tried it on Windows.
    let is_known = request.system != System::Windows;
    let Some(directory) = request.task_dir.as_ref().filter(|_| is_known) else {
        return Ok(setup);
    };
    let path = files.home.join(OWN).join("settings.json");
    // One that isn't JSON agy ignores too.
    let settings: Value = serde_json::from_str(&files.read(&path)?).unwrap_or_default();
    let is_unasked = settings["toolPermission"] == "proceed-in-sandbox";
    if settings["enableTerminalSandbox"] == true && is_unasked {
        check_closed(request, files, directory, (&path, &settings))?;
        let allowed = settings["permissions"]["allow"].as_array();
        let mut allowed = allowed.cloned().unwrap_or_default();
        allowed.push(json!(format!("read_file({})", directory.display())));
        setup.carried = Some(Carried {
            settings: json!({ "permissions": { "allow": allowed } }),
            ..Carried::default()
        });
    }
    Ok(setup)
}

/// That nothing which the person closed, or is asked about, may be in the main checkout. `agy` takes a relative path from there,
/// and in the worktree our rule would open what it closes.
fn check_closed(
    request: &LaunchRequest,
    files: &UserFiles,
    task_dir: &Path,
    own: (&Path, &Value),
) -> Result<(), String> {
    let checkouts = Checkouts::new(files, &request.cwd, task_dir)?;
    let unsure = |what: &str, path: &Path| {
        format!(
            "can't tell what {what} in {} closes in {}",
            path.display(),
            task_dir.display()
        )
    };
    let admin = Path::new(match request.system {
        System::MacOs => "/Library/Application Support/Antigravity/admin_settings.json",
        _ => "/etc/antigravity/admin_settings.json",
    });
    if !files.read(admin)?.trim().is_empty() {
        return Err(unsure("an administrator", admin));
    }
    let config = files.home.join(CONFIG);
    let mut paths = vec![config.join("config.json")];
    paths.extend((files.names)(&config.join("projects"))?);
    paths.retain(|it| it.extension().is_some_and(|it| it == "json"));
    let mut all = vec![(own.0.to_owned(), own.1.clone())];
    for path in paths {
        let found = read_json(files, &path)?;
        all.push((path, found));
    }
    for (path, settings) in &all {
        let mut entries = Vec::new();
        closed_in(settings, &mut entries);
        let is_clear = |entry: &&Value| {
            let rule = entry.as_str().and_then(|it| it.strip_suffix(')'));
            match rule.and_then(|it| it.split_once('(')) {
                Some(("read_file" | "write_file", path)) => {
                    let path = Path::new(path);
                    check_path(path).is_ok() && !checkouts.may_be_in_first(path)
                }
                // For all commands, `cat` isn't unasked, which our rule for the file tool rests on.
                Some(("command", text)) if !text.contains(char::is_alphanumeric) => false,
                Some((_, text)) => !checkouts.is_first_in(text),
                None => false,
            }
        };
        if let Some(entry) = entries.into_iter().find(|it| !is_clear(it)) {
            return Err(unsure(&entry.to_string(), path));
        }
    }
    Ok(())
}

/// All that a list named `deny` or `ask` has, wherever it is: each of agy's files has them somewhere else.
fn closed_in<'a>(settings: &'a Value, found: &mut Vec<&'a Value>) {
    match settings {
        Value::Object(all) => {
            for (name, value) in all {
                match (name.as_str(), value) {
                    ("deny" | "ask", Value::Null) => {}
                    ("deny" | "ask", Value::Array(entries)) => found.extend(entries),
                    ("deny" | "ask", other) => found.push(other),
                    _ => closed_in(value, found),
                }
            }
        }
        Value::Array(all) => all.iter().for_each(|it| closed_in(it, found)),
        _ => {}
    }
}
