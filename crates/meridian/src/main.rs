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

use client::{Client, Preferences, code_of, program, usage_here};
use command::{
    Args, Command, JSON_USAGE, absolute, asks_for_help, asks_for_json, environment, error_json,
    parse_approval, parse_effort, parse_harness, parse_program,
};
use meridian::plain::{aside, plain};
use meridian::transport::{FAILED, Home};
use meridian::wire::ChatStartRequest;
use meridian::{daemon, service, shim};
use meridian_engine::adapter::HarnessKind;
use serde_json::json;
use std::io::{self, Write};
use std::process::ExitCode;

const CHAT_USAGE: &str = "\
usage:
  meridian-next [chat] [--harness <claude|codex|opencode|pi|agy|fake>] [options]
      Chat with an agent in this terminal; by default with Claude.
      --agent <name>               one of the project's agents, as Mars knows it
      --skills <name>[,<name>...]  give it these skills of the project's too, with those that they bring along; repeatable,
                                   also -s, and works without --agent: `meridian-next --skills testing`
      --model <name>               which of the harness's models
      --effort <level>             how hard it thinks: none, minimal, low, medium, high, xhigh or max, where supported.
                                   auto leaves it to the harness. By default the agent's own, else `primary.effort`
      --approval <mode>            what it does unasked: open (everything), auto (a model of the harness's own decides) or
                                   confirm (you do). By default the agent's own mode, else `primary.approval`, else open.
                                   An agent's spawns are never more open than it is
      --program <path>             run this instead of the harness's own program
      --arg <argument>             pass this to it; repeatable
      --task-dir <path>            the directory it works in; by default the one you are in. The CLI itself starts in
                                   the root of the project that you are in, for a linked worktree the main checkout,
                                   and its agent is told where to work
      --continue <handle>          go on with an ended chat, in its directory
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
      `meridian-next mars sync`. It has to be on the PATH. It acts on the project around the directory you are in. In a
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
Exit codes: 0 done, 1 failed, cancelled or refused, 2 wrong usage, 3 not finished yet.
State is kept in $MERIDIAN_NEXT_HOME, else in $MERIDIAN_HOME, which Python Meridian can share, and without
either in ~/.meridian-next.";

fn usage() -> String {
    let commands = format!(
        "{CHAT_USAGE}{}\n{}",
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
    let mut args = std::env::args_os().skip(1);
    // Before anything here reads an argument: they are Mars's, whatever they look like.
    if args.next().is_some_and(|it| it == "mars") {
        return mars_command::run(args.collect());
    }
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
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
    Chat(Box<ChatStartRequest>),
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
        [] => Ok(Program::Chat(parse_chat(Args::new(args))?)),
        [option, ..] if option.starts_with("--") || option == "-s" => {
            Ok(Program::Chat(parse_chat(Args::new(args))?))
        }
        ["chat", ..] => Ok(Program::Chat(parse_chat(Args::new(args.split_off(1)))?)),
        ["attach", ..] => {
            let mut args = Args::new(args.split_off(1));
            let machine = args.value("--machine")?;
            if args.flag("--tui") {
                let mut request = chat_request(&mut args)?;
                let [handle] = args.positional("one handle")?;
                request.resume = Some(match machine {
                    Some(machine) => format!("{machine}/{handle}"),
                    None => handle,
                });
                return Ok(Program::Chat(request));
            }
            let [handle] = args.positional("one handle")?;
            Ok(Program::Attach { handle, machine })
        }
        ["daemon", "stop"] => {
            let mut args = Args::new(args.split_off(2));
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
            Self::Chat(request) => {
                client.asks_person = person::is_here();
                chat::chat(&client, *request, environment()).await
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

fn parse_chat(mut args: Args) -> Result<Box<ChatStartRequest>, String> {
    if args.value("--machine")?.is_some() {
        return Err(
            "a chat runs in this terminal; start it on the other machine itself".to_owned(),
        );
    }
    let mut request = chat_request(&mut args)?;
    let resume = args.value("--continue")?;
    let from = args.sources();
    if resume.is_some() && !from.is_empty() {
        return Err(
            "--from can't be combined with --continue, which has the whole conversation already"
                .to_owned(),
        );
    }
    let harness = parse_harness(&mut args)?;
    let agent = args.value("--agent")?;
    let skills = args.skills()?;
    let task_dir = args.value("--task-dir")?;
    let names_another = harness.is_some() || agent.is_some() || !skills.is_empty();
    if resume.is_some() && (names_another || task_dir.is_some()) {
        return Err("a continued chat keeps its agent, skills, harness and directory".to_owned());
    }
    let [] = args.positional("only options")?;
    if harness == Some(HarnessKind::Fake) && request.program.is_none() {
        return Err("--harness fake needs a --program".to_owned());
    }
    request.task_dir = task_dir.map(absolute).transpose()?;
    (request.resume, request.agent, request.skills) = (resume, agent, skills);
    (request.harness, request.from) = (harness, from);
    Ok(request)
}

/// What a chat may be given anew each time that it is opened.
fn chat_request(args: &mut Args) -> Result<Box<ChatStartRequest>, String> {
    Ok(Box::new(ChatStartRequest {
        resume: None,
        harness: None,
        program: parse_program(args)?,
        args: args.values("--arg")?,
        model: args.value("--model")?,
        effort: parse_effort(args)?,
        approval: parse_approval(args)?,
        caller_dir: Some(absolute(".")?),
        task_dir: None,
        terminal: chat::terminal(),
        env: Vec::new(),
        agent: None,
        skills: Vec::new(),
        from: Vec::new(),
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
