//! `meridian-next`: the daemon, the shim, and the clients of both.

mod attach;
mod bridge;
mod chat;
mod client;
mod command;
mod confirm;
mod hook;
mod hub_commands;
mod listing;
mod mars_command;
mod mcp;
mod person;
mod review;
mod sent;
mod session_log;
mod session_search;

use client::{Client, Preferences, code_of, program, usage_here};
use command::{
    Args, Command, How, JSON_USAGE, Reading, Start, absolute, asks_for_help, asks_for_json,
    environment, error_json, take_directory,
};
use meridian::plain::{aside, plain};
use meridian::transport::{FAILED, Home};
use meridian::wire::{BUILD, ChatStartRequest, LONGEST_FIRST_PROMPT};
use meridian::{daemon, service, shim};
use meridian_engine::adapter::HarnessKind;
use serde_json::json;
use session_search::fill;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

const CHAT_USAGE: &str = "\
usage:
  meridian-next [chat] [--harness <claude|codex|opencode|pi|agy|fake>] [options]
      Chat with an agent in this terminal (default: Claude):
      `meridian-next -a tech-lead --prompt-file brief.md --from c12`
      -a, --agent <name>           agent profile from Mars
      -s, --skills <name>[,...]    add skills (with dependencies); repeatable, works without -a
      -p, --prompt <text>          initial prompt sent automatically
      --prompt-file <path>         initial prompt from a file (- for stdin)
      -f, --file <path>            attach a file (short text inline, else by path; repeatable; relative to cwd, not --task-dir)
      -m, --model <name>           model override
      --effort <level>             none, minimal, low, medium, high, xhigh, max, or auto for the harness's own (default: agent's own,
                                   else primary.effort)
      --approval <mode>            open (asks nothing), auto (CLI's model decides), or confirm (you decide). Default: agent's own, else
                                   primary.approval, else open. An agent's spawns are never more open than it is
      --yolo                       same as --approval open
      --program <path>             override the harness binary
      --arg <argument>             extra argument for the CLI (repeatable)
      --task-dir <path>            directory to work in (default: cwd). The agent is told it; the CLI itself starts in the project root
                                   (main checkout for a linked worktree)
      --work <name>                work item (default: first --from's)
      --dry-run [--json]           print what would start, and which rules of the profile the CLI can't be held to, without starting it
      --continue <handle>          continue an ended chat, with its agent, skills, harness, directory and work item (-p sends at once)
      --from <handle>              start a new chat briefed on a session's status and report (repeatable; expires after 7 days;
                                   does not copy the conversation). In the same project here, the first source's directory and
                                   explicit agent, harness, model and effort carry over unless overridden; naming another -a puts
                                   its profile above what the source had. Its --approval carries over only if stricter and you
                                   set none
      A chat exits with its program's code, or 128 and the number of the signal that ended it.";

const ATTACH_USAGE: &str = "\
usage:
  meridian-next attach <handle> [--machine <machine>]
      Watch a spawn. Typed lines send messages; /interrupt stops its reply. Permission requests wait while you are attached:
      /allow <id> [<answer>], also to answer a question of its, or /deny <id> [<why>]. With nobody attached for 5s they are
      declined. Remote: <machine>/<handle>.
  meridian-next attach --tui <handle> [--model <name>] [--effort <level>] [--approval <mode>] [--program <path>] [--arg <argument>]
      Take over an idle spawn's conversation in its CLI's TUI. Messages arrive there until you exit; your turns make no report.
      Not for remote or ACP spawns.";

const DAEMON_USAGE: &str = "\
usage:
  meridian-next daemon
      Run the daemon in the foreground. Other commands start it automatically.
  meridian-next daemon stop [--json]
      Stop the daemon. Running spawns and chats continue, and one of them or the next command soon starts it again.
      One that runs as a service also starts at your next login.";

const EXIT_CODES: &str =
    "Exit codes: 0 done, 1 failed/cancelled/refused, 2 wrong usage, 3 not finished yet.";

const END_OF_USAGE: &str = "\
-C <directory>, with any command, runs as if in that directory. --version prints the version.
State: $MERIDIAN_NEXT_HOME, else $MERIDIAN_HOME, else ~/.meridian-next.";

fn usage() -> String {
    let other = "\
\x20 meridian-next session index      bring the search index up to date
  meridian-next attach             watch a spawn or take over its TUI
  meridian-next mars               run mars for this project's agents and skills
  meridian-next daemon             run or stop the daemon
  meridian-next hub                join, leave, list and trust machines in a hub";
    let commands = format!(
        "{CHAT_USAGE}\n\nCommands (run `meridian-next <command> -h` for options):\n{}{other}",
        command::summary_lines(),
    );
    // The end names the directory of the state, which is called the same for everyone.
    format!(
        "{}\n\n{JSON_USAGE}\n{EXIT_CODES}\n{END_OF_USAGE}",
        usage_here(&commands)
    )
}

fn help_for(args: &[String]) -> String {
    match args.first().map(String::as_str) {
        Some("hub") => hub_usage(),
        // What these take of --json is in their own text.
        Some("chat") => usage_here(CHAT_USAGE),
        Some("attach") => usage_here(ATTACH_USAGE),
        Some("daemon") => usage_here(DAEMON_USAGE),
        Some("session") if args.get(1).map(String::as_str) == Some("index") => {
            usage_here(fill::USAGE)
        }
        _ => match command::help_for(args) {
            Some(text) => format!("{}\n\n{JSON_USAGE}\n{EXIT_CODES}", usage_here(&text)),
            None => usage(),
        },
    }
}

/// The command that these arguments are for, as its `-h` is asked for.
fn command_of(args: &[String]) -> String {
    let name = match args.first().map(String::as_str) {
        Some(name @ ("attach" | "daemon" | "hub")) => Some(name),
        Some("session") if args.get(1).map(String::as_str) == Some("index") => {
            Some("session index")
        }
        _ => command::named(args).map(|it| it.name),
    };
    name.map_or(String::new(), |it| format!("{it} "))
}

fn hub_usage() -> String {
    format!("{}\n{JSON_USAGE}", usage_here(&hub_commands::usage()))
}

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match take_directory(&mut args) {
        Ok(None) => {}
        Ok(Some(directory)) => {
            if let Err(why) = std::env::set_current_dir(&directory) {
                let directory = Path::new(&directory).display();
                return misuse(&format!("-C {directory}: {why}"), false, "");
            }
        }
        Err(problem) => return misuse(&problem, false, ""),
    }
    // Before anything here reads an argument: they are Mars's, whatever they look like.
    if args.first().is_some_and(|it| it == "mars") {
        return mars_command::run(args.split_off(1));
    }
    let args: Result<Vec<String>, _> = args.into_iter().map(OsString::into_string).collect();
    let Ok(args) = args else {
        return misuse("an argument isn't UTF-8", false, "");
    };
    if asks_for_help(&args) {
        println!("{}", help_for(&args));
        return ExitCode::SUCCESS;
    }
    let mut json = asks_for_json(&args);
    let of = command_of(&args);
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--version" | "-V" | "-v"] => {
            println!("meridian-next {BUILD}");
            return ExitCode::SUCCESS;
        }
        ["shim"] => shim::run().map(|()| ExitCode::SUCCESS),
        ["daemon"] => Home::from_environment()
            .and_then(daemon::run)
            .map(|()| ExitCode::SUCCESS),
        ["daemon", "--service"] => daemon::run_as_service(),
        ["service", home] => service::run(home.as_ref()).map(|()| ExitCode::SUCCESS),
        ["hook", cli, "pre-tool-use", policy] => return hook::decide(cli, policy),
        ["hook", "agy", chat] => in_runtime(hook::ask_chat(chat)),
        ["hook", cli, event] => in_runtime(hook::run(cli, event)),
        // What Python Meridian and Mars have put into the CLIs' own settings. Every session reads those, and here `meridian` is this
        // program. Nothing but the tool has anything to do in one of ours.
        ["mcp"] | ["harness-mcp", _] => in_runtime(mcp::serve()),
        ["statusline", "render", ..] | ["hooks", "list" | "run", ..] | ["harness-hook", ..] => {
            return ExitCode::SUCCESS;
        }
        ["chat-bridge"] => in_runtime(bridge::run()),
        // It takes as long as it takes and makes this whole program slow, so it is no command of the agent's `meridian` tool.
        ["session", "index", ..] => {
            let mut args = Args::new(args[2..].to_vec());
            let anew = args.flag(fill::ANEW);
            let background = args.flag(fill::BACKGROUND);
            match args.positional("only --anew") {
                Ok([]) => in_runtime(fill::run(anew, background)),
                Err(problem) => return misuse(&problem, json, &of),
            }
        }
        ["hub", ..] => match Preferences::here()
            .and_then(|it| hub_commands::Command::parse(args[1..].to_vec(), &it))
        {
            Ok(command) => {
                json |= command.json();
                command.run()
            }
            Err(problem) => return misuse(&problem, json, &of),
        },
        _ => {
            let preferences = match Preferences::here() {
                Ok(preferences) => preferences,
                Err(problem) => return misuse(&problem, json, &of),
            };
            json |= preferences.json;
            match parse(args, &preferences) {
                Ok(program) => in_runtime(program.run()),
                Err(problem) => return misuse(&problem, json, &of),
            }
        }
    };
    result.unwrap_or_else(|error| {
        match json {
            true => println!("{}", error_json(code_of(&error), &error.to_string())),
            false => aside(&format!("{FAILED}{}", plain(&error.to_string()))),
        }
        ExitCode::FAILURE
    })
}

/// `of` is empty, or a command and a space.
fn misuse(problem: &str, json: bool, of: &str) -> ExitCode {
    match json {
        true => println!("{}", error_json("usage", problem)),
        // Not all of the usage, which would push this off the screen.
        false => aside(&format!(
            "{FAILED}{problem}\n`{} {of}-h` shows how it is used.",
            program()
        )),
    }
    ExitCode::from(2)
}

fn in_runtime(command: impl Future<Output = io::Result<ExitCode>>) -> io::Result<ExitCode> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(command)
}

enum Program {
    /// And whether what it would start is to be told in JSON.
    Chat(Box<ChatStartRequest>, bool),
    Attach {
        handle: String,
        machine: Option<String>,
    },
    StopDaemon {
        json: bool,
    },
    Command(Command),
}

fn parse(mut args: Vec<String>, preferences: &Preferences) -> Result<Program, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).take(2).collect();
    match words[..] {
        [] => parse_chat(Args::new(args)),
        [option, ..] if option.starts_with('-') => parse_chat(Args::new(args)),
        ["chat", ..] => parse_chat(Args::new(args.split_off(1))),
        ["attach", ..] => {
            let mut args = Args::new(args.split_off(1));
            let machine = args.value("--machine")?;
            if args.flag("--tui") {
                let mut request = chat_request(How::read(&mut args, false)?)?;
                let [handle] = args.positional("one handle")?;
                request.resume = Some(match machine {
                    Some(machine) => format!("{machine}/{handle}"),
                    None => handle,
                });
                return Ok(Program::Chat(request, false));
            }
            let [handle] = args.positional("one handle")?;
            Ok(Program::Attach { handle, machine })
        }
        ["daemon", "stop"] => {
            let mut args = Args::new(args[2..].to_vec());
            let json = args.flag("--json") || preferences.json;
            let [] = args.positional("nothing more")?;
            Ok(Program::StopDaemon { json })
        }
        _ => Ok(Program::Command(Command::parse(args, preferences)?)),
    }
}

impl Program {
    async fn run(self) -> io::Result<ExitCode> {
        let mut client = Client::from_environment()?;
        match self {
            Self::Chat(request, json) => {
                client.asks_person = !json && person::is_here();
                chat::chat(&client, *request, environment(), json).await
            }
            Self::Attach { handle, machine } => {
                client.machine = machine;
                attach::attach(client, handle, environment(), person::is_here()).await
            }
            Self::StopDaemon { json } => stop_daemon(&client, json).await,
            Self::Command(command) => {
                client.asks_person = !command.json && person::is_here();
                let reply = command.perform(client).await?;
                let code = reply.code;
                if !reply.text.is_empty() {
                    let mut out = io::stdout().lock();
                    writeln!(out, "{}", reply.text)?;
                    out.flush()?;
                }
                reply.confirm().await;
                Ok(code.into())
            }
        }
    }
}

fn parse_chat(mut args: Args) -> Result<Program, String> {
    if args.value("--machine")?.is_some() {
        return Err(
            "a chat runs in this terminal; start it on the other machine itself".to_owned(),
        );
    }
    if args.any_of(&["--fork"]).is_some() {
        return Err(
            "a chat can't begin as a copy. --from starts one that is told where the work stands, --continue goes on \
             with an ended one, and `spawn --fork` copies one for a spawn"
                .to_owned(),
        );
    }
    if args.any_of(&["--env"]).is_some() {
        return Err(
            "a chat has the environment of this command: NAME=VALUE meridian-next ...".to_owned(),
        );
    }
    let start = Start::read(&mut args, "chat", false)?;
    let json = args.flag("--json");
    let [] = args.positional("only options")?;
    if json && !start.dry_run {
        return Err("a chat takes this terminal, so --json goes only with --dry-run".to_owned());
    }
    if start.harness == Some(HarnessKind::Fake) && start.how.program.is_none() {
        return Err("--harness fake needs a --program".to_owned());
    }
    if start.resume.is_some() && start.work.is_some() {
        return Err("a continued chat keeps its work item".to_owned());
    }
    let mut request = chat_request(start.how)?;
    request.task_dir = start.task_dir.map(absolute).transpose()?;
    if start.prompt.is_given() || start.prompt.has_files() {
        let text = start.prompt.text(&Reading {
            for_tool: false,
            is_elsewhere: false,
            most: LONGEST_FIRST_PROMPT,
        });
        let text = text.map_err(|why| why.to_string())?;
        request.prompt = Some(text).filter(|it| !it.trim().is_empty());
    }
    (request.resume, request.agent, request.skills) = (start.resume, start.agent, start.skills);
    (request.harness, request.from, request.work) = (start.harness, start.from, start.work);
    request.dry_run = start.dry_run;
    Ok(Program::Chat(request, json))
}

/// What a chat may be given anew each time that it is opened.
fn chat_request(how: How) -> Result<Box<ChatStartRequest>, String> {
    Ok(Box::new(ChatStartRequest {
        resume: None,
        harness: None,
        program: how.program,
        args: how.args,
        model: how.model,
        effort: how.effort,
        approval: how.approval,
        caller_dir: Some(absolute(".")?),
        task_dir: None,
        terminal: chat::terminal(),
        env: Vec::new(),
        agent: None,
        skills: Vec::new(),
        from: Vec::new(),
        work: None,
        prompt: None,
        dry_run: false,
    }))
}

async fn stop_daemon(client: &Client, json: bool) -> io::Result<ExitCode> {
    let home = Home::open(&Home::environment_root()?)?;
    let was_running = service::stop(&home, client.origin.clone()).await?;
    match (json, was_running) {
        (true, _) => println!("{}", json!({"was_running": was_running})),
        (false, _) if home.has_service() => {
            println!("stopped, until something needs it or you next log in");
        }
        (false, true) => println!("stopped"),
        (false, false) => println!("no daemon was running"),
    }
    Ok(ExitCode::SUCCESS)
}
