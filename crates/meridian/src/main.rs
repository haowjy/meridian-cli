//! `meridian-next`: the daemon, the shim, and the clients of both.

mod attach;
mod chat;
mod client;
mod command;
mod hook;
mod hub_commands;
mod mcp;

use client::{Client, unexpected};
use command::{Args, Command, absolute, asks_for_help, environment, parse_harness, parse_program};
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
    format!(
        "{CHAT_USAGE}{}{}{END_OF_USAGE}",
        command::USAGE,
        hub_commands::usage()
    )
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let Ok(args) = args else {
        return misuse("an argument isn't UTF-8");
    };
    if asks_for_help(&args) {
        match args[0].as_str() {
            "hub" => println!("{}", hub_commands::usage()),
            _ => println!("{}", usage()),
        }
        return ExitCode::SUCCESS;
    }
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["shim"] => shim::run().map(|()| ExitCode::SUCCESS),
        ["daemon"] => Home::from_environment()
            .and_then(daemon::run)
            .map(|()| ExitCode::SUCCESS),
        ["hook", "claude", event] => in_runtime(hook::claude(event)),
        ["mcp"] => in_runtime(mcp::serve()),
        ["hub", ..] => match hub_commands::Command::parse(args[1..].to_vec()) {
            Ok(command) => command.run(),
            Err(problem) => {
                eprintln!("meridian-next: {problem}\n\n{}", hub_commands::usage());
                return ExitCode::from(2);
            }
        },
        _ => match parse(args) {
            Ok(program) => in_runtime(program.run()),
            Err(problem) => return misuse(&problem),
        },
    };
    result.unwrap_or_else(|error| {
        eprintln!("meridian-next: {error}");
        ExitCode::FAILURE
    })
}

fn misuse(problem: &str) -> ExitCode {
    eprintln!("meridian-next: {problem}\n{}", usage());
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

fn parse(mut args: Vec<String>) -> Result<Program, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).take(2).collect();
    match words[..] {
        [] => Ok(Program::Chat(parse_chat(Args(args))?)),
        [option, ..] if option.starts_with("--") => Ok(Program::Chat(parse_chat(Args(args))?)),
        ["chat", ..] => Ok(Program::Chat(parse_chat(Args(args.split_off(1)))?)),
        ["attach", ..] => {
            let [handle] = Args(args.split_off(1)).positional("one handle")?;
            Ok(Program::Attach(handle))
        }
        ["daemon", "stop"] => {
            let mut args = Args(args.split_off(2));
            let json = args.flag("--json");
            let [] = args.positional("nothing more")?;
            Ok(Program::StopDaemon { json })
        }
        _ => Ok(Program::Command(Command::parse(args, true)?)),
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
    let passed = args.passed()?;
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
        begin_again: false,
        env: Vec::new(),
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
