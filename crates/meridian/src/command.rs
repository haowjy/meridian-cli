//! The commands that ask the daemon for something and print an answer. They print nothing themselves, since
//! an agent also gives them through its `meridian` tool.

mod args;
mod cancel;
mod config;
mod import;
mod lists;
mod message;
mod schema;
mod search;
mod session;
mod show;
mod spawn;
mod start;
mod thread;
mod wait;
mod work;

use crate::client::{Client, Preferences, program, unexpected};
pub use args::{Args, absolute, asks_for_help, asks_for_json, take_directory};
use meridian::plain::{aside, plain};
use meridian::transport::{ClientStream, Connection};
use meridian::wire::{ClientRequest, ClientResponse, Printed};
use meridian_engine::adapter::agy_tui;
use serde_json::json;
pub use start::{How, Reading, Start};
use std::io;
use std::pin::Pin;
use std::time::Duration;
pub use thread::{describe, how_to_continue, would_start};

/// What one module here has: its commands and their part of the usage.
pub struct Commands {
    usage: &'static str,
    /// Each by its words.
    parse: &'static [(&'static str, Parse)],
}

/// Reads what follows a command's words. An error is wrong usage.
type Parse = fn(Args, &mut Common) -> Result<Action, String>;

/// What a command does, once its arguments are read. It is told whether it is to answer in JSON.
pub type Action = Box<dyn for<'a> FnOnce(&'a mut Client, bool) -> Doing<'a>>;
type Doing<'a> = Pin<Box<dyn Future<Output = io::Result<Reply>> + 'a>>;

/// All of them, as the usage has them. An agent can give each through its `meridian` tool too.
const ALL: &[Commands] = &[
    spawn::COMMANDS,
    lists::COMMANDS,
    show::COMMANDS,
    wait::COMMANDS,
    message::COMMANDS,
    cancel::COMMANDS,
    Commands {
        usage: "
  Another machine that is trusted here (`hub list`) can be asked too: `spawn list --machine <machine>`. Its
  spawns are <machine>/<handle>, such as desk/p42, as `live` lists them,
  for spawn show, wait, cancel and done, message and attach. While it runs a spawn that you started from here,
  its name there means that spawn; once that has ended, it means what that machine has by it.

",
        parse: &[],
    },
    work::COMMANDS,
    config::COMMANDS,
    session::COMMANDS,
    search::COMMANDS,
    import::COMMANDS,
    schema::COMMANDS,
];

pub fn usage() -> String {
    ALL.iter().map(|it| it.usage).collect()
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
}

/// What a command has to say, and its exit code.
pub struct Reply {
    pub text: String,
    pub code: u8,
    /// Whoever gave the reports in it is to hear that they were printed.
    givers: Vec<Connection<ClientStream>>,
}

impl Reply {
    pub fn new(text: String, json: bool, code: u8) -> Self {
        let text = if json { text } else { plain(&text) };
        Self {
            text,
            code,
            givers: Vec::new(),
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
        let is_it = |(name, _): &&(&str, Parse)| {
            let length = name.split(' ').count();
            args.len() >= length && name.split(' ').eq(&args[..length])
        };
        let found = ALL.iter().flat_map(|it| it.parse).filter(is_it);
        // `spawn show` is no spawn.
        let found = found.max_by_key(|(name, _)| name.len());
        let Some((name, parse)) = found else {
            return Err(match args.first().map(String::as_str) {
                Some("work") => "it is `work list`",
                Some("session") => "it is `session log` or `session search`",
                Some("config") => "it is `config show`, `get`, `confirm` or `reload`",
                _ => "unknown command",
            }
            .to_owned());
        };
        let mut args = Args::new(args.split_off(name.split(' ').count()));
        // It asks a person, so only who runs it says that a program reads it.
        let prefers_json = preferences.json && *name != "config confirm";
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
        })
    }

    pub async fn perform(self, mut client: Client) -> io::Result<Reply> {
        client.machine = self.machine;
        (self.action)(&mut client, self.json).await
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

async fn done(client: &Client, request: ClientRequest) -> io::Result<()> {
    match client.ask(request).await? {
        ClientResponse::Done => Ok(()),
        other => Err(unexpected(&other)),
    }
}
