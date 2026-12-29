//! Antigravity's TUI. It has no option for a plugin, a server or instructions, and remembers for good what `--add-dir` brings
//! into a conversation. So each launch has a directory in the place of the person's `~/.gemini`: links to all that is in
//! that one, and beside them Meridian's plugin. A conversation is saved through the links, and opened by `agy` alone it has nothing of ours.

use super::{Instructions, Tui, TuiRequest, utf8};
use crate::agy::rules::{Rest, rules};
use crate::agy::{Agy, plugin_files, server_rule, within};
use crate::sandbox::McpServer;
use serde_json::{Map, Value, json};
use std::io;
use std::path::{Path, PathBuf};

pub use crate::agy::runner_marker;

/// Where it keeps all that is the person's, below their home.
pub const PERSONS: &str = ".gemini";
/// What each start of `agy` leaves in the person's home. Where one is missing, it would set up the launch's directory in its place:
/// move what older versions kept elsewhere into that, and save the conversations there. [`SET_UP`] is such a start, without a turn,
/// a window or a sign-in.
pub const IS_SET_UP: [&str; 3] = [
    "antigravity-cli",
    "config/.migrated",
    "config/mcp_config.json",
];
pub const SET_UP: [&str; 1] = ["agents"];
/// The directories that it makes only once it needs them, for what the person installs, and gives a project. That has to last too, so
/// they are made before the links, and after what `agy` moves there.
pub const LASTING: [&str; 2] = ["config/plugins", "config/projects"];
/// The directories that a launch has for itself, each with a link for everything that the person's has but [`REGISTERED`].
pub const OWN: [&str; 2] = ["", "config"];
/// It names the directories with plugins that aren't in `config/plugins`: Meridian's, and all that the person's names.
pub const REGISTERED: &str = "config/plugins.json";
/// In the launch's directory. `agy` looks into this one for plugins.
pub const OURS: &str = ".meridian-next";
/// The directory of Meridian's plugin, by which `agy` names its server and knows whether it is turned off. It is the same in each chat,
/// as `agy` leaves a directory for each name of a server in the person's home. A plugin about Meridian that the person has is
/// called something else.
pub const PLUGIN: &str = "meridian-next-chat";
/// Where a plugin of the person's would stand in the way of that.
pub const INSTALLED: &str = "config/plugins/meridian-next-chat";
/// Where the person's plugins are turned on and off.
pub const CONFIG: &str = "config/config.json";
pub const SETTINGS: &str = "antigravity-cli/settings.json";
/// It holds the lock `<ID>.lock` in there for the conversation on its screen, from the first prompt on.
pub const PRESENCE: &str = "antigravity-cli/presence";

const SERVER: &str = "meridian";

impl Tui for Agy {
    /// Without what only the person's files say ([`with_settings`]).
    fn args(&self, request: &TuiRequest) -> Result<Vec<String>, &'static str> {
        for arg in request.passed {
            match option(arg).map(|it| it.0) {
                Some("gemini_dir") => {
                    return Err(
                        "Meridian gives agy a directory of its own by --gemini_dir, so it can't be given",
                    );
                }
                Some("server" | "remote-agent") => {
                    return Err(
                        "Meridian can't follow a conversation that another agy runs, so --server and --remote-agent can't \
                         be given",
                    );
                }
                _ => {}
            }
        }
        let directory = request.own_dir.ok_or("agy needs a directory of its own")?;
        let mut args = vec![
            format!("--gemini_dir={}", utf8(directory)?),
            // It couldn't be another's that knows nothing of this directory.
            "--no-server".to_owned(),
        ];
        let session = request.native_id.filter(|_| request.is_resume);
        let session = session.map(|id| ["--conversation", id]);
        let model = request.model.map(|model| ["--model", model]);
        let ours = session.into_iter().chain(model).flatten();
        args.extend(ours.map(str::to_owned));
        args.extend_from_slice(request.passed);
        Ok(args)
    }

    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::InOwnDir)
    }

    /// Not what opens another conversation or begins a turn, nor settings: a spawn has its own, which hold it to its limits.
    fn headless_args(&self, passed: &[String]) -> Vec<String> {
        let mut kept = Vec::new();
        let mut args = passed.iter();
        while let Some(arg) = args.next() {
            let (name, value) = option(arg).unwrap_or_default();
            match name {
                "i" | "prompt-interactive" | "settings" | "conversation" | "resume" | "r"
                    if value.is_none() =>
                {
                    args.next();
                }
                "i" | "prompt-interactive" | "settings" | "conversation" | "resume" | "r" | "c"
                | "continue" => {}
                _ => kept.push(arg.clone()),
            }
        }
        kept
    }
}

/// The name of an option, and its value if that is in the same argument. One dash is as good as two.
fn option(arg: &str) -> Option<(&str, Option<&str>)> {
    let named = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'))?;
    Some(match named.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (named, None),
    })
}

/// What Meridian puts into the launch's directory, with whole paths. An agent reads there what doesn't fit into the rules.
/// `registered` is the person's [`REGISTERED`], if they have one. No other plugin may have this `name`, wherever it is from: of two
/// `agy` drops one, without a word.
pub fn files(
    launch: &Path,
    name: &str,
    meridian: &str,
    prompt: Option<&str>,
    registered: Option<&Path>,
) -> Vec<(PathBuf, String)> {
    let plugins = launch.join(OURS);
    let path = |it: &Path| json!([{ "path": it }]);
    let mut names = json!({ "entries": path(&plugins) });
    if let Some(theirs) = registered {
        names["inherits"] = path(theirs);
    }
    let mut files = plugin(&plugins.join(PLUGIN), name, meridian, prompt);
    files.push((launch.join(REGISTERED), names.to_string()));
    files
}

/// Whether this [`CONFIG`] turns Meridian's plugin off. `agy` ignores one that isn't JSON too.
pub fn is_off(config: &str) -> bool {
    let config: Value = serde_json::from_str(config).unwrap_or_default();
    config["plugins"][PLUGIN]["enabled"] == false
}

fn plugin(
    directory: &Path,
    name: &str,
    meridian: &str,
    prompt: Option<&str>,
) -> Vec<(PathBuf, String)> {
    let server = McpServer {
        name: SERVER.to_owned(),
        program: meridian.into(),
        args: vec!["mcp".into()],
        // `agy` hands on all of its environment.
        variables: Vec::new(),
    };
    let prompt = prompt.filter(|it| !it.is_empty());
    let rules = prompt.map(|it| rules(it, &Rest::In(directory)).files);
    let rules = within(Path::new("rules"), rules.unwrap_or_default());
    let files = plugin_files(name, &server).into_iter().chain(rules);
    within(directory, files).collect()
}

/// These arguments with the rule by which its agent uses Meridian unasked. `agy` counts only the last settings that it is
/// given, and a list in them takes the place of the saved one. So what the person gave is in ours, and what they `saved` where
/// that has no list. `read` gives the text of a file that they named. The error is for the person.
pub fn with_settings(
    args: Vec<String>,
    saved: &str,
    read: impl Fn(&str) -> io::Result<String>,
) -> Result<Vec<String>, String> {
    let mut passed = None;
    let mut others = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match option(&arg) {
            Some(("settings", value)) => {
                let value = value.map(str::to_owned).or_else(|| args.next());
                passed = Some(value.ok_or("--settings needs a value")?);
            }
            _ => others.push(arg),
        }
    }
    let mut settings = match passed {
        None => Map::new(),
        Some(passed) => {
            let unread = |why: String| {
                format!(
                    "can't read the --settings for agy, which Meridian has to add a rule to: {why}"
                )
            };
            let text = match passed.trim_start().starts_with('{') {
                true => passed,
                false => read(&passed).map_err(|why| unread(format!("{passed}: {why}")))?,
            };
            serde_json::from_str(&text).map_err(|why| unread(why.to_string()))?
        }
    };
    // `agy` ignores one that isn't JSON too.
    let saved: Value = serde_json::from_str(saved).unwrap_or_default();
    let permissions = settings.entry("permissions").or_insert_with(|| json!({}));
    let permissions = permissions.as_object_mut();
    let permissions = permissions.ok_or("the `permissions` in --settings are no object")?;
    let allow =
        permissions
            .entry("allow")
            .or_insert_with(|| match &saved["permissions"]["allow"] {
                Value::Array(saved) => json!(saved),
                _ => json!([]),
            });
    let allow = allow.as_array_mut();
    let allow = allow.ok_or("`permissions.allow` in --settings is no list")?;
    allow.push(server_rule(PLUGIN, SERVER).into());
    let ours = ["--settings".to_owned(), Value::from(settings).to_string()];
    Ok(ours.into_iter().chain(others).collect())
}
