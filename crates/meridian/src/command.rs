//! The commands that ask the daemon for something and print an answer. They print nothing themselves, since
//! an agent also gives them through its `meridian` tool.

use crate::client::{Client, unexpected};
use meridian::wire::{
    Accepted, ClientRequest, ClientResponse, SpawnRequest, Status, ThreadState, WaitEnd,
};
use meridian_engine::adapter::HarnessKind;
use serde_json::{Value, json};
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Of the commands here, which an agent can give through its `meridian` tool too.
pub const USAGE: &str = "\
  meridian-next spawn --harness <claude|codex|fake> --prompt <text> [options]
      Run an agent and print its report.
      --prompt-file <path>         read the prompt from a file, or from stdin with -
      --system-prompt-file <path>  give the agent these instructions
      --model <name>               which of the harness's models
      --program <path>             run this instead of the harness's own program
      --arg <argument>             pass this to it; repeatable
      --cwd <path>                 where it works; by default here
      --bg                         return at once; `spawn wait` gets the report
      --continue <handle>          go on with an ended spawn, which becomes yours. It keeps its harness,
                                   directory and instructions
  meridian-next spawn show <handle>
      How it stands: its report, or its text so far, and what it waits for.
  meridian-next spawn wait <handle> [--timeout <seconds>]
      Wait for the report of what it is working on now, by default 1800 seconds. It also returns when
      the spawn asks for permission. It cancels nothing and can be repeated.
  meridian-next message <handle> <text> [--may-join=false]
      Tell it something. A working spawn reads it in its running execution, or after that with
      --may-join=false. An ended one starts again.
  meridian-next spawn cancel <handle>
      End it and every spawn below it, and wait until they are gone.
  meridian-next spawn done <handle>
      Let it finish without waiting for its own spawns, which are cancelled, or background commands.
";

/// Goes last, for the commands listed before it.
pub const JSON_USAGE: &str = "--json prints one JSON object.";

const DONE: u8 = 0;
const FAILED: u8 = 1;
const UNFINISHED: u8 = 3;
/// What a cancel can take: 30 seconds to close, and cleaning up after.
const CANCEL_WAIT: Duration = Duration::from_secs(60);
const WAIT_SECONDS: u64 = 1800;

/// Not after `--arg`, which may be passing it on.
pub fn asks_for_help(args: &[String]) -> bool {
    let has = |name: &str| args.iter().any(|arg| arg == name);
    (has("-h") || has("--help")) && !has("--arg")
}

/// Arguments, from which options are taken out one by one. What is left at the end is a mistake.
pub struct Args(pub Vec<String>);

impl Args {
    pub fn flag(&mut self, name: &str) -> bool {
        let at = self.0.iter().position(|arg| arg == name);
        at.map(|at| self.0.remove(at)).is_some()
    }

    pub fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        let with_equals = format!("{name}=");
        let is_it = |arg: &String| arg == name || arg.starts_with(&with_equals);
        let Some(at) = self.0.iter().position(is_it) else {
            return Ok(None);
        };
        let arg = self.0.remove(at);
        if let Some(value) = arg.strip_prefix(&with_equals) {
            return Ok(Some(value.to_owned()));
        }
        match at < self.0.len() {
            true => Ok(Some(self.0.remove(at))),
            false => Err(format!("{name} needs a value")),
        }
    }

    /// Each `--arg`. It takes whatever follows it, so those go before any other option is looked for.
    pub fn passed(&mut self) -> Result<Vec<String>, String> {
        let mut passed = Vec::new();
        while let Some(arg) = self.value("--arg")? {
            passed.push(arg);
        }
        Ok(passed)
    }

    pub fn positional<const N: usize>(self, what: &str) -> Result<[String; N], String> {
        if let Some(option) = self.0.iter().find(|arg| arg.starts_with("--")) {
            return Err(format!("unknown option {option}"));
        }
        self.0.try_into().map_err(|_| format!("expected {what}"))
    }
}

pub enum Action {
    Spawn {
        request: Box<SpawnRequest>,
        background: bool,
    },
    Show(String),
    Wait {
        handle: String,
        timeout: Duration,
    },
    Message {
        handle: String,
        text: String,
        may_join: bool,
    },
    Cancel(String),
    Done(String),
}

pub struct Command {
    action: Action,
    json: bool,
}

/// What a command has to say, and its exit code.
pub struct Reply {
    pub text: String,
    pub code: u8,
}

impl Command {
    pub fn parse(mut args: Vec<String>, may_read_stdin: bool) -> Result<Self, String> {
        let words: Vec<&str> = args.iter().map(String::as_str).take(2).collect();
        let (name, length) = match words[..] {
            ["spawn", name @ ("show" | "wait" | "cancel" | "done")] => (name, 2),
            ["spawn", ..] => ("spawn", 1),
            ["message", ..] => ("message", 1),
            _ => return Err("unknown command".to_owned()),
        };
        let name = name.to_owned();
        let mut args = Args(args.split_off(length));
        let passed = match name.as_str() {
            "spawn" => args.passed()?,
            _ => Vec::new(),
        };
        let json = args.flag("--json");
        let action = match name.as_str() {
            "spawn" => parse_spawn(args, passed, may_read_stdin)?,
            "wait" => {
                let timeout = args.value("--timeout")?.map(|value| value.parse());
                let timeout = timeout.unwrap_or(Ok(WAIT_SECONDS));
                let seconds = timeout.map_err(|_| "--timeout needs whole seconds")?;
                let [handle] = args.positional("one handle")?;
                let timeout = Duration::from_secs(seconds);
                Action::Wait { handle, timeout }
            }
            "message" => {
                let may_join = match args.value("--may-join")?.as_deref() {
                    None | Some("true") => true,
                    Some("false") => false,
                    Some(_) => return Err("--may-join is true or false".to_owned()),
                };
                let [handle, text] = args.positional("a handle and one text")?;
                Action::Message {
                    handle,
                    text,
                    may_join,
                }
            }
            other => {
                let [handle] = args.positional("one handle")?;
                match other {
                    "show" => Action::Show(handle),
                    "cancel" => Action::Cancel(handle),
                    _ => Action::Done(handle),
                }
            }
        };
        Ok(Self { action, json })
    }

    pub async fn perform(self, client: &Client) -> io::Result<Reply> {
        let json = self.json;
        let mut code = DONE;
        let text = match self.action {
            Action::Spawn {
                request,
                background,
            } => {
                // It is there for a person and for tests. The agent may be in a sandbox, and its tool isn't.
                if client.origin.from_mcp && request.program.is_some() {
                    return Err(io::Error::other("--program is not allowed over MCP"));
                }
                return spawn(client, *request, background, json).await;
            }
            Action::Show(handle) => thread_text(&client.show(&handle, None).await?, json, None)?,
            Action::Wait { handle, timeout } => {
                let assignment = client.show(&handle, None).await?.assignment;
                let waited = wait(client, &handle, &assignment, Some(timeout), false).await?;
                return waited.reply(json);
            }
            Action::Message {
                handle,
                text,
                may_join,
            } => {
                let env = environment();
                let request = ClientRequest::Message {
                    handle,
                    text,
                    may_join,
                    env,
                };
                accepted_text(&accepted(client, request).await?, may_join, json)
            }
            Action::Cancel(handle) => {
                let assignment = client.show(&handle, None).await?.assignment;
                let request = ClientRequest::Cancel {
                    handle: handle.clone(),
                };
                done(client, request).await?;
                let waited = wait(client, &handle, &assignment, Some(CANCEL_WAIT), true).await?;
                if waited.reason != WaitEnd::Finished {
                    code = UNFINISHED;
                }
                thread_text(&waited.thread, json, Some(waited.reason))?
            }
            Action::Done(handle) => {
                let request = ClientRequest::Done {
                    handle: handle.clone(),
                };
                done(client, request).await?;
                thread_text(&client.show(&handle, None).await?, json, None)?
            }
        };
        Ok(Reply { text, code })
    }
}

pub fn parse_harness(args: &mut Args) -> Result<Option<HarnessKind>, String> {
    let harness = args.value("--harness")?.map(|name| {
        let known = HarnessKind::ALL.into_iter().find(|it| it.name() == name);
        known.ok_or_else(|| format!("--harness is claude, codex or fake, not {name}"))
    });
    harness.transpose()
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

fn parse_spawn(
    mut args: Args,
    passed: Vec<String>,
    may_read_stdin: bool,
) -> Result<Action, String> {
    let read = |path: String| {
        let text = match path.as_str() {
            "-" if !may_read_stdin => return Err("there is no stdin to read here".to_owned()),
            "-" => io::read_to_string(io::stdin()),
            path => std::fs::read_to_string(path),
        };
        text.map_err(|error| format!("{path}: {error}"))
    };
    let background = args.flag("--bg");
    let resume = args.value("--continue")?;
    let harness = parse_harness(&mut args)?;
    let cwd = args.value("--cwd")?;
    let system_prompt = args.value("--system-prompt-file")?.map(read).transpose()?;
    if resume.is_some() && (harness.is_some() || cwd.is_some() || system_prompt.is_some()) {
        return Err("a continued spawn keeps its harness, directory and instructions".to_owned());
    }
    let program = parse_program(&mut args)?;
    let model = args.value("--model")?;
    let prompt = match (args.value("--prompt")?, args.value("--prompt-file")?) {
        (Some(prompt), None) => prompt,
        (None, Some(path)) => read(path)?,
        (Some(_), Some(_)) => return Err("give --prompt or --prompt-file, not both".to_owned()),
        (None, None) => return Err("--prompt or --prompt-file is required".to_owned()),
    };
    let [] = args.positional("only options")?;
    if harness.is_none() && resume.is_none() {
        return Err("--harness is required".to_owned());
    }
    let request = SpawnRequest {
        prompt,
        resume,
        harness,
        program,
        args: passed,
        model,
        system_prompt,
        cwd: absolute(cwd.unwrap_or_else(|| ".".to_owned()))?,
        env: environment(),
    };
    Ok(Action::Spawn {
        request: Box::new(request),
        background,
    })
}

/// This command's own, for the agent it starts.
pub fn environment() -> Vec<(String, String)> {
    let env = std::env::vars_os().filter_map(|(name, value)| {
        let name = name.into_string().ok()?;
        let Ok(value) = value.into_string() else {
            eprintln!("meridian-next: {name} isn't UTF-8, so the agent runs without it");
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

/// On this assignment alone, whatever the thread is asked next, and across daemons.
async fn wait(
    client: &Client,
    handle: &str,
    assignment: &str,
    timeout: Option<Duration>,
    through_permissions: bool,
) -> io::Result<Waited> {
    let begun = Instant::now();
    loop {
        let left = timeout.map(|timeout| timeout.saturating_sub(begun.elapsed()));
        let request = ClientRequest::Wait {
            handle: handle.to_owned(),
            assignment: assignment.to_owned(),
            timeout_ms: left.map(|left| left.as_millis() as u64),
            through_permissions,
        };
        match client.ask(request).await {
            Ok(ClientResponse::Waited {
                reason,
                thread,
                caller_moved,
            }) => {
                return Ok(Waited {
                    reason,
                    thread: *thread,
                    caller_moved,
                });
            }
            Ok(other) => return Err(unexpected(&other)),
            // The next daemon knows the assignment too.
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            Err(error) => return Err(error),
        }
    }
}

async fn spawn(
    client: &Client,
    request: SpawnRequest,
    background: bool,
    json: bool,
) -> io::Result<Reply> {
    let accepted = accepted(client, ClientRequest::Spawn(request)).await?;
    let handle = &accepted.handle;
    if background {
        let text = match json {
            true => json!(accepted).to_string(),
            false => handle.clone(),
        };
        return Ok(Reply { text, code: DONE });
    }
    let started = format!("{handle} started");
    eprintln!("{started}");
    let waited = wait(client, handle, &accepted.assignment, None, false).await?;
    let mut reply = waited.reply(json)?;
    // Nobody sees stderr there, and the agent may want to go on with it.
    if client.origin.from_mcp && !json {
        reply.text = format!("{started}\n\n{}", reply.text);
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
        "To wait for the report: meridian-next spawn wait {handle}"
    ));
    lines.join("\n")
}

struct Waited {
    reason: WaitEnd,
    thread: ThreadState,
    caller_moved: bool,
}

impl Waited {
    fn reply(&self, json: bool) -> io::Result<Reply> {
        const MOVED: &str = "Note: the chat moved to another conversation while this wait was \
                             running; the report may not have reached the original conversation";
        let mut text = thread_text(&self.thread, json, Some(self.reason))?;
        if self.caller_moved {
            text = match json {
                true => {
                    let mut value: Value = serde_json::from_str(&text)?;
                    value["note"] = json!(MOVED);
                    value.to_string()
                }
                false => format!("{text}\n\n{MOVED}"),
            };
        }
        let code = match (self.reason, self.thread.status) {
            (WaitEnd::Finished, Status::Ok) => DONE,
            (WaitEnd::Finished, _) => FAILED,
            _ => UNFINISHED,
        };
        Ok(Reply { text, code })
    }
}

pub fn how_to_continue(handle: &str) -> String {
    format!("To continue: meridian-next --continue {handle}")
}

pub fn describe(state: &ThreadState) -> String {
    let status = json!(state.status);
    let status = status.as_str().unwrap_or_default().replace('_', " ");
    let mut text = format!("{} {status}", state.handle);
    if let Some(reason) = state.reason.as_ref().filter(|it| **it != status) {
        text += &format!(": {reason}");
    }
    text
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
    let handle = &state.handle;
    let mut lines = Vec::new();
    if waited.is_none() || state.status != Status::Ok {
        lines.push(describe(state));
    }
    if waited.is_none()
        && let Some(native) = &state.native_id
    {
        lines.push(format!("{} session {native}", state.harness.name()));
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
            "  echo '/allow {id}' | meridian-next attach {handle}    (or /deny {id})"
        ));
    }
    for message in &state.undelivered {
        lines.push(match message.unknown {
            true => format!("It may or may not have read: {}", message.text),
            false => format!("Not sent: {}", message.text),
        });
    }
    if let Some(other) = &state.moved_to {
        lines.push(format!("Its program runs on and shows {other} now"));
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
        lines.push(how_to_continue(handle));
    } else if state.status == Status::Failed || !state.undelivered.is_empty() {
        lines.push(match state.native_id {
            Some(_) => {
                format!("To go on with it: meridian-next spawn --continue {handle} --prompt <text>")
            }
            None => "It never got as far as a conversation, so start a new spawn".to_owned(),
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
