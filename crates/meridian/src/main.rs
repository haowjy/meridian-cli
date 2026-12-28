//! `meridian-next`: the daemon, the shim, and the clients of both.

mod attach;
mod chat;
mod client;
mod command;
mod hook;
mod listing;
mod mcp;

use client::{Client, Preferences, code_of, refusal, unexpected};
use command::{
    Args, Command, absolute, asks_for_help, asks_for_json, environment, error_json, parse_harness,
    parse_program,
};
use meridian::transport::Home;
use meridian::wire::{ChatStartRequest, ClientRequest, ClientResponse};
use meridian::{daemon, shim};
use meridian_engine::adapter::HarnessKind;
use serde_json::json;
use std::io;
use std::process::ExitCode;

const CHAT_USAGE: &str = "\
usage:
  meridian-next [chat] [--harness <claude|codex|fake>] [options]
      Chat with an agent in this terminal; by default with Claude.
      --agent <name>               one of the project's agents, as Mars knows it; in Claude only
      --model <name>               which of the harness's models
      --program <path>             run this instead of the harness's own program
      --arg <argument>             pass this to it; repeatable
      --cwd <path>                 where it works; by default here
      --continue <handle>          go on with an ended chat, in its directory
  meridian-next attach <handle>
      Watch a spawn. Each line typed is a message; /interrupt ends its reply, /allow <id> and /deny <id>
      answer a permission request.
  meridian-next daemon stop [--json]
      Stop the daemon. Running spawns go on, and one of them soon starts it again.
  meridian-next daemon
      Run the daemon here. Every other command starts it when it is needed.
";
const END_OF_USAGE: &str = "
A chat exits with its program's code, or with 128 and the number of the signal that ended it.
Exit codes: 0 done, 1 failed, cancelled or refused, 2 wrong usage, 3 not finished yet.
State is kept in $MERIDIAN_NEXT_HOME, or ~/.meridian-next without it.";

fn usage() -> String {
    format!("{CHAT_USAGE}{}{END_OF_USAGE}", command::USAGE)
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let Ok(args) = args else {
        return misuse("an argument isn't UTF-8", false);
    };
    if asks_for_help(&args) {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let mut json = asks_for_json(&args);
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["shim"] => shim::run().map(|()| ExitCode::SUCCESS),
        ["daemon"] => Home::from_environment()
            .and_then(daemon::run)
            .map(|()| ExitCode::SUCCESS),
        ["hook", "claude", event] => in_runtime(hook::claude(event)),
        ["mcp"] => in_runtime(mcp::serve()),
        _ => {
            let preferences = match Preferences::here() {
                Ok(preferences) => preferences,
                Err(problem) => return misuse(&problem, json),
            };
            json |= preferences.json;
            match parse(args, &preferences) {
                Ok(program) => in_runtime(program.run()),
                Err(problem) => return misuse(&problem, json),
            }
        }
    };
    result.unwrap_or_else(|error| {
        match json {
            true => println!("{}", error_json(code_of(&error), &error.to_string())),
            false => eprintln!("meridian-next: {error}"),
        }
        ExitCode::FAILURE
    })
}

fn misuse(problem: &str, json: bool) -> ExitCode {
    match json {
        true => println!("{}", error_json("usage", problem)),
        false => eprintln!("meridian-next: {problem}\n{}", usage()),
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
    Chat(ChatStartRequest),
    Attach(String),
    StopDaemon { json: bool },
    Command(Command),
}

fn parse(mut args: Vec<String>, preferences: &Preferences) -> Result<Program, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).take(2).collect();
    match words[..] {
        [] => Ok(Program::Chat(parse_chat(Args::new(args))?)),
        [option, ..] if option.starts_with("--") => Ok(Program::Chat(parse_chat(Args::new(args))?)),
        ["chat", ..] => Ok(Program::Chat(parse_chat(Args::new(args.split_off(1)))?)),
        ["attach", ..] => {
            let [handle] = Args::new(args.split_off(1)).positional("one handle")?;
            Ok(Program::Attach(handle))
        }
        ["daemon", "stop"] => {
            let mut args = Args::new(args.split_off(2));
            let json = args.flag("--json") || preferences.json;
            let [] = args.positional("nothing more")?;
            Ok(Program::StopDaemon { json })
        }
        _ => Ok(Program::Command(Command::parse(args, true, preferences)?)),
    }
}

impl Program {
    async fn run(self) -> io::Result<ExitCode> {
        let client = Client::from_environment()?;
        match self {
            Self::Chat(request) => chat::chat(&client, request, environment()).await,
            Self::Attach(handle) => attach::attach(&client, handle, environment()).await,
            Self::StopDaemon { json } => stop_daemon(&client, json).await,
            Self::Command(command) => {
                let reply = command.perform(&client).await?;
                if !reply.text.is_empty() {
                    println!("{}", reply.text);
                }
                Ok(reply.code.into())
            }
        }
    }
}

fn parse_chat(mut args: Args) -> Result<ChatStartRequest, String> {
    let passed = args.values("--arg")?;
    let resume = args.value("--continue")?;
    let harness = parse_harness(&mut args)?;
    let agent = args.value("--agent")?;
    let cwd = args.value("--cwd")?;
    if resume.is_some() && (harness.is_some() || agent.is_some() || cwd.is_some()) {
        return Err("a continued chat keeps its agent, harness and directory".to_owned());
    }
    let program = parse_program(&mut args)?;
    let model = args.value("--model")?;
    let [] = args.positional("only options")?;
    if harness == Some(HarnessKind::Fake) && program.is_none() {
        return Err("--harness fake needs a --program".to_owned());
    }
    Ok(ChatStartRequest {
        harness: match resume.is_some() || agent.is_some() {
            true => harness,
            false => harness.or(Some(HarnessKind::Claude)),
        },
        resume,
        program,
        args: passed,
        model,
        cwd: absolute(cwd.unwrap_or_else(|| ".".to_owned()))?,
        terminal: chat::terminal(),
        begin_again: false,
        env: Vec::new(),
        agent,
    })
}

async fn stop_daemon(client: &Client, json: bool) -> io::Result<ExitCode> {
    let home = Home::from_environment()?;
    let running = home.connect().await.ok();
    let was_running = running.is_some();
    if let Some(mut daemon) = running {
        daemon
            .send(&client.opening(ClientRequest::DaemonStop, None))
            .await?;
        match daemon.receive().await {
            Ok(Some(ClientResponse::Error { message, code })) => {
                return Err(refusal(message, code));
            }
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
