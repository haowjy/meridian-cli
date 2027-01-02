//! Antigravity's TUI. It has no option for a plugin, a server or instructions, and remembers for good what `--add-dir` brings
//! into a conversation. So each launch has a directory in the place of the person's `~/.gemini`: links to all that is in
//! that one, and beside them Meridian's plugin. A conversation is saved through the links, and opened by `agy` alone it has nothing of ours.

mod talk;

use super::{Instructions, Tui, TuiRequest, utf8};
use crate::agy::rules::rules;
use crate::agy::{Agy, plugin_files, policy, server_rule, within};
use crate::policy::{Policy, PolicyHook, quoted};
use serde_json::{Map, Value, json};
use std::io;
use std::path::{Path, PathBuf};

pub use crate::agy::runner_marker;
pub use talk::{
    Answer, Call, End, Gift, Look, Mark, News, Open, Saved, Seen, Talk, WAKE, put_in, read_call,
    read_end,
};

/// Where it keeps all that is the person's, below their home.
pub use crate::agy::{PERSONS, SETTINGS};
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
/// It holds the lock `<ID>.lock` in there for the conversation on its screen, from the first prompt on.
pub const PRESENCE: &str = "antigravity-cli/presence";

/// It writes each conversation to a database `<ID>.db` in there, as it goes.
pub const CONVERSATIONS: &str = "antigravity-cli/conversations";
/// On macOS and Windows each `agy` with a server of its own leaves a file in there that says how to reach it. On Linux it doesn't.
pub const SERVERS: &str = "antigravity-cli/daemon";
/// Whoever starts `agy` can choose by this what its server takes for a token. It hands the variable on to nothing that it runs.
pub const TOKEN_FOR_SERVER: &str = "ANTIGRAVITY_SERVER_CSRF_TOKEN";
/// What [`message`] needs of it: its server's address and token.
pub const WAY_IN: [&str; 2] = ["ANTIGRAVITY_LS_ADDRESS", "ANTIGRAVITY_CSRF_TOKEN"];

const SERVER: &str = "meridian";
/// How long the hook may take. Its program gives up by itself long before.
const HOOK_LIMIT_SECS: u64 = 5;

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
        args.extend(policy::args(request.policy));
        args.extend_from_slice(request.passed);
        if request.has_prompt {
            // agy has no conversation until somebody writes, so this line starts one and the prompt goes along.
            const FIRST_LINE: &str = "[Meridian] Begin with the prompt that comes with this line.";
            args.extend(["--prompt-interactive", FIRST_LINE].map(str::to_owned));
        }
        Ok(args)
    }

    fn split_permissions(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        let mut other = Vec::new();
        let mut perms = Vec::new();
        let mut args = passed.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                other.push(arg.clone());
                other.extend(args.cloned());
                break;
            }
            let (name, value) = option(arg).unwrap_or_default();
            match name {
                "mode" => {
                    perms.push(arg.clone());
                    if value.is_none()
                        && let Some(next) = args.next()
                    {
                        perms.push(next.clone());
                    }
                }
                // `--dangerously-skip-permissions` disables `--sandbox` in agy, so `--sandbox` must keep Meridian from adding it.
                "dangerously-skip-permissions" | "sandbox" => perms.push(arg.clone()),
                _ => other.push(arg.clone()),
            }
        }
        (other, perms)
    }

    fn own_permissions(&self, passed: &[String]) -> Option<Map<String, Value>> {
        (!self.split_permissions(passed).1.is_empty()).then(Map::new)
    }

    fn instructions(&self) -> Option<Instructions> {
        Some(Instructions::InOwnDir)
    }

    /// Not what opens another conversation or begins a turn, nor settings: a spawn has its own, which hold it to its limits.
    fn headless_args(&self, passed: &[String]) -> (Vec<String>, Vec<String>) {
        let mut kept = Vec::new();
        let mut dropped = Vec::new();
        let mut args = passed.iter();
        while let Some(arg) = args.next() {
            if arg == "--" {
                kept.push(arg.clone());
                kept.extend(args.cloned());
                break;
            }
            let (name, value) = option(arg).unwrap_or_default();
            match name {
                "i" | "prompt-interactive" | "settings" | "conversation" | "resume" | "r"
                    if value.is_none() =>
                {
                    dropped.push(arg.clone());
                    args.next();
                }
                "i" | "prompt-interactive" | "settings" | "conversation" | "resume" | "r" | "c"
                | "continue" => dropped.push(arg.clone()),
                _ => kept.push(arg.clone()),
            }
        }
        (kept, dropped)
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
/// `registered` is the person's [`REGISTERED`], if they have one. `hook`: what `meridian` is given before each call of the model. No other plugin may have this `name`, wherever it is from: of two
/// `agy` drops one, without a word.
pub fn files(
    launch: &Path,
    name: &str,
    meridian: &str,
    prompt: Option<&str>,
    registered: Option<&Path>,
    hook: &[&str],
    (policy, policy_hook): (&Policy, Option<&PolicyHook>),
) -> Vec<(PathBuf, String)> {
    let plugins = launch.join(OURS);
    let path = |it: &Path| json!([{ "path": it }]);
    let mut names = json!({ "entries": path(&plugins) });
    if let Some(theirs) = registered {
        names["inherits"] = path(theirs);
    }
    let mut files = plugin(&plugins.join(PLUGIN), name, meridian, prompt);
    let command = std::iter::once(meridian).chain(hook.iter().copied());
    let command = command
        .map(|it| quoted(it, cfg!(windows)))
        .collect::<Vec<_>>()
        .join(" ");
    let hook = json!([{ "type": "command", "command": command, "timeout": HOOK_LIMIT_SECS }]);
    let mut hooks = json!({ PLUGIN: { "PreInvocation": hook } });
    if let Some(decides) = policy::hook(policy, policy_hook) {
        hooks[policy::HOOK_NAME] = json!({ "PreToolUse": decides });
    }
    files.push((plugins.join(PLUGIN).join("hooks.json"), hooks.to_string()));
    files.push((launch.join(REGISTERED), names.to_string()));
    files
}

/// The conversation that these arguments open.
pub fn opened(args: &[String]) -> Option<&String> {
    args.iter().skip_while(|it| *it != "--conversation").nth(1)
}

/// The arguments with which `agy` gives a running one, whose [`WAY_IN`] it has, a message for this conversation. It begins a turn with that
/// unless one runs there.
pub fn message<'a>(native_id: &'a str, text: &'a str) -> [&'a str; 4] {
    ["agentapi", "send-message", native_id, text]
}

/// The [`WAY_IN`] to this process, if that is whose file it is.
pub fn way_in(file: &str, process: u32) -> Option<[String; 2]> {
    let file: Value = serde_json::from_str(file).ok()?;
    let token = file["csrfToken"].as_str()?.to_owned();
    let is_its = file["pid"].as_u64() == Some(process.into());
    is_its.then_some([address(file["httpPort"].as_u64()?), token])
}

/// Whether a variable is about the server of an `agy` that runs already, or is to become its secret.
pub fn is_of_a_running_one(variable: &str) -> bool {
    variable == TOKEN_FOR_SERVER || WAY_IN.contains(&variable)
}

pub fn address(port: u64) -> String {
    format!("localhost:{port}")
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
    // `agy` hands on all of its environment to the server.
    let prompt = prompt.filter(|it| !it.is_empty());
    let rules = prompt.map(|it| rules(it, directory));
    let rules = within(Path::new("rules"), rules.unwrap_or_default());
    let files = plugin_files(name, SERVER, &[meridian, "mcp"])
        .into_iter()
        .chain(rules);
    within(directory, files).collect()
}

/// These arguments with the rule by which its agent uses Meridian unasked, and with those that hold it to its policy. `agy` counts only
/// the last settings that it is given, and a list in them takes the place of the saved one. So what the person gave is in ours, and what
/// they `saved` where that has no list. `read` gives the text of a file that they named. The error is for the person.
pub fn with_settings(
    args: Vec<String>,
    saved: &str,
    policy: &Policy,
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
    let ours = server_rule(PLUGIN, SERVER);
    policy::add_rule(&mut settings, &saved, "allow", ours)?;
    policy::add_settings(&mut settings, &saved, policy)?;
    let ours = ["--settings".to_owned(), Value::from(settings).to_string()];
    Ok(ours.into_iter().chain(others).collect())
}
