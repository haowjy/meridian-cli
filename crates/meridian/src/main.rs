//! `meridian-next`: the daemon, the shim, and the client of both.

mod attach;
mod chat;
mod client;

use client::{ask, hello, show, unexpected};
use meridian::transport::Home;
use meridian::wire::{
    Accepted, ChatStartRequest, ClientRequest, ClientResponse, SpawnRequest, Status, ThreadState,
    WaitEnd,
};
use meridian::{daemon, shim};
use meridian_engine::adapter::HarnessKind;
use serde_json::json;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

const USAGE: &str = "\
usage:
  meridian-next [chat] [--harness <claude|codex|fake>] [options]
      Chat with an agent in this terminal; by default with Claude.
      --model <name>               which of the harness's models
      --program <path>             run this instead of the harness's own program
      --arg <argument>             pass this to it; repeatable
      --cwd <path>                 where it works; by default here
      --continue <handle>          go on with an ended chat, in its directory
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
  meridian-next attach <handle>
      Watch it. Each line typed is a message; /interrupt ends its reply, /allow <id> and /deny <id> answer a
      permission request.
  meridian-next spawn cancel <handle>
      End it and every spawn below it, and wait until they are gone.
  meridian-next spawn done <handle>
      Let it finish without waiting for its own spawns, which are cancelled, or background commands.
  meridian-next daemon stop
      Stop the daemon. Running spawns go on, and one of them soon starts it again.
  meridian-next daemon
      Run the daemon here. Every other command starts it when it is needed.

--json prints one JSON object, for every command but attach and daemon.
A chat exits with its program's code, or with 128 and the number of the signal that ended it.
Exit codes: 0 done, 1 failed, cancelled or refused, 2 wrong usage, 3 not finished yet.
State is kept in $MERIDIAN_NEXT_HOME, or ~/.meridian-next without it.";

const UNFINISHED: u8 = 3;
/// What a cancel can take: 30 seconds to close, and cleaning up after.
const CANCEL_WAIT: Duration = Duration::from_secs(60);
const WAIT_SECONDS: u64 = 1800;

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let Ok(args) = args else {
        return misuse("an argument isn't UTF-8");
    };
    if args.iter().any(|arg| arg == "-h" || arg == "--help") && !args.iter().any(|it| it == "--arg")
    {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["shim"] => shim::run().map(|()| ExitCode::SUCCESS),
        ["daemon"] => Home::from_environment()
            .and_then(daemon::run)
            .map(|()| ExitCode::SUCCESS),
        _ => match Command::parse(args) {
            Ok(command) => in_runtime(command.run()),
            Err(problem) => return misuse(&problem),
        },
    };
    result.unwrap_or_else(|error| {
        eprintln!("meridian-next: {error}");
        ExitCode::FAILURE
    })
}

fn misuse(problem: &str) -> ExitCode {
    eprintln!("meridian-next: {problem}\n{USAGE}");
    ExitCode::from(2)
}

fn in_runtime(command: impl Future<Output = io::Result<ExitCode>>) -> io::Result<ExitCode> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(command)
}

/// Arguments, from which options are taken out one by one. What is left at the end is a mistake.
struct Args(Vec<String>);

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        let at = self.0.iter().position(|arg| arg == name);
        at.map(|at| self.0.remove(at)).is_some()
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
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

    fn positional<const N: usize>(self, what: &str) -> Result<[String; N], String> {
        if let Some(option) = self.0.iter().find(|arg| arg.starts_with("--")) {
            return Err(format!("unknown option {option}"));
        }
        self.0.try_into().map_err(|_| format!("expected {what}"))
    }
}

enum Action {
    Chat(ChatStartRequest),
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
    Attach(String),
    Cancel(String),
    Done(String),
    StopDaemon,
}

struct Command {
    action: Action,
    json: bool,
}

impl Command {
    fn parse(mut args: Vec<String>) -> Result<Self, String> {
        let words: Vec<&str> = args.iter().map(String::as_str).take(2).collect();
        let (name, length) = match words[..] {
            ["spawn", name @ ("show" | "wait" | "cancel" | "done")] => (name, 2),
            ["spawn", ..] => ("spawn", 1),
            [name @ ("message" | "attach"), ..] => (name, 1),
            ["daemon", "stop"] => ("stop daemon", 2),
            ["chat", ..] => ("chat", 1),
            [] => ("chat", 0),
            [option, ..] if option.starts_with("--") => ("chat", 0),
            _ => return Err("unknown command".to_owned()),
        };
        let name = name.to_owned();
        let mut args = Args(args.split_off(length));
        // `--arg` takes whatever follows it, so those go first.
        let mut passed = Vec::new();
        while matches!(name.as_str(), "spawn" | "chat")
            && let Some(arg) = args.value("--arg")?
        {
            passed.push(arg);
        }
        if name == "chat" {
            let action = Action::Chat(parse_chat(args, passed)?);
            return Ok(Self {
                action,
                json: false,
            });
        }
        let json = args.flag("--json");
        let action = match name.as_str() {
            "spawn" => parse_spawn(args, passed)?,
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
            "stop daemon" => {
                let [] = args.positional("nothing more")?;
                Action::StopDaemon
            }
            other => {
                let [handle] = args.positional("one handle")?;
                match other {
                    "show" => Action::Show(handle),
                    "attach" => Action::Attach(handle),
                    "cancel" => Action::Cancel(handle),
                    _ => Action::Done(handle),
                }
            }
        };
        Ok(Self { action, json })
    }

    async fn run(self) -> io::Result<ExitCode> {
        let json = self.json;
        match self.action {
            Action::Chat(request) => chat::chat(request, environment()).await,
            Action::Spawn {
                request,
                background,
            } => spawn(*request, background, json).await,
            Action::Show(handle) => {
                let state = show(&handle, None).await?;
                print_thread(&state, json, None)?;
                Ok(ExitCode::SUCCESS)
            }
            Action::Wait { handle, timeout } => {
                let assignment = show(&handle, None).await?.assignment;
                let waited = wait(&handle, &assignment, Some(timeout), false).await?;
                print_waited(&waited, json)
            }
            Action::Message {
                handle,
                text,
                may_join,
            } => {
                let env = environment();
                let accepted = accepted(ClientRequest::Message {
                    handle,
                    text,
                    may_join,
                    env,
                })
                .await?;
                print_accepted(&accepted, may_join, json);
                Ok(ExitCode::SUCCESS)
            }
            Action::Attach(handle) => attach::attach(handle, environment()).await,
            Action::Cancel(handle) => {
                let assignment = show(&handle, None).await?.assignment;
                let request = ClientRequest::Cancel {
                    handle: handle.clone(),
                };
                done(request).await?;
                let waited = wait(&handle, &assignment, Some(CANCEL_WAIT), true).await?;
                print_thread(&waited.1, json, Some(waited.0))?;
                Ok(match waited.0 {
                    WaitEnd::Finished => ExitCode::SUCCESS,
                    _ => ExitCode::from(UNFINISHED),
                })
            }
            Action::Done(handle) => {
                let request = ClientRequest::Done {
                    handle: handle.clone(),
                };
                done(request).await?;
                print_thread(&show(&handle, None).await?, json, None)?;
                Ok(ExitCode::SUCCESS)
            }
            Action::StopDaemon => stop_daemon(json).await,
        }
    }
}

fn parse_harness(args: &mut Args) -> Result<Option<HarnessKind>, String> {
    let harness = args.value("--harness")?.map(|name| {
        let known = HarnessKind::ALL.into_iter().find(|it| it.name() == name);
        known.ok_or_else(|| format!("--harness is claude, codex or fake, not {name}"))
    });
    harness.transpose()
}

/// The daemon has another working directory.
fn absolute(path: impl Into<PathBuf>) -> Result<PathBuf, String> {
    std::path::absolute(path.into()).map_err(|error| error.to_string())
}

/// A bare name is looked up on `PATH`.
fn parse_program(args: &mut Args) -> Result<Option<PathBuf>, String> {
    match args.value("--program")?.map(PathBuf::from) {
        Some(program) if program.components().count() > 1 => Ok(Some(absolute(program)?)),
        program => Ok(program),
    }
}

fn parse_chat(mut args: Args, passed: Vec<String>) -> Result<ChatStartRequest, String> {
    let resume = args.value("--continue")?;
    let harness = parse_harness(&mut args)?;
    let cwd = args.value("--cwd")?;
    if resume.is_some() && (harness.is_some() || cwd.is_some()) {
        return Err("a continued chat keeps its harness and directory".to_owned());
    }
    let program = parse_program(&mut args)?;
    let model = args.value("--model")?;
    let [] = args.positional("only options")?;
    if harness == Some(HarnessKind::Fake) && program.is_none() {
        return Err("--harness fake needs a --program".to_owned());
    }
    Ok(ChatStartRequest {
        harness: match resume {
            Some(_) => None,
            None => harness.or(Some(HarnessKind::Claude)),
        },
        resume,
        program,
        args: passed,
        model,
        cwd: absolute(cwd.unwrap_or_else(|| ".".to_owned()))?,
        terminal: chat::terminal(),
    })
}

fn parse_spawn(mut args: Args, passed: Vec<String>) -> Result<Action, String> {
    let read = |path: String| {
        let text = match path.as_str() {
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
fn environment() -> Vec<(String, String)> {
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

async fn accepted(request: ClientRequest) -> io::Result<Accepted> {
    match ask(request).await? {
        ClientResponse::Accepted(accepted) => Ok(accepted),
        other => Err(unexpected(&other)),
    }
}

async fn done(request: ClientRequest) -> io::Result<()> {
    match ask(request).await? {
        ClientResponse::Done => Ok(()),
        other => Err(unexpected(&other)),
    }
}

/// On this assignment alone, whatever the thread is asked next, and across daemons.
async fn wait(
    handle: &str,
    assignment: &str,
    timeout: Option<Duration>,
    through_permissions: bool,
) -> io::Result<(WaitEnd, ThreadState)> {
    let begun = Instant::now();
    loop {
        let left = timeout.map(|timeout| timeout.saturating_sub(begun.elapsed()));
        let request = ClientRequest::Wait {
            handle: handle.to_owned(),
            assignment: assignment.to_owned(),
            timeout_ms: left.map(|left| left.as_millis() as u64),
            through_permissions,
        };
        match ask(request).await {
            Ok(ClientResponse::Waited { reason, thread }) => return Ok((reason, *thread)),
            Ok(other) => return Err(unexpected(&other)),
            // The next daemon knows the assignment too.
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            Err(error) => return Err(error),
        }
    }
}

async fn spawn(request: SpawnRequest, background: bool, json: bool) -> io::Result<ExitCode> {
    let accepted = accepted(ClientRequest::Spawn(request)).await?;
    if background {
        match json {
            true => println!("{}", json!(accepted)),
            false => println!("{}", accepted.handle),
        }
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!("{} started", accepted.handle);
    let waited = wait(&accepted.handle, &accepted.assignment, None, false).await?;
    print_waited(&waited, json)
}

fn print_accepted(accepted: &Accepted, may_join: bool, json: bool) {
    if json {
        println!("{}", json!(accepted));
        return;
    }
    let handle = &accepted.handle;
    let what = match (accepted.joined, may_join) {
        (true, true) => "It joins the work under way, whose one report covers both",
        (true, false) => "It waits for the next execution, and one report covers both",
        (false, _) => "It starts the spawn again",
    };
    println!("Sent to {handle}. {what}.");
    if accepted.note {
        println!(
            "{handle} isn't one of your spawns, so its answer comes only if it sends you one."
        );
    }
    println!("To wait for the report: meridian-next spawn wait {handle}");
}

fn print_waited((reason, state): &(WaitEnd, ThreadState), json: bool) -> io::Result<ExitCode> {
    print_thread(state, json, Some(*reason))?;
    Ok(match (reason, state.status) {
        (WaitEnd::Finished, Status::Ok) => ExitCode::SUCCESS,
        (WaitEnd::Finished, _) => ExitCode::FAILURE,
        _ => ExitCode::from(UNFINISHED),
    })
}

fn describe(state: &ThreadState) -> String {
    let status = json!(state.status);
    let status = status.as_str().unwrap_or_default().replace('_', " ");
    let mut text = format!("{} {status}", state.handle);
    if let Some(reason) = state.reason.as_ref().filter(|it| **it != status) {
        text += &format!(": {reason}");
    }
    text
}

/// The report alone goes to stdout when the spawn did well; what is wrong or missing is said first.
fn print_thread(state: &ThreadState, json: bool, waited: Option<WaitEnd>) -> io::Result<()> {
    if json {
        let mut value = serde_json::to_value(state)?;
        if let Some(reason) = waited {
            value["wait"] = json!(reason);
        }
        println!("{value}");
        return Ok(());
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
    let is_chat = state.assignment.is_empty();
    if is_chat && state.ended {
        lines.push(chat::how_to_continue(handle));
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
    if !lines.is_empty() {
        println!("{}", lines.join("\n"));
    }
    let gap = |printed: bool| if printed { "\n" } else { "" };
    if !state.report.is_empty() {
        println!("{}{}", gap(!lines.is_empty()), state.report);
    }
    if !state.unfinished_text.is_empty() {
        println!("\nUnfinished, not its answer:\n{}", state.unfinished_text);
    }
    Ok(())
}

async fn stop_daemon(json: bool) -> io::Result<ExitCode> {
    let home = Home::from_environment()?;
    let running = home.connect().await.ok();
    let was_running = running.is_some();
    if let Some(mut daemon) = running {
        daemon
            .send(&hello(ClientRequest::DaemonStop, None)?)
            .await?;
        match daemon.receive().await {
            Ok(Some(ClientResponse::Error { message })) => return Err(io::Error::other(message)),
            Ok(Some(ClientResponse::Stopping)) => {}
            Ok(Some(other)) => return Err(unexpected(&other)),
            // It was just leaving by itself, its program having been replaced.
            Ok(None) | Err(_) => {}
        }
        // It keeps the connection open until it has stopped.
        while let Ok(Some(_)) = daemon.receive::<ClientResponse>().await {}
    }
    match (json, was_running) {
        (true, _) => println!("{}", json!({"was_running": was_running})),
        (false, true) => println!("stopped"),
        (false, false) => println!("no daemon was running"),
    }
    Ok(ExitCode::SUCCESS)
}
