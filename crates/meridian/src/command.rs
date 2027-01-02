//! The commands that ask the daemon for something and print an answer. They print nothing themselves, since
//! an agent also gives them through its `meridian` tool.

mod args;
mod cancel;
mod check;
mod config;
mod import;
mod lists;
mod message;
mod old;
mod schema;
mod session;
mod show;
mod skills;
mod spawn;
mod start;
mod subagents;
mod thread;
mod wait;
mod work;

use crate::client::{Client, Preferences, program, unexpected};
pub use args::{Args, absolute, asks_for_help, asks_for_json, take_directory};
use meridian::limits::is_variable;
use meridian::plain::{aside, plain};
use meridian::transport::{ClientStream, Connection};
use meridian::wire::{ClientRequest, ClientResponse, Printed};
use meridian_engine::adapter::agy_tui;
use serde_json::json;
pub use start::{Reading, Start, read_how};
use std::io;
use std::pin::Pin;
use std::time::Duration;
pub use thread::{describe, how_to_continue, would_start};

/// One command or subcommand: its words, one-line summary, full help text, and parser.
pub struct Entry {
    pub name: &'static str,
    pub summary: &'static str,
    pub usage: &'static str,
    pub parse: Parse,
}

/// What a command was called in Python Meridian. It works for one release, no list has it, and after its answer it says what replaces it.
pub struct OldName {
    pub name: &'static str,
    /// The new command, or why there is none.
    pub instead: &'static str,
    pub parse: Parse,
}

/// Reads what follows a command's words. An error is wrong usage.
type Parse = fn(Args, &mut Common) -> Result<Action, String>;

/// What a command does, once its arguments are read. It is told whether it is to answer in JSON.
pub type Action = Box<dyn for<'a> FnOnce(&'a mut Client, bool) -> Doing<'a>>;
type Doing<'a> = Pin<Box<dyn Future<Output = io::Result<Reply>> + 'a>>;

/// All of them, as the usage has them. An agent can give each through its `meridian` tool too.
const ALL: &[&[Entry]] = &[
    spawn::COMMANDS,
    lists::COMMANDS,
    subagents::COMMANDS,
    show::COMMANDS,
    wait::COMMANDS,
    message::COMMANDS,
    cancel::COMMANDS,
    work::COMMANDS,
    config::COMMANDS,
    session::COMMANDS,
    import::COMMANDS,
    check::COMMANDS,
    schema::COMMANDS,
    skills::COMMANDS,
];

const OLD: &[&[OldName]] = &[old::SPAWN, check::OLD];

fn all_entries() -> impl Iterator<Item = &'static Entry> {
    ALL.iter().flat_map(|it| it.iter())
}

fn summary_line(entry: &Entry) -> String {
    format!("  meridian-next {:<18} {}\n", entry.name, entry.summary)
}

fn begins_with(args: &[String], name: &str) -> bool {
    let length = name.split(' ').count();
    args.len() >= length && name.split(' ').eq(&args[..length])
}

/// The command that these arguments begin with. `spawn show` is no spawn.
fn named(args: &[String]) -> Option<&'static Entry> {
    all_entries()
        .filter(|it| begins_with(args, it.name))
        .max_by_key(|it| it.name.len())
}

fn old_name(args: &[String]) -> Option<&'static OldName> {
    OLD.iter()
        .flat_map(|it| it.iter())
        .filter(|it| begins_with(args, it.name))
        .max_by_key(|it| it.name.len())
}

/// What that command is called.
pub fn name_of(args: &[String]) -> Option<&'static str> {
    let old = old_name(args).map(|it| it.name);
    old.or_else(|| named(args).map(|it| it.name))
}

impl OldName {
    fn note(&self) -> String {
        let (name, instead) = (self.name, self.instead);
        format!("`{name}` is an old name that goes with the next release. Instead: {instead}")
    }
}

/// One line per command, for top-level `-h`.
pub fn summary_lines() -> String {
    all_entries().map(summary_line).collect()
}

/// Scoped help for `<command> [subcommand] -h`. Returns `None` for top-level `-h`.
pub fn help_for(args: &[String]) -> Option<String> {
    let words: Vec<&str> = args
        .iter()
        .take_while(|it| !it.starts_with('-'))
        .map(String::as_str)
        .collect();
    if words.is_empty() {
        return None;
    }
    if let Some(old) = old_name(args) {
        let new: Vec<_> = old.instead.split(' ').map(str::to_owned).collect();
        let usage = named(&new).map_or("", |it| it.usage.trim_end());
        return Some(format!("{}\n\n{usage}", old.note()).trim_end().to_owned());
    }
    if let Some(entry) = named(args) {
        let mut text = entry.usage.trim_end().to_owned();
        let prefix = format!("{} ", entry.name);
        let subs: Vec<_> = all_entries()
            .filter(|it| it.name.starts_with(&prefix))
            .collect();
        if !subs.is_empty() {
            text += "\n\nSubcommands (`meridian-next <command> -h`):\n";
            for sub in subs {
                text += &summary_line(sub);
            }
            text.pop();
        }
        return Some(text);
    }
    let prefix = format!("{} ", words.join(" "));
    let group: Vec<_> = all_entries()
        .filter(|it| it.name.starts_with(&prefix))
        .collect();
    match group.as_slice() {
        [] => None,
        [only] => Some(only.usage.trim_end().to_owned()),
        many => {
            let mut text = String::from("Subcommands (`meridian-next <command> -h`):\n");
            for entry in many {
                text += &summary_line(entry);
            }
            text.pop();
            Some(text)
        }
    }
}

/// Goes last, for the commands listed before it.
pub const JSON_USAGE: &str = "\
--json prints one JSON object, and an error as {\"error\": {\"code\", \"message\"}}.
What follows a lone -- is taken as it is, such as a message that begins with --.";

const DONE: u8 = 0;
const FAILED: u8 = 1;
const UNFINISHED: u8 = 3;

pub fn error_json(code: &str, message: &str) -> String {
    json!({ "error": { "code": code, "message": message } }).to_string()
}

/// The options that a command doesn't have to read itself, and what they are without one.
pub struct Common {
    /// The machine that is asked.
    pub machine: Option<String>,
    /// How long `spawn wait` waits.
    pub wait: Duration,
}

pub struct Command {
    action: Action,
    machine: Option<String>,
    pub json: bool,
    /// Of an old name.
    note: Option<String>,
}

/// What a command has to say, and its exit code.
pub struct Reply {
    pub text: String,
    pub code: u8,
    /// Whoever gave the reports in it is to hear that they were printed.
    givers: Vec<Connection<ClientStream>>,
    /// For stderr, once the text is out: what reads the first lines of both gets the answer.
    pub note: Option<String>,
}

impl Reply {
    pub fn new(text: String, json: bool, code: u8) -> Self {
        let text = if json { text } else { plain(&text) };
        Self {
            text,
            code,
            givers: Vec::new(),
            note: None,
        }
    }

    /// Once the agent has the text for good. Without this the reports in it come again.
    pub async fn confirm(self) {
        for mut giver in self.givers {
            let _ = giver.send(&Printed {}).await;
        }
    }
}

impl Command {
    pub fn parse(mut args: Vec<String>, preferences: &Preferences) -> Result<Self, String> {
        let old = old_name(&args);
        let found = old.map(|it| (it.name, it.parse));
        let found = found.or_else(|| named(&args).map(|it| (it.name, it.parse)));
        let Some((name, parse)) = found else {
            return Err(match args.first().map(String::as_str) {
                Some("work") => "it is `work list`",
                Some("session") => "it is `session log`",
                Some("config") => "it is `config show`, `get`, `confirm` or `reload`",
                _ => "unknown command",
            }
            .to_owned());
        };
        let mut args = Args::new(args.split_off(name.split(' ').count()));
        // It asks a person, so only who runs it says that a program reads it.
        let prefers_json = preferences.json && name != "config confirm";
        let json = args.flag("--json") || prefers_json;
        let mut common = Common {
            machine: args.value("--machine")?,
            wait: preferences.wait,
        };
        let action = parse(args, &mut common)?;
        Ok(Self {
            action,
            machine: common.machine,
            json,
            note: old.map(OldName::note),
        })
    }

    pub async fn perform(self, mut client: Client) -> io::Result<Reply> {
        client.machine = self.machine;
        let from_mcp = client.origin.from_mcp;
        let mut reply = (self.action)(&mut client, self.json).await?;
        reply.note = self.note;
        // An agent sees no stderr of its tool.
        if from_mcp
            && !self.json
            && let Some(note) = reply.note.take()
        {
            reply.text = format!("{}\n\n{note}", reply.text).trim_start().to_owned();
        }
        Ok(reply)
    }
}

fn action(perform: impl AsyncFnOnce(&mut Client, bool) -> io::Result<Reply> + 'static) -> Action {
    Box::new(move |client, json| Box::pin(async move { perform(client, json).await }))
}

/// A command that is one question and one answer. The response has to be `$answer`, and `$text` says what that holds to a
/// person. JSON has it as it came.
macro_rules! question {
    ($request:expr, $answer:ident, $text:expr) => {{
        let request = $request;
        $crate::command::action(async move |client, json| match client.ask(request).await? {
            meridian::wire::ClientResponse::$answer(it) => {
                let text = match json {
                    true => serde_json::json!(it).to_string(),
                    false => $text(&it),
                };
                Ok($crate::command::Reply::new(
                    text,
                    json,
                    $crate::command::DONE,
                ))
            }
            other => Err($crate::client::unexpected(&other)),
        })
    }};
}
pub(crate) use question;

/// To whoever watches. An agent sees no stderr of its tool, so it gets them with the answer; JSON has them.
fn say_warnings(client: &Client, warnings: &[String], json: bool) -> String {
    let lines = warnings.iter().map(|it| format!("Warning: {it}"));
    match (client.origin.from_mcp, json) {
        (true, true) => String::new(),
        (true, false) => lines.map(|it| it + "\n").collect(),
        (false, _) => {
            lines.for_each(|it| aside(&plain(&it)));
            String::new()
        }
    }
}

/// This command's own, for the agent it starts.
pub fn environment() -> Vec<(String, String)> {
    let env = std::env::vars_os().filter_map(|(name, value)| {
        let name = name.into_string().ok()?;
        // Only what that `agy` itself runs may reach it.
        if agy_tui::is_of_a_running_one(&name) {
            return None;
        }
        let Ok(value) = value.into_string() else {
            aside(&format!(
                "{}: {name} isn't UTF-8, so the agent runs without it",
                program()
            ));
            return None;
        };
        Some((name, value))
    });
    env.collect()
}

/// The same with what was given by `--env` over it.
pub fn environment_with(given: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut env = environment();
    env.retain(|(name, _)| !given.iter().any(|it| is_variable(name, &it.0)));
    env.extend(given);
    env
}

async fn done(client: &Client, request: ClientRequest) -> io::Result<()> {
    match client.ask(request).await? {
        ClientResponse::Done => Ok(()),
        other => Err(unexpected(&other)),
    }
}
