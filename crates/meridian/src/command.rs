//! The commands that ask the daemon for something and print an answer. They print nothing themselves, since
//! an agent also gives them through its `meridian` tool.

use crate::client::{Client, Preferences, program, unexpected};
use crate::confirm::confirm;
use crate::listing;
use meridian::limits::Audience;
use meridian::plain::{aside, plain};
use meridian::registry::describe as describe_operations;
use meridian::sandbox::read_for_agent;
use meridian::transport::{ClientStream, Connection, random_id};
use meridian::wire::{
    Accepted, Awaited, ChatReports, ClientRequest, ClientResponse, Continued, HELD_DAYS, HeldBack,
    HeldBecause, HeldUp, LastMessage, NewSpawn, Printed, RunsOn, SpawnFrom, SpawnRequest,
    SpawnView, Status, Task, ThreadRef, ThreadState, WaitEnd, duration, refusal,
};
use meridian_engine::adapter::{HarnessKind, agy_tui};
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Of the commands here, which an agent can give through its `meridian` tool too.
pub const USAGE: &str = "\
  meridian-next spawn --agent <name> | --skills <names> | --harness <name> | --fork [<handle>] | --from [<handle>]
                      --prompt <text> [options]
      Run an agent and print its report.
      --agent <name>               one of the project's agents, as Mars knows it: its instructions, model and
                                   harness. --harness and --model overrule the last two
      --skills <name>[,<name>...]  give it these skills of the project's too, with those that they bring along, or start one
                                   that has only them; repeatable, also -s: `spawn --skills testing --prompt \"...\"`
      --harness <name>             claude, codex, agy, pi or opencode
      --fork [<handle>]            a copy of this conversation, a spawn's or a chat's, or of your own: it knows all
                                   that was said there, and the original goes on undisturbed. It runs just as that
                                   does, so it takes no other agent, skills, harness, model, instructions, directory or --arg.
                                   With most harnesses it reads the conversation from the prompt cache; where it
                                   can't, a warning says so. An agent forks itself and its own spawns
      --from [<handle>]            start a new agent that is told where the work of this session, a spawn's or a chat's,
                                   stands: its status and report, its work item and directory, and how to look
                                   further. It gets nothing of the conversation. Without a handle it is your own.
                                   Repeatable: `spawn --from p3 --from desk/p7 --prompt \"Merge what they did\"`.
                                   The agent, harness and model that were asked for by name for the first one count here too,
                                   unless you name others; --agent \"\" is for none. From a session of another project or
                                   machine come only the references
      --prompt-file <path>         read the prompt from a file, or from stdin with -
      --system-prompt-file <path>  give the agent these instructions. Not with --agent or --skills, which bring their own
      --model <name>               which of the harness's models
      --program <path>             run this instead of the harness's own program
      --arg <argument>             pass this to it; repeatable
      --task-dir <path>            the directory it works in; by default yours if you are an agent, else the one you
                                   are in. It is told so: every CLI starts in the root of its project, which is
                                   yours if you are an agent, else that of the directory you are in, whatever
                                   --task-dir says. The root of a linked worktree is the main checkout
      --work <name>                the work item it is part of; by default yours
      --desc <text>                what it is for, in one line, for the lists
      --bg                         return at once. A spawn gets the report by itself once its turn has ended,
                                   and so does a chat, or with its person's next prompt. A person, or a chat in
                                   agy, gets it with `spawn wait`
      --continue <handle>          go on with an ended spawn, which becomes yours. It keeps its harness,
                                   directory and instructions
      --machine <machine>          run it on another machine that is trusted here (`hub list`), in the same place in
                                   this project, which needs the same `project.id` there, and with the environment
                                   of that user's login shell. It is one of your spawns here, by its handle here.
                                   Its files stay there. When it asks for a permission, this and `spawn wait` return
                                   with that, and `spawn answer` answers it. --task-dir with an absolute path names a
                                   directory there; that and --program are for a person only. An ended one goes on only there
  meridian-next spawn list [--view <recent|active|all>] [--limit <n>] [--global] [--work <name>]
                           [--status <status>]
      The latest spawns of this project, by default 20. --global lists every project's active ones.
  meridian-next live [--global] [--local | --machine <machine>] [--refresh] [--details]
      What runs now: this project's spawns and open chats, here and on the other machines that you trust
      (`hub list`). A project is the same one there when both have the same `[project] id` in meridian.toml.
      HEARD says how long ago a machine told of a row. Each machine is asked when you look, and one that
      takes longer than a moment is shown as last heard: --refresh waits for it. A note says why nothing new comes
      from one. [for <machine>] marks a spawn that runs here for another.
      Outside of any project it lists every project, of this machine alone.
      --global                     every project, on every machine
      --local                      only what runs on this machine
      --machine <machine>          only what runs on that machine
      A spawn that you started here and that another machine runs is in the list by its handle here, with that
      machine under MACHINE. It is left out by --local. `spawn show <handle>` says where it runs, too.
      --refresh                    wait until the others have answered, up to 10 seconds
      --details                    more about each
  meridian-next spawn show <handle> [--assignment <id>]
      How it stands: its report, or its text so far, and what it waits for. By default for the latest work it was
      given; a report that came to you names its own with --assignment.
  meridian-next spawn wait [<handle>] [--timeout <seconds>]
      Wait for the report of what it is working on now, by default `timeouts.wait_seconds`, 1800. Without a
      handle: for every report that you are owed. A spawn, or a chat in anything but agy, is given the reports of the spawns
      it started by itself, once its turn has ended, so waiting is for when you need one before you go on. That starts a
      turn, also when the prompt cache has expired. A report that you got from here doesn't come again. It also returns when the spawn asks for a permission that is yours to give, both
      with exit code 3. It cancels nothing and can be repeated. For a spawn on another machine all of this is the same. It also returns, once for each spawn and
      with exit code 3, when nothing has come from that machine for `timeouts.remote_unreachable_seconds`, 600:
      the spawn isn't over then, and `spawn show` says why and what to do.
  meridian-next spawn answer <handle> <request> (--allow | --deny [<why>])
      Answer a permission request, as `spawn show` names it. Unanswered it is declined after 4 minutes. A spawn's
      request comes to the agent that started it only if that one could do the same itself with nobody asked.
      All others are for the person.
  meridian-next message <handle> <text> [--wake] [--may-join=false]
  meridian-next message <handle> --wake --held <id>
      Tell it something. A working spawn reads it in its running execution, or after that with
      --may-join=false. An ended one starts again, but one that ran on another machine does so only by a
      command there. While it runs there, a message from here reaches it, by either of its names.
      One with nothing to do whose prompt cache has expired would read its whole conversation again at full
      price. Unless that is short (`idle.min_warm_tokens`) the message is refused with exit code 1, also while the
      spawn waits for its own, and only its text is kept. --wake sends it all the same, and wakes a cancelled
      spawn too. --held sends one that was kept, by the ID that the answer and `spawn show` give. `idle.wake` says
      when a message wakes a spawn by itself.
      A chat that is open gets a message as soon as it has nothing to do, or with its person's next prompt. While
      it is cold only the prompt brings it. --wake doesn't wait for that. After the person stopped its turn, or before
      their first prompt since it was opened, nothing but their prompt brings it, --wake or not. After 7 days without either the message
      has expired: it stays in `spawn show`, and only --held sends it. A chat that isn't open takes none.
  meridian-next spawn cancel <handle> [--give-up]
      End it and every spawn below it, and wait until they are gone. One on a machine that is away is cancelled
      once that is back. --give-up ends it here now. It may run on there: `spawn show` says until when.
  meridian-next spawn done <handle>
      Let it finish without waiting for its own spawns, which are cancelled, or background commands.

  Another machine that is trusted here (`hub list`) can be asked too: `spawn list --machine <machine>`. Its
  spawns are <machine>/<handle>, such as desk/p42, as `live` lists them,
  for spawn show, wait, cancel and done, message and attach. While it runs a spawn that you started from here,
  its name there means that spawn; once that has ended, it means what that machine has by it.

  meridian-next work list [--done]
      This project's work items, or with --done those that are finished.
  meridian-next standing [--work <name>]
      The standing orders for agents of this project, and the work item that you are on.
  meridian-next config show [--all]
      Every setting here: its value, where that comes from, and when a change of it applies.
  meridian-next config get <key>
  meridian-next config confirm
      Look at what this project's files say that counts only once its user has agreed: the variables in `[env]` of
      its meridian.toml, and what changed in mars.toml and `project.id` since a sandboxed agent has worked there. It
      shows them and asks, so it needs a terminal. For a person only. `docs/sandboxing.md` says why.
  meridian-next config reload [--dry-run] [--force]
      Read the files again, which otherwise happens within seconds. With a mistake in them the settings
      stay as they were. It confirms nothing. --dry-run only checks. --force has spawns whose prompt cache is
      still warm start by the new settings too, next time; nothing that runs is ended.
  meridian-next schema [<operation>]
      What the daemon can be asked for, as JSON Schema.
";

/// Goes last, for the commands listed before it.
pub const JSON_USAGE: &str = "\
--json prints one JSON object, and an error as {\"error\": {\"code\", \"message\"}}.
What follows a lone -- is taken as it is, such as a message that begins with --.";

const DONE: u8 = 0;
const FAILED: u8 = 1;
const UNFINISHED: u8 = 3;
/// What a cancel can take: 30 seconds to close, and cleaning up after.
const CANCEL_WAIT: Duration = Duration::from_secs(60);
const LISTED: usize = 20;

/// The options that take what follows them, whatever that looks like. An option that is added has to be here too.
const WITH_VALUE: &[&str] = &[
    "--agent",
    "--arg",
    "--assignment",
    "--ca-cert",
    "--continue",
    "--data-dir",
    "--desc",
    "--fingerprint",
    "--harness",
    "--held",
    "--kind",
    "--limit",
    "--listen",
    "--machine",
    "--may-join",
    "--model",
    "--program",
    "--prompt",
    "--prompt-file",
    "--retire-at",
    "--skills",
    "--status",
    "--system-prompt-file",
    "--task-dir",
    "--timeout",
    "--tls-cert",
    "--tls-key",
    "--token",
    "--ttl",
    "--uses",
    "--view",
    "--work",
];

/// The same, unless another option follows. `--name=value` works for both.
const MAY_HAVE_VALUE: &[&str] = &["--fork", "--from"];

pub fn asks_for_help(args: &[String]) -> bool {
    let mut args = Args::new(args.to_vec());
    args.flag("--help") || args.has_short_help()
}

/// Looked for before anything else is, so that a mistake in the rest is told as JSON too.
pub fn asks_for_json(args: &[String]) -> bool {
    Args::new(args.to_vec()).flag("--json")
}

pub fn error_json(code: &str, message: &str) -> String {
    json!({ "error": { "code": code, "message": message } }).to_string()
}

enum Arg {
    Word(String),
    Option { name: String, value: Option<String> },
}

/// Arguments, from which options are taken out one by one. What is left at the end is a mistake.
pub struct Args {
    args: Vec<Arg>,
    /// After a lone `--`.
    rest: Vec<String>,
}

impl Args {
    pub fn new(args: Vec<String>) -> Self {
        let mut left = args.into_iter().peekable();
        let mut args = Vec::new();
        while let Some(arg) = left.next() {
            if arg == "--" {
                break;
            }
            let arg = if arg == "-s" {
                "--skills".to_owned()
            } else {
                arg
            };
            args.push(match arg.split_once('=') {
                _ if !arg.starts_with("--") => Arg::Word(arg),
                Some((name, value)) => Arg::Option {
                    name: name.to_owned(),
                    value: Some(value.to_owned()),
                },
                None => Arg::Option {
                    value: match arg.as_str() {
                        name if WITH_VALUE.contains(&name) => left.next(),
                        name if MAY_HAVE_VALUE.contains(&name) => {
                            left.next_if(|it| !it.starts_with('-'))
                        }
                        _ => None,
                    },
                    name: arg,
                },
            });
        }
        Self {
            args,
            rest: left.collect(),
        }
    }

    fn take(&mut self, wanted: &str) -> Option<Option<String>> {
        let is_it = |arg: &Arg| matches!(arg, Arg::Option { name, .. } if name == wanted);
        let at = self.args.iter().position(is_it)?;
        match self.args.remove(at) {
            Arg::Option { value, .. } => Some(value),
            Arg::Word(_) => None,
        }
    }

    fn has_short_help(&self) -> bool {
        let mut args = self.args.iter();
        args.any(|arg| matches!(arg, Arg::Word(word) if word == "-h"))
    }

    /// One with a value is left, as a mistake.
    pub fn flag(&mut self, wanted: &str) -> bool {
        let is_it = |arg: &Arg| matches!(arg, Arg::Option { name, value: None } if name == wanted);
        let at = self.args.iter().position(is_it);
        at.map(|at| self.args.remove(at)).is_some()
    }

    pub fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        debug_assert!(WITH_VALUE.contains(&name), "{name}");
        let taken = self.take(name);
        let value = taken.map(|value| value.ok_or_else(|| format!("{name} needs a value")));
        value.transpose()
    }

    /// Of one that means something without a value too.
    fn optional_value(&mut self, name: &str) -> Option<Option<String>> {
        debug_assert!(MAY_HAVE_VALUE.contains(&name), "{name}");
        self.take(name)
    }

    /// The sessions that a new one is to start from.
    pub fn sources(&mut self) -> Vec<ThreadRef> {
        let all = std::iter::from_fn(|| self.optional_value("--from"));
        let all = all.map(|it| it.map_or(ThreadRef::Caller, ThreadRef::Thread));
        all.collect()
    }

    pub fn skills(&mut self) -> Result<Vec<String>, String> {
        let named = self.values("--skills")?;
        let all = named.iter().flat_map(|it| it.split(','));
        let all: Vec<_> = all.map(|it| it.trim().to_owned()).collect();
        match all.iter().any(String::is_empty) {
            true => Err("--skills takes names with a comma between them: --skills a,b".to_owned()),
            false => Ok(all),
        }
    }

    /// Whichever of these is there.
    fn any_of(&self, names: &[&'static str]) -> Option<&'static str> {
        let is_there = |wanted: &&&str| {
            let mut args = self.args.iter();
            args.any(|arg| matches!(arg, Arg::Option { name, .. } if name == **wanted))
        };
        names.iter().find(is_there).copied()
    }

    /// Of one that may be there more than once.
    pub fn values(&mut self, name: &str) -> Result<Vec<String>, String> {
        std::iter::from_fn(|| self.value(name).transpose()).collect()
    }

    pub fn positional<const N: usize>(self, what: &str) -> Result<[String; N], String> {
        let words = self.words()?;
        words.try_into().map_err(|_| format!("expected {what}"))
    }

    pub fn words(self) -> Result<Vec<String>, String> {
        let words = self.args.into_iter().map(|arg| match arg {
            Arg::Word(word) => Ok(word),
            Arg::Option { name, .. } => Err(format!("unknown option {name}")),
        });
        words.chain(self.rest.into_iter().map(Ok)).collect()
    }
}

pub enum Action {
    Spawn {
        /// Without what is in these files.
        request: Box<SpawnRequest>,
        prompt_file: Option<String>,
        system_prompt_file: Option<String>,
        background: bool,
    },
    Show {
        handle: String,
        assignment: Option<String>,
    },
    Wait {
        /// Absent for every report that is owed.
        handle: Option<String>,
        timeout: Duration,
    },
    Message {
        handle: String,
        text: String,
        may_join: bool,
        wake: bool,
        held: Option<String>,
    },
    Answer {
        handle: String,
        request: String,
        allow: bool,
        why: Option<String>,
    },
    Cancel {
        handle: String,
        give_up: bool,
    },
    Done(String),
    /// Everything that is one question and one answer.
    Look {
        request: Box<ClientRequest>,
        details: bool,
    },
    Schema(Option<String>),
    /// What the files of the project around this directory say.
    Confirm(PathBuf),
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
        let words: Vec<&str> = args.iter().map(String::as_str).take(2).collect();
        let (name, length) = match words[..] {
            [
                "spawn",
                name @ ("show" | "wait" | "answer" | "cancel" | "done" | "list"),
            ] => (name, 2),
            ["work", "list"] => ("work list", 2),
            ["config", "show"] => ("config show", 2),
            ["config", "get"] => ("config get", 2),
            ["config", "reload"] => ("config reload", 2),
            ["config", "confirm"] => ("config confirm", 2),
            [
                name @ ("spawn" | "message" | "live" | "standing" | "schema"),
                ..,
            ] => (name, 1),
            ["work", ..] => return Err("it is `work list`".to_owned()),
            ["config", ..] => {
                return Err("it is `config show`, `get`, `confirm` or `reload`".to_owned());
            }
            _ => return Err("unknown command".to_owned()),
        };
        let name = name.to_owned();
        let mut args = Args::new(args.split_off(length));
        // It asks a person, so only who runs it says that a program reads it.
        let prefers_json = preferences.json && name != "config confirm";
        let json = args.flag("--json") || prefers_json;
        let mut machine = args.value("--machine")?;
        let action = match name.as_str() {
            "spawn" => parse_spawn(args, machine.is_some())?,
            "wait" => {
                let timeout = args.value("--timeout")?.map(|value| value.parse());
                let timeout = timeout.transpose();
                let timeout = timeout.map_err(|_| "--timeout needs whole seconds")?;
                let mut handles = args.words()?;
                let handle = handles.pop();
                if !handles.is_empty() {
                    return Err("expected one handle at most".to_owned());
                }
                if handle.is_none() && machine.is_some() {
                    return Err("name the spawn on that machine to wait for".to_owned());
                }
                let timeout = timeout.map_or(preferences.wait, Duration::from_secs);
                Action::Wait { handle, timeout }
            }
            "message" => {
                let may_join = match args.value("--may-join")?.as_deref() {
                    None | Some("true") => true,
                    Some("false") => false,
                    Some(_) => return Err("--may-join is true or false".to_owned()),
                };
                let held = args.value("--held")?;
                let wake = args.flag("--wake") || held.is_some();
                let (handle, text) = match held {
                    Some(_) => {
                        let [handle] = args.positional("a handle, and no text with --held")?;
                        (handle, String::new())
                    }
                    None => args.positional("a handle and one text")?.into(),
                };
                Action::Message {
                    handle,
                    text,
                    may_join,
                    wake,
                    held,
                }
            }
            "config confirm" if machine.is_some() => {
                return Err(
                    "each machine asks its own user: run `config confirm` on the other one"
                        .to_owned(),
                );
            }
            "config confirm" => {
                let [] = args.positional("only options")?;
                Action::Confirm(absolute(".")?)
            }
            "schema" if machine.is_some() => {
                return Err(
                    "`schema` tells of this program; run it on the other machine".to_owned(),
                );
            }
            "schema" => {
                let mut words = args.words()?;
                let name = words.pop();
                if !words.is_empty() {
                    return Err("expected one operation at most".to_owned());
                }
                Action::Schema(name)
            }
            name @ ("list" | "live" | "standing" | "work list" | "config show" | "config get"
            | "config reload") => parse_look(name, args, &mut machine)?,
            "answer" => {
                let (allow, deny) = (args.flag("--allow"), args.flag("--deny"));
                if allow == deny {
                    return Err("say --allow or --deny".to_owned());
                }
                let mut words = args.words()?.into_iter();
                let named = (words.next(), words.next());
                let (Some(handle), Some(request)) = named else {
                    return Err("name the spawn and its request, as `spawn show` does".to_owned());
                };
                let why = words.next();
                if words.next().is_some() || (allow && why.is_some()) {
                    return Err(
                        "expected a handle, a request and, with --deny, one reason".to_owned()
                    );
                }
                Action::Answer {
                    handle,
                    request,
                    allow,
                    why,
                }
            }
            "cancel" => {
                let give_up = args.flag("--give-up");
                let [handle] = args.positional("one handle")?;
                Action::Cancel { handle, give_up }
            }
            "show" => {
                let assignment = args.value("--assignment")?;
                let [handle] = args.positional("one handle")?;
                Action::Show { handle, assignment }
            }
            _ => {
                let [handle] = args.positional("one handle")?;
                Action::Done(handle)
            }
        };
        Ok(Self {
            action,
            machine,
            json,
        })
    }

    pub async fn perform(self, mut client: Client) -> io::Result<Reply> {
        client.machine = self.machine;
        let json = self.json;
        let client = &mut client;
        let mut code = DONE;
        let text = match self.action {
            Action::Look { request, details } => look(client, *request, details, json).await?,
            Action::Schema(name) => schema(name.as_deref(), json)?,
            Action::Confirm(directory) => {
                let said = confirm(client, directory).await?;
                match json {
                    true => json!({ "unconfirmed": [] }).to_string(),
                    false => said,
                }
            }
            Action::Spawn {
                mut request,
                prompt_file,
                system_prompt_file,
                background,
            } => {
                // It is there for a person and for tests. The agent may be in a sandbox, and its tool isn't.
                let program = match &request.from {
                    SpawnFrom::New(new) => new.program.as_ref(),
                    SpawnFrom::Continued(continued) => continued.program.as_ref(),
                    SpawnFrom::Fork(_) => None,
                };
                if client.origin.from_mcp && program.is_some() {
                    return Err(io::Error::other("--program is not allowed over MCP"));
                }
                let read = |path| read_named(path, client.origin.from_mcp);
                if let SpawnFrom::New(new) = &mut request.from {
                    new.system_prompt = system_prompt_file.map(read).transpose()?;
                }
                if let Some(path) = prompt_file {
                    request.task.prompt = read(path)?;
                }
                return spawn(client, *request, background, json).await;
            }
            Action::Show { handle, assignment } => {
                thread_text(&client.show(&handle, assignment).await?, json, None)?
            }
            Action::Wait {
                handle: Some(handle),
                timeout,
            } => {
                let it = client.settle_on(&handle).await?;
                let waiting = Waiting {
                    timeout: Some(timeout),
                    takes: true,
                    ..Waiting::on(it.handle, it.assignment)
                };
                return waiting.wait(client).await?.reply(json);
            }
            Action::Wait {
                handle: None,
                timeout,
            } => return wait_for_owed(client, timeout, json).await,
            Action::Message {
                handle,
                text,
                may_join,
                wake,
                held,
            } => {
                let env = environment();
                let request = ClientRequest::Message {
                    handle,
                    text,
                    may_join,
                    wake,
                    held,
                    env,
                };
                let accepted = match client.ask(request).await? {
                    ClientResponse::Accepted(accepted) => accepted,
                    ClientResponse::Held(held) => {
                        let text = held_text(&held, json);
                        return Ok(Reply::new(text, json, u8::from(held.refused)));
                    }
                    other => return Err(unexpected(&other)),
                };
                let warnings = say_warnings(client, &accepted.warnings, json);
                warnings + &accepted_text(&accepted, may_join, json)
            }
            Action::Answer {
                handle,
                request,
                allow,
                why,
            } => {
                let answer = ClientRequest::Answer {
                    handle: handle.clone(),
                    request_id: request.clone(),
                    allow,
                    message: why,
                };
                done(client, answer).await?;
                let word = if allow { "Allowed" } else { "Denied" };
                match json {
                    true => {
                        json!({ "handle": handle, "request": request, "allow": allow }).to_string()
                    }
                    false => format!("{word}. {handle} goes on"),
                }
            }
            Action::Cancel { handle, give_up } => {
                let ThreadState {
                    handle, assignment, ..
                } = client.settle_on(&handle).await?;
                let request = ClientRequest::Cancel {
                    handle: handle.clone(),
                    give_up,
                };
                done(client, request).await?;
                let waiting = Waiting {
                    timeout: Some(CANCEL_WAIT),
                    through_permissions: true,
                    ..Waiting::on(handle, assignment)
                };
                let waited = waiting.wait(client).await?;
                if waited.reason != WaitEnd::Finished {
                    code = UNFINISHED;
                }
                thread_text(&waited.thread, json, Some(waited.reason))?
            }
            Action::Done(handle) => {
                let handle = client.settle_on(&handle).await?.handle;
                let request = ClientRequest::Done {
                    handle: handle.clone(),
                };
                done(client, request).await?;
                thread_text(&client.show(&handle, None).await?, json, None)?
            }
        };
        Ok(Reply::new(text, json, code))
    }
}

pub fn parse_harness(args: &mut Args) -> Result<Option<HarnessKind>, String> {
    let harness = args.value("--harness")?.map(|name| {
        let known = HarnessKind::named(&name);
        known.ok_or_else(|| {
            let names = HarnessKind::ALL.map(|it| it.name()).join(", ");
            format!("--harness is one of {names}, not {name}")
        })
    });
    harness.transpose()
}

/// On whichever system the other machine has.
fn is_absolute_anywhere(path: &str) -> bool {
    let mut letters = path.chars();
    let has_drive = letters.next().is_some_and(|it| it.is_ascii_alphabetic())
        && letters.next() == Some(':')
        && matches!(letters.next(), Some('\\' | '/'));
    path.starts_with(['/', '\\']) || has_drive
}

/// The daemon has another working directory.
pub fn absolute(path: impl Into<PathBuf>) -> Result<PathBuf, String> {
    std::path::absolute(path.into()).map_err(|error| error.to_string())
}

/// A bare name is looked up on `PATH`.
pub fn parse_program(args: &mut Args) -> Result<Option<PathBuf>, String> {
    match args.value("--program")?.map(PathBuf::from) {
        Some(program) if program.components().count() > 1 => Ok(Some(absolute(program)?)),
        program => Ok(program),
    }
}

/// What a fork has from its parent, for good: it would miss the parent's prompt cache with anything else.
const FIXED_IN_A_FORK: &[&str] = &[
    "--agent",
    "--skills",
    "--harness",
    "--model",
    "--program",
    "--arg",
    "--task-dir",
    "--system-prompt-file",
];

/// The tool reads for an agent, and a shell's own commands read as that shell can.
fn read_named(path: String, for_tool: bool) -> io::Result<String> {
    let text = match path.as_str() {
        "-" if for_tool => Err(io::Error::other("there is no stdin to read here")),
        "-" => io::read_to_string(io::stdin()),
        path if for_tool => read_for_agent(Path::new(path)),
        path => std::fs::read_to_string(path),
    };
    text.map_err(|why| io::Error::new(why.kind(), format!("{path}: {why}")))
}

/// `is_elsewhere` when it is to run on another machine.
fn parse_spawn(mut args: Args, is_elsewhere: bool) -> Result<Action, String> {
    let sources = args.sources();
    if !sources.is_empty()
        && let Some(other) = args.any_of(&["--fork", "--continue"])
    {
        return Err(format!(
            "--from can't be combined with {other}, which has the whole conversation already"
        ));
    }
    let fork = args.optional_value("--fork");
    if fork.is_some() {
        if is_elsewhere {
            return Err(
                "--fork can't take --machine: the conversation is here. `spawn --machine` without --fork starts a new \
                 agent there"
                    .to_owned(),
            );
        }
        if args.any_of(&["--continue"]).is_some() {
            return Err(
                "give --fork, for a copy beside the original, or --continue, to go on with that itself"
                    .to_owned(),
            );
        }
        if let Some(fixed) = args.any_of(FIXED_IN_A_FORK) {
            return Err(format!(
                "--fork can't take {fixed}: a fork runs just as its parent does. `spawn {fixed}` without --fork starts \
                 a new agent"
            ));
        }
    }
    let passed = args.values("--arg")?;
    let background = args.flag("--bg");
    let resume = args.value("--continue")?;
    let harness = parse_harness(&mut args)?;
    let agent = args.value("--agent")?;
    let skills = args.skills()?;
    let task_dir = args.value("--task-dir")?;
    let system_prompt_file = args.value("--system-prompt-file")?;
    let description = args.value("--desc")?;
    let work = args.value("--work")?;
    let keeps = [&agent, &task_dir, &system_prompt_file, &description];
    let names_another = harness.is_some() || !skills.is_empty();
    if resume.is_some() && (names_another || keeps.iter().any(|it| it.is_some())) {
        let problem = "a continued spawn keeps its agent, skills, harness, directory, instructions and \
                       description";
        return Err(problem.to_owned());
    }
    if system_prompt_file.is_some() && (agent.is_some() || !skills.is_empty()) {
        return Err("--agent and --skills bring their own instructions, so they can't be combined with --system-prompt-file".to_owned());
    }
    let program = match is_elsewhere {
        true => args.value("--program")?.map(PathBuf::from),
        false => parse_program(&mut args)?,
    };
    // One that is relative means this project's directory here, and that place in the project there.
    let (task_dir, task_dir_there) = match task_dir {
        Some(it) if is_elsewhere && is_absolute_anywhere(&it) => (None, Some(it)),
        it => (it, None),
    };
    let model = args.value("--model")?;
    let (prompt, prompt_file) = match (args.value("--prompt")?, args.value("--prompt-file")?) {
        (Some(prompt), None) => (prompt, None),
        (None, Some(path)) => (String::new(), Some(path)),
        (Some(_), Some(_)) => return Err("give --prompt or --prompt-file, not both".to_owned()),
        (None, None) => return Err("--prompt or --prompt-file is required".to_owned()),
    };
    let [] = args.positional("only options")?;
    let from = match (fork, resume) {
        (Some(parent), _) => SpawnFrom::Fork(parent.map_or(ThreadRef::Caller, ThreadRef::Thread)),
        (None, Some(handle)) => SpawnFrom::Continued(Continued {
            handle,
            program,
            args: passed,
            model,
        }),
        (None, None) if !names_another && agent.is_none() && sources.is_empty() => {
            return Err("--agent, --skills, --harness, --fork or --from is required".to_owned());
        }
        (None, None) => SpawnFrom::New(NewSpawn {
            harness,
            program,
            args: passed,
            model,
            system_prompt: None,
            caller_dir: Some(absolute(".")?),
            task_dir: task_dir.map(absolute).transpose()?,
            agent,
            skills,
            task_dir_there,
            from: sources,
        }),
    };
    let request = SpawnRequest {
        task: Task {
            prompt,
            work,
            description,
        },
        from,
        env: environment(),
    };
    Ok(Action::Spawn {
        request: Box::new(request),
        prompt_file,
        system_prompt_file,
        background,
    })
}

/// `live` takes the machine for itself: this one's daemon lists what it has heard of all.
fn parse_look(name: &str, mut args: Args, machine: &mut Option<String>) -> Result<Action, String> {
    let project_root = Some(absolute(".")?);
    let mut details = false;
    let request = match name {
        "live" => {
            details = args.flag("--details");
            let local = args.flag("--local");
            if local && machine.is_some() {
                return Err("give --local or --machine, not both".to_owned());
            }
            ClientRequest::Live {
                project_root,
                global: args.flag("--global"),
                machine: machine.take(),
                local,
                refresh: args.flag("--refresh"),
            }
        }
        "list" => {
            let view = match args.value("--view")?.as_deref() {
                None => None,
                Some("recent") => Some(SpawnView::Recent),
                Some("active") => Some(SpawnView::Active),
                Some("all") => Some(SpawnView::All),
                Some(_) => return Err("--view is recent, active or all".to_owned()),
            };
            let limit = args.value("--limit")?.map(|it| it.parse()).transpose();
            ClientRequest::SpawnList {
                project: None,
                project_root,
                view,
                limit: limit
                    .map_err(|_| "--limit needs a number")?
                    .unwrap_or(LISTED),
                global: args.flag("--global"),
                work: args.value("--work")?,
                status: args.value("--status")?,
            }
        }
        "work list" => ClientRequest::WorkList {
            project_root,
            done: args.flag("--done"),
        },
        "standing" => ClientRequest::Standing {
            project_root,
            work: args.value("--work")?,
        },
        "config show" => ClientRequest::ConfigShow {
            project_root,
            all: args.flag("--all"),
        },
        "config reload" => ClientRequest::ConfigReload {
            project_root,
            force: args.flag("--force"),
            dry_run: args.flag("--dry-run"),
        },
        _ => {
            let [key] = args.positional("one key")?;
            let request = Box::new(ClientRequest::ConfigGet { project_root, key });
            return Ok(Action::Look { request, details });
        }
    };
    let [] = args.positional("only options")?;
    Ok(Action::Look {
        request: Box::new(request),
        details,
    })
}

async fn look(
    client: &Client,
    request: ClientRequest,
    details: bool,
    json: bool,
) -> io::Result<String> {
    let answer = client.ask(request).await?;
    macro_rules! say {
        ($answer:expr, $as_text:expr) => {
            match json {
                true => json!($answer).to_string(),
                false => $as_text,
            }
        };
    }
    Ok(match &answer {
        ClientResponse::Threads(list) => say!(list, listing::threads(list, details)),
        ClientResponse::Work(list) => say!(list, listing::work(list)),
        ClientResponse::Standing(orders) => say!(orders, listing::standing(orders)),
        ClientResponse::ConfigShown(shown) => say!(shown, listing::config(shown)),
        ClientResponse::ConfigSetting(setting) => say!(setting, listing::setting(setting)),
        ClientResponse::ConfigReloaded(done) => say!(done, listing::reloaded(done)),
        other => return Err(unexpected(other)),
    })
}

/// Known here, so no daemon is asked.
fn schema(name: Option<&str>, json: bool) -> io::Result<String> {
    let schemas = describe_operations(name).ok_or_else(|| {
        let name = name.unwrap_or_default();
        let problem = format!("there is no operation {name}; `schema` lists them");
        refusal(problem, Some("not_found".to_owned()))
    })?;
    Ok(match (name, json) {
        (None, false) => listing::operations(&schemas),
        (None, true) => json!(schemas).to_string(),
        (Some(_), true) => json!(schemas.operations[0]).to_string(),
        (Some(_), false) => serde_json::to_string_pretty(&schemas.operations[0])?,
    })
}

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

async fn accepted(client: &Client, request: ClientRequest) -> io::Result<Accepted> {
    match client.ask(request).await? {
        ClientResponse::Accepted(accepted) => Ok(accepted),
        other => Err(unexpected(&other)),
    }
}

async fn done(client: &Client, request: ClientRequest) -> io::Result<()> {
    match client.ask(request).await? {
        ClientResponse::Done => Ok(()),
        other => Err(unexpected(&other)),
    }
}

/// On these assignments alone, whatever their threads are asked next, and across daemons.
struct Waiting {
    of: Vec<Awaited>,
    timeout: Option<Duration>,
    through_permissions: bool,
    /// The reports are for this agent to have, so they don't come to it again.
    takes: bool,
}

impl Waiting {
    fn on(handle: String, assignment: String) -> Self {
        Self {
            of: vec![Awaited { handle, assignment }],
            timeout: None,
            through_permissions: false,
            takes: false,
        }
    }

    async fn wait(self, client: &Client) -> io::Result<Waited> {
        let begun = Instant::now();
        // The same for as long as this is asked, so that the next daemon knows what the last one gave.
        let key = random_id()?;
        let mut also = self.of;
        let Awaited { handle, assignment } = also.remove(0);
        loop {
            let left = self.timeout.map(|it| it.saturating_sub(begun.elapsed()));
            let request = ClientRequest::Wait {
                handle: handle.clone(),
                assignment: assignment.clone(),
                also: also.clone(),
                timeout_ms: left.map(|left| left.as_millis() as u64),
                through_permissions: self.through_permissions,
                takes: self.takes,
            };
            // Not `ask`, which would wait as long again.
            match client.ask_and_stay(request, &key).await {
                Ok((
                    ClientResponse::Waited {
                        reason,
                        thread,
                        also,
                        left,
                        on_their_way,
                        caller_moved,
                    },
                    giver,
                )) => {
                    return Ok(Waited {
                        reason,
                        thread: *thread,
                        also,
                        left,
                        on_their_way,
                        caller_moved,
                        giver,
                    });
                }
                Ok((other, _)) => return Err(unexpected(&other)),
                // The next daemon knows the assignments too.
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// `spawn wait` without a handle.
async fn wait_for_owed(client: &Client, timeout: Duration, json: bool) -> io::Result<Reply> {
    let begun = Instant::now();
    let (mut left, coming) = match client.ask(ClientRequest::Owed).await? {
        ClientResponse::Owed {
            reports,
            on_their_way,
        } => (reports, on_their_way),
        other => return Err(unexpected(&other)),
    };
    let mut givers = Vec::new();
    let mut states = Vec::new();
    let mut texts = Vec::new();
    let mut end = WaitEnd::Finished;
    if !coming.is_empty() {
        texts.push(format!(
            "The report of {} is on its way to you.",
            coming.join(", ")
        ));
    } else if left.is_empty() {
        texts.push("You are owed no report.".to_owned());
    }
    // One answer may not have room for all of them.
    while end == WaitEnd::Finished && !left.is_empty() {
        let waiting = Waiting {
            of: std::mem::take(&mut left),
            timeout: Some(timeout.saturating_sub(begun.elapsed())),
            through_permissions: false,
            takes: true,
        };
        let waited = waiting.wait(client).await?;
        end = waited.reason;
        texts.extend(waited.notes());
        for state in std::iter::once(waited.thread).chain(waited.also) {
            let text = thread_text(&state, false, Some(end))?;
            // The report of one that did well doesn't say whose it is.
            texts.push(match state.status {
                Status::Ok => format!("{}\n\n{text}", describe(&state)),
                _ => text,
            });
            states.push(state);
        }
        left = waited.left;
        givers.push(waited.giver);
    }
    if !left.is_empty() {
        texts.push(left_text(&left));
    }
    let is_bad = |it: &ThreadState| it.status.is_over() && it.status != Status::Ok;
    let code = match end {
        WaitEnd::Finished if states.iter().any(is_bad) => FAILED,
        WaitEnd::Finished => DONE,
        _ => UNFINISHED,
    };
    let text = match json {
        true => json!({
            "wait": end, "spawns": states, "left": left, "on_their_way": coming
        })
        .to_string(),
        false => texts.join("\n\n"),
    };
    Ok(Reply {
        givers,
        ..Reply::new(text, json, code)
    })
}

/// Of a wait that something ended while there was more than one answer has room for.
fn left_text(left: &[Awaited]) -> String {
    let left: Vec<_> = left.iter().map(|it| it.handle.as_str()).collect();
    format!(
        "Not shown, as one answer has no room for more: {}. You are still owed what they report.",
        left.join(", ")
    )
}

async fn spawn(
    client: &mut Client,
    request: SpawnRequest,
    background: bool,
    json: bool,
) -> io::Result<Reply> {
    let accepted = accepted(client, ClientRequest::Spawn(request)).await?;
    // Wherever it runs, it is a spawn of this machine's.
    client.machine = None;
    let handle = &accepted.handle;
    let warnings = say_warnings(client, &accepted.warnings, json);
    if background {
        let text = match json {
            true => json!(accepted).to_string(),
            false => warnings + handle,
        };
        return Ok(Reply::new(text, json, DONE));
    }
    let started = format!("{handle} started");
    aside(&started);
    let waiting = Waiting {
        takes: true,
        ..Waiting::on(handle.clone(), accepted.assignment.clone())
    };
    let mut reply = waiting.wait(client).await?.reply(json)?;
    // Nobody sees stderr there, and the agent may want to go on with it.
    if client.origin.from_mcp && !json {
        reply.text = format!("{warnings}{started}\n\n{}", reply.text);
    }
    Ok(reply)
}

fn accepted_text(accepted: &Accepted, may_join: bool, json: bool) -> String {
    if json {
        return json!(accepted).to_string();
    }
    let handle = &accepted.handle;
    let what = match (accepted.joined, may_join) {
        (true, true) => "It joins the work under way, whose one report covers both",
        (true, false) => "It waits for the next execution, and one report covers both",
        (false, _) => "It starts the spawn again",
    };
    let mut lines = vec![format!("Sent to {handle}. {what}.")];
    if accepted.note {
        lines.push(format!(
            "{handle} isn't one of your spawns, so its answer comes only if it sends you one."
        ));
    }
    lines.push(format!(
        "To wait for the report: {} spawn wait {handle}",
        program()
    ));
    lines.join("\n")
}

fn held_text(held: &HeldBack, json: bool) -> String {
    if json {
        return json!(held).to_string();
    }
    let HeldBack {
        handle,
        held: id,
        refused,
        because,
        expires_at,
        context_tokens,
    } = held;
    let until = expires_at.as_ref().map(|it| {
        format!(" It is held until {it}. After that it no longer goes by itself, only with --wake --held {id}.")
    });
    let until = until.unwrap_or_default();
    let in_chat = |when: &str| {
        format!(
            "Held for {handle} ({id}), which is a person's chat. {when}{until} \
             No report comes for it."
        )
    };
    let why = match (because, context_tokens) {
        (HeldBecause::InChat, _) => {
            return in_chat(
                "It gets the message as soon as it has nothing to do, or with the person's next prompt.",
            );
        }
        (HeldBecause::WaitsForPerson, _) => {
            return in_chat(
                "It is idle, and only the person's next prompt starts a turn there. The message goes along with that.",
            );
        }
        (HeldBecause::NoClient, _) => {
            return in_chat(
                "Nothing in that chat takes messages now: Meridian isn't connected to its CLI, or that doesn't take them. It gets this once that is so.",
            );
        }
        (HeldBecause::WiderLimits, _) => {
            return format!(
                "Not sent: {handle} has ended, and it may do more than this session, which is held to a sandbox. So nothing from \
                 here wakes it. The text is kept as {id}, and your user can send it: {} message {handle} --wake --held {id}",
                Audience::Person.program()
            );
        }
        (HeldBecause::NeverWoken, _) => {
            "`idle.wake` says that no message wakes it by itself".to_owned()
        }
        (HeldBecause::Cold, tokens) => {
            let length = tokens
                .map(|it| format!(" ({it} tokens)"))
                .unwrap_or_default();
            format!(
                "its prompt cache has expired, so a turn reads its whole conversation{length} again at full price"
            )
        }
    };
    let what = match refused {
        true => format!("Not sent: {handle} has nothing to do now, and {why}. The text is kept."),
        false => in_chat(&format!(
            "It goes along with the person's next prompt: {why}."
        )),
    };
    format!(
        "{what}\nTo wake it with the message now: {} message {handle} --wake --held {id}",
        program()
    )
}

struct Waited {
    reason: WaitEnd,
    thread: ThreadState,
    also: Vec<ThreadState>,
    left: Vec<Awaited>,
    on_their_way: Vec<String>,
    caller_moved: bool,
    giver: Connection<ClientStream>,
}

impl Waited {
    /// What else there is to say of the answer.
    fn notes(&self) -> Vec<String> {
        const MOVED: &str = "Note: the chat moved to another conversation while this wait was \
                             running; the report may not have reached the original conversation";
        let mut notes = Vec::new();
        if !self.on_their_way.is_empty() {
            notes.push(format!(
                "Note: the report of {} was on its way to you already, so it comes again by itself",
                self.on_their_way.join(", ")
            ));
        }
        if self.caller_moved {
            notes.push(MOVED.to_owned());
        }
        notes
    }

    /// Of a wait for one.
    fn reply(self, json: bool) -> io::Result<Reply> {
        let text = thread_text(&self.thread, json, Some(self.reason))?;
        let notes = self.notes();
        let text = match json {
            _ if notes.is_empty() => text,
            true => {
                let mut value: Value = serde_json::from_str(&text)?;
                value["note"] = json!(notes.join("\n"));
                value.to_string()
            }
            false => format!("{text}\n\n{}", notes.join("\n")),
        };
        let code = match (self.reason, self.thread.status) {
            (WaitEnd::Finished, Status::Ok) => DONE,
            (WaitEnd::Finished, _) => FAILED,
            _ => UNFINISHED,
        };
        Ok(Reply {
            givers: vec![self.giver],
            ..Reply::new(text, json, code)
        })
    }
}

pub fn how_to_continue(handle: &str) -> String {
    let program = Audience::Person.program();
    format!("To continue with meridian:\n{program} --continue {handle}\n{program} --from {handle}")
}

/// Where a command about this thread has to be given that no other machine takes, and what it is called there.
fn at_home(state: &ThreadState) -> (String, &str) {
    let there = state.runs_on.as_ref().and_then(|it| it.handle.as_ref());
    match (
        &state.machine,
        there.unwrap_or(&state.handle).split_once('/'),
    ) {
        (Some(machine), Some((_, handle))) => (format!("On {machine}: "), handle),
        _ => (String::new(), &state.handle),
    }
}

pub fn describe(state: &ThreadState) -> String {
    let status = json!(state.status);
    let held_up = state.chat_reports.as_ref().and_then(|it| it.held_up);
    let status = match held_up {
        Some(why) if why.is_idle() => "idle".to_owned(),
        _ => status.as_str().unwrap_or_default().replace('_', " "),
    };
    let mut text = format!("{} {status}", state.handle);
    if let Some(reason) = state.reason.as_ref().filter(|it| **it != status) {
        text += &format!(": {reason}");
    }
    text
}

/// Of a spawn of this machine's on another one: how much of what is said of it is news, and why no more comes.
fn where_it_runs(state: &ThreadState, runs_on: &RunsOn, waited: Option<WaitEnd>) -> Vec<String> {
    let ran = if state.ended { "Ran" } else { "Runs" };
    let RunsOn {
        machine,
        handle,
        silence,
        owes_cancel,
        said_seconds_ago,
    } = runs_on;
    let own = &state.handle;
    let mut lines = Vec::new();
    lines.push(match handle {
        Some(there) => {
            format!("{ran} on {machine} as {there}. The files that it names are there")
        }
        None if state.ended => format!("It was for {machine}"),
        None => format!("Asked for on {machine}, which hasn't answered yet"),
    });
    // The others last until a person does something about them.
    let may_pass = silence
        .as_ref()
        .is_none_or(|it| ["machine_offline", "hub_not_connected"].contains(&it.code.as_str()));
    if *owes_cancel && may_pass {
        lines.push(format!(
            "It may still run there, and is cancelled once {machine} can be reached"
        ));
    } else if *owes_cancel {
        let there = handle.as_deref().and_then(|it| it.split_once('/'));
        let how = there.map_or(String::new(), |(_, it)| {
            format!(
                ". To end it on {machine}: {} spawn cancel {it}",
                Audience::Person.program()
            )
        });
        lines.push(format!(
            "It may still run there, and {machine} can't be told to cancel it{how}"
        ));
    }
    if let Some(why) = silence {
        lines.push(format!("{}. {}", why.message, why.next_step));
    } else if waited == Some(WaitEnd::Unreachable) {
        lines.push(format!("{machine} doesn't answer"));
    }
    if state.ended {
        return lines;
    }
    let ago = said_seconds_ago.filter(|it| *it >= 5).map(duration);
    let is_silent = silence.is_some() || waited == Some(WaitEnd::Unreachable);
    match ago {
        Some(ago) if is_silent => lines.push(format!(
            "How it stands now isn't known. This is as {machine} said {ago} ago"
        )),
        Some(ago) => lines.push(format!("As {machine} said {ago} ago")),
        None if is_silent => lines.push("How it stands now isn't known".to_owned()),
        None => {}
    }
    if !is_silent {
        return lines;
    }
    let give_up = format!(
        "To end it here without waiting: {} spawn cancel {own} --give-up",
        program()
    );
    match (state.status, may_pass) {
        (Status::Cancelling, true) => lines.push(format!(
            "It is cancelled once {machine} can be reached. {give_up}"
        )),
        (_, true) => lines.push(format!(
            "It isn't over. To wait on: {} spawn wait {own}",
            program()
        )),
        (_, false) => lines.push(format!("It isn't over. {give_up}")),
    }
    lines
}

/// The report alone when the spawn did well; what is wrong or missing is said first.
fn thread_text(state: &ThreadState, json: bool, waited: Option<WaitEnd>) -> io::Result<String> {
    if json {
        let mut value = serde_json::to_value(state)?;
        if let Some(reason) = waited {
            value["wait"] = json!(reason);
        }
        return Ok(value.to_string());
    }
    let (handle, program) = (&state.handle, program());
    let mut lines = Vec::new();
    if waited.is_none() || state.status != Status::Ok {
        lines.push(describe(state));
    }
    if waited.is_none()
        && let (Some(harness), Some(native)) = (state.harness, &state.native_id)
    {
        lines.push(format!("{} session {native}", harness.name()));
    }
    if state.may_not_have_arrived {
        lines.push(
            "You were sent this report before, and nobody can tell whether it reached you"
                .to_owned(),
        );
    }
    match (&state.machine, &state.runs_on) {
        (_, Some(runs_on)) => lines.extend(where_it_runs(state, runs_on, waited)),
        (Some(machine), None) => {
            lines.push(format!("On {machine}, as are the files that it names"));
        }
        (None, None) => {}
    }
    if waited.is_none() {
        let path = |it: &Option<PathBuf>| it.as_deref().map(listing::shown_path);
        let project = path(&state.project_root).map(|it| format!("{it} (ID {})", state.project));
        // Said only where it is another than what is said already.
        let task_dir = path(&state.task_dir).filter(|_| state.task_dir != state.project_root);
        let cwd = path(&state.cwd).filter(|_| state.cwd != state.task_dir);
        let last_message = state.last_message.as_ref();
        let last_message =
            last_message.map(|LastMessage { from, at }| format!("from {from} at {at}"));
        let from = Some(state.from_threads.join(", ")).filter(|it| !it.is_empty());
        let about = [
            ("For", state.description.clone()),
            ("Agent", state.agent.clone()),
            ("Model", state.model.clone()),
            ("Work item", state.work.clone()),
            ("Forked from", state.forked_from.clone()),
            ("Started from", from),
            ("Project", project),
            ("Works in", task_dir),
            ("Its CLI starts in", cwd),
            ("Last message", last_message),
        ];
        let about = about.into_iter().filter_map(|(what, it)| Some((what, it?)));
        lines.extend(about.map(|(what, it)| format!("{what}: {it}")));
    }
    match (state.exit_signal, state.exit_code) {
        (Some(signal), _) => lines.push(format!("Its CLI was ended by signal {signal}")),
        (None, Some(code)) if code != 0 || waited.is_none() => {
            lines.push(format!("Its CLI exited with code {code}"));
        }
        _ => {}
    }
    if !state.waiting_for.is_empty() {
        lines.push(format!("Waiting for {}", state.waiting_for.join(", ")));
    }
    for permission in &state.permissions {
        let (id, tool, detail) = (&permission.id, &permission.tool, &permission.detail);
        lines.push(format!("It asks to use {tool} {detail}"));
        lines.push(format!(
            "  {program} spawn answer {handle} {id} --allow    (or --deny \"<why>\")"
        ));
    }
    for message in &state.undelivered {
        lines.push(match message.unknown {
            true => format!("It may or may not have read: {}", message.text),
            false => format!("Not sent: {}", message.text),
        });
    }
    for it in &state.held {
        let (id, from, at, text) = (&it.id, &it.from, &it.at, &it.text);
        lines.push(match (it.may_have_arrived, it.goes_along) {
            _ if it.on_its_way => format!("On its way to it ({id}, from {from} at {at}): {text}"),
            (true, _) => format!("It may or may not have read, from {from} at {at}: {text}"),
            (false, _) if let Some(why) = &it.refusal => {
                format!("Its CLI refused this, so it is only kept ({id}, from {from} at {at}: {why}): {text}")
            }
            _ if it.expired => format!(
                "Held for {HELD_DAYS} days and not given to it, so it has expired ({id}, from {from} at {at}): {text}"
            ),
            (false, true) => format!("Held for its next turn ({id}, from {from} at {at}): {text}"),
            (false, false) => format!("Kept, not sent ({id}, from {from} at {at}): {text}"),
        });
        if it.may_wake {
            lines.push(format!(
                "  To wake it with that: {program} message {handle} --wake --held {id}"
            ));
        }
    }
    for it in &state.uncertain_reports {
        let Awaited { handle, assignment } = it;
        lines.push(format!(
            "The report of {handle} may not have reached it: {program} spawn show {handle} --assignment {assignment}"
        ));
    }
    if let Some(ChatReports {
        held_up,
        ready,
        on_their_way,
        ..
    }) = &state.chat_reports
    {
        for (reports, how) in [(ready, "is ready"), (on_their_way, "is on its way to it")] {
            lines.extend(reports.iter().map(|it| {
                let Awaited { handle, assignment } = it;
                format!("The report of {handle} {how}: {program} spawn show {handle} --assignment {assignment}")
            }));
        }
        let why = match held_up {
            None | Some(HeldUp::NotOpen) => None,
            Some(HeldUp::WaitsForPerson) => Some(
                "It is idle and waits for its person: reports and messages come with their next prompt",
            ),
            Some(HeldUp::RequestOpen) => Some(
                "Something that its person asked for there is still running, such as a shell command. Until that is done, reports and messages come only with their next prompt",
            ),
            Some(HeldUp::OnlyWithPrompts) => Some(
                "It gets reports and messages only with its person's prompts: Meridian can't have its CLI begin a turn, as that didn't say in time what became of an earlier one or can't be reached. Close it and continue it, and they come by themselves again",
            ),
            Some(HeldUp::NotWithThisCli) => Some(
                "It gets no reports or messages by itself: Meridian can't give a chat in its CLI any yet, or, until it is closed and continued, that CLI didn't take them or cuts them by its configuration",
            ),
            Some(HeldUp::OpenTwice) => {
                Some("It gets no reports or messages by itself: it is open in two programs at once")
            }
            Some(HeldUp::NoClient) => Some(
                "It gets no reports or messages by itself: Meridian isn't connected to this chat's CLI",
            ),
        };
        lines.extend(why.map(str::to_owned));
    }
    if let Some(other) = &state.moved_to {
        lines.push(format!("Its program has gone on to {other}"));
    }
    if !state.conflicted_with.is_empty() {
        lines.push(format!(
            "Conflict: this conversation, or the one its program shows, is open in another program \
             too ({}), and each may write over the other. End one of them",
            state.conflicted_with.join(", ")
        ));
    }
    let is_chat = state.assignment.is_empty();
    if is_chat && state.ended {
        let (place, handle) = at_home(state);
        // One without a conversation of its own only showed another.
        let shown = state.moved_to.as_deref();
        let shown = shown.filter(|_| state.native_id.is_none());
        lines.push(place + &how_to_continue(shown.unwrap_or(handle)));
    } else if state.status == Status::Failed || !state.undelivered.is_empty() {
        lines.push(match state.native_id {
            Some(_) => {
                let (place, handle) = at_home(state);
                let program = match place.is_empty() {
                    true => program,
                    false => Audience::Person.program(),
                };
                format!(
                    "{place}To go on with it: {program} spawn --continue {handle} --prompt <text>"
                )
            }
            None => "There is no conversation to go on with, so start a new spawn".to_owned(),
        });
    }
    for process in &state.leftovers {
        let (name, pid) = (&process.name, process.pid);
        lines.push(format!(
            "Still running and may change files: {name} (PID {pid})"
        ));
    }
    // Not after a spawn that went well and left nothing known: on macOS nobody can ever be sure.
    if state.leftovers_may_be_incomplete
        && (!state.leftovers.is_empty() || state.status != Status::Ok)
    {
        lines.push(
            match state.leftovers.is_empty() {
                true => "Commands it had started may still run: not every process could be checked",
                false => "There may be others: not every process could be checked",
            }
            .to_owned(),
        );
    }
    let mut parts = vec![lines.join("\n"), state.report.clone()];
    if !state.unfinished_text.is_empty() {
        let text = &state.unfinished_text;
        parts.push(format!("Unfinished, not its answer:\n{text}"));
    }
    parts.retain(|part| !part.is_empty());
    Ok(parts.join("\n\n"))
}
