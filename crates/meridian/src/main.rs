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
      Chat with an agent in this terminal; by default with Claude:
      `meridian-next -a tech-lead --prompt-file brief.md --from c12`
      -a, --agent <name>           one of the project's agents, as Mars knows it
      -s, --skills <name>[,...]    give it these skills of the project's too, with those that they bring along; repeatable,
                                   it works without --agent too: `meridian-next -s testing`
      -p, --prompt <text>          what it is told first, without your typing it
      --prompt-file <path>         the same from a file, or from stdin with -
      -f, --file <path>            a file that goes with the prompt: a short text as it is, anything else by its name.
                                   Repeatable. A relative path is from the directory you run this in, not --task-dir
      -m, --model <name>           which of the harness's models
      --effort <level>             how hard it thinks: none, minimal, low, medium, high, xhigh or max, where supported.
                                   auto leaves it to the harness. By default the agent's own, else `primary.effort`
      --approval <mode>            what it does unasked: open (everything), auto (a model of the harness's own decides) or
                                   confirm (you do). By default the agent's own mode, else `primary.approval`, else open.
                                   An agent's spawns are never more open than it is
      --yolo                       the same as --approval open
      --program <path>             run this instead of the harness's own program
      --arg <argument>             pass this to it; repeatable
      --task-dir <path>            the directory it works in; by default the one you are in. The CLI itself starts in
                                   the root of the project that you are in, for a linked worktree the main checkout,
                                   and its agent is told where to work
      --work <name>                the work item it is part of; by default that of the first --from
      --dry-run [--json]           start nothing, and print what would start: harness, model, effort, approval, directories and the
                                   CLI's command, and which rules of the agent's profile that CLI can't be held to
      --continue <handle>          go on with an ended chat, in its directory. With -p it goes on at once
      --from <handle>              start a new chat whose agent is told, with your first prompt, where the work of this
                                   session stands: a chat's or a spawn's, or several with more than one --from. What it
                                   is told is as of now, and expires if you don't write to it within 7 days. It gets
                                   nothing of the conversation. In the same project on this machine, the first session's
                                   directory and explicit choices of agent, harness, model and effort count here too,
                                   unless you name others. Its --approval carries over only if stricter and you haven't
                                   set one here: `meridian-next --from c12`
  meridian-next attach <handle>
      Watch a spawn. Each line typed is a message; /interrupt ends its reply. What it asks permission for waits while you
      are attached: /allow <id> [<answer>], also with your answer to a question of its, or /deny <id> [<why>]. Once nobody
      has been for 5 seconds, it is declined. One on another machine is <machine>/<handle>.
  meridian-next attach --tui <handle> [--model <name>] [--effort <level>] [--approval <mode>] [--program <path>]
                      [--arg <argument>]
      Go on with a spawn's conversation yourself, in the harness's own screen, which this terminal then shows. Only
      while the spawn doesn't work: it never interrupts one. Messages for the spawn come there until you leave it, and
      what you type makes no report. Not for a spawn on another machine, or an ACP agent.
  meridian-next mars <argument>...
      Run `mars`, which manages the project's agents and skills, with these arguments, also -h and --json:
      `meridian-next mars sync`. It is the one that lies beside this program, else the one
      on the PATH. It acts on the project around the directory you are in. In a
      session that is outside of any project it takes the session's, and says so; `mars --root <path>` names another.
  meridian-next daemon stop [--json]
      Stop the daemon. Running spawns and chats go on, and one of them soon starts it again, as the next command
      does.
      One that runs as a service also starts at your next login, but never just because it was stopped.
  meridian-next daemon
      Run the daemon here. Every other command starts it when it is needed.
";
const END_OF_USAGE: &str = "
A chat exits with its program's code, or with 128 and the number of the signal that ended it. `mars` exits with its own
code, or with 127 if it isn't installed.
-C <directory>, with any command, is as if you were there: `meridian-next -C ~/project spawn list`. --version prints the version.
Exit codes: 0 done, 1 failed, cancelled or refused, 2 wrong usage, 3 not finished yet.
State is kept in $MERIDIAN_NEXT_HOME, else in $MERIDIAN_HOME, which Python Meridian can share, and without
either in ~/.meridian-next.";

fn usage() -> String {
    let commands = format!(
        "{CHAT_USAGE}{}{}\n{}",
        fill::USAGE,
        command::usage(),
        hub_commands::usage()
    );
    // The end names the directory of the state, which is called the same for everyone.
    format!("{}\n{JSON_USAGE}\n{END_OF_USAGE}", usage_here(&commands))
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
        match args[0].as_str() {
            "hub" => println!("{}", hub_usage()),
            _ => println!("{}", usage()),
        }
        return ExitCode::SUCCESS;
    }
    let mut json = asks_for_json(&args);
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
        ["mcp"] => in_runtime(mcp::serve()),
        ["chat-bridge"] => in_runtime(bridge::run()),
        // It takes as long as it takes and makes this whole program slow, so it is no command of the agent's `meridian` tool.
        ["session", "index", ..] => {
            let mut args = Args::new(args[2..].to_vec());
            let anew = args.flag(fill::ANEW);
            match args.positional("only --anew") {
                Ok([]) => in_runtime(fill::run(anew)),
                Err(problem) => return misuse(&problem, json, ""),
            }
        }
        ["hub", ..] => match Preferences::here()
            .and_then(|it| hub_commands::Command::parse(args[1..].to_vec(), &it))
        {
            Ok(command) => {
                json |= command.json();
                command.run()
            }
            Err(problem) => return misuse(&problem, json, "hub "),
        },
        _ => {
            let preferences = match Preferences::here() {
                Ok(preferences) => preferences,
                Err(problem) => return misuse(&problem, json, ""),
            };
            json |= preferences.json;
            match parse(args, &preferences) {
                Ok(program) => in_runtime(program.run()),
                Err(problem) => return misuse(&problem, json, ""),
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
