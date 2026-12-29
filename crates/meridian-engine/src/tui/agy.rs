//! Antigravity's TUI. It has no option for a plugin, a server or instructions, and remembers for good what `--add-dir` brings
//! into a conversation. So each launch has a directory in the place of the person's `~/.gemini`: links to all that is in
//! that one, and Meridian's plugin. A conversation is saved through the links, and opened by `agy` alone it has nothing of ours.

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
/// These must be there before the links are made: at its first start it would make them in the launch's directory, and what it
/// saves in them would be gone with that.
pub const LASTING: [&str; 2] = ["antigravity-cli", "config/projects"];
/// The directories that a launch has for itself, each with a link for everything that the person's has. In the last one is
/// the plugin.
pub const OWN: [&str; 3] = ["", "config", "config/plugins"];
/// Where the person's plugins may be.
pub const PLUGINS: [&str; 2] = ["config/plugins", "antigravity-cli/plugins"];
/// Python Meridian's is `meridian`, and may be there too.
pub const PLUGIN: &str = "meridian-next";
pub const SETTINGS: &str = "antigravity-cli/settings.json";
/// In `config`, and written anew by a rename. So what it saves in them replaces the link, and stays in the launch's directory.
pub const REPLACED: [&str; 2] = ["config.json", "mcp_config.json"];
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

    fn has_own_dir(&self) -> bool {
        true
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

/// The files of the plugin, by their paths in this directory of it. An agent reads there what doesn't fit into the rules.
pub fn plugin(directory: &Path, meridian: &str, prompt: Option<&str>) -> Vec<(PathBuf, String)> {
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
    let files = plugin_files(PLUGIN, &server).into_iter().chain(rules);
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

/// What one of [`REPLACED`] says beyond what `agy` writes into it by itself: which plugins there are, all of them on.
pub fn chosen(text: &str) -> Value {
    let mut chosen: Value = serde_json::from_str(text).unwrap_or_default();
    if let Some(all) = chosen.as_object_mut() {
        if let Some(plugins) = all.get_mut("plugins").and_then(Value::as_object_mut) {
            plugins.retain(|_, it| *it != json!({ "enabled": true }));
        }
        all.retain(|_, it| !matches!(it, Value::Object(it) if it.is_empty()));
        if all.is_empty() {
            return Value::Null;
        }
    }
    chosen
}
