//! `meridian-next`: the daemon, the worker, and the client of both.

use meridian::transport::{Home, error};
use meridian::wire::{ClientRequest, ClientResponse, Opening, SpawnRequest, Status, ThreadState};
use meridian::{daemon, worker};
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  meridian-next spawn --program <path> [--arg <argument>]... [--prompt <text>] [--bg]
      Run the program as an agent and print its answer. --bg prints its handle and returns.
  meridian-next spawn show <handle> [--json]
      Show how a spawn stands.
  meridian-next daemon stop
      Stop the daemon. Running spawns go on, and one of them soon starts it again.
  meridian-next daemon
      Run the daemon here. Every other command starts it when it is needed.

State is kept in $MERIDIAN_NEXT_HOME, or ~/.meridian-next without it.";

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let Ok(args) = args else {
        eprintln!("meridian-next: an argument isn't UTF-8");
        return ExitCode::from(2);
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["worker"] => worker::run().map(|()| ExitCode::SUCCESS),
        ["daemon"] => Home::from_environment()
            .and_then(daemon::run)
            .map(|()| ExitCode::SUCCESS),
        ["daemon", "stop"] => in_runtime(stop()),
        ["spawn", "show", handle] => in_runtime(show(handle, false)),
        ["spawn", "show", handle, "--json"] => in_runtime(show(handle, true)),
        ["-h" | "--help"] | ["spawn" | "daemon", "-h" | "--help"] => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        ["spawn", options @ ..] => match parse_spawn(options) {
            Ok((request, background)) => in_runtime(spawn(request, background)),
            Err(problem) => return misuse(&problem),
        },
        _ => return misuse("unknown command"),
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

fn parse_spawn(options: &[&str]) -> Result<(SpawnRequest, bool), String> {
    let mut program = None;
    let mut args = Vec::new();
    let mut prompt = String::new();
    let mut background = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let mut value = || options.next().ok_or(format!("{option} needs a value"));
        match *option {
            "--program" => program = Some(PathBuf::from(value()?)),
            "--arg" => args.push(value()?.to_string()),
            "--prompt" => prompt = value()?.to_string(),
            "--bg" => background = true,
            _ => return Err(format!("unknown option {option}")),
        }
    }
    let mut program = program.ok_or("--program is required")?;
    // A bare name is looked up on PATH. The daemon has another working directory.
    if program.components().count() > 1 {
        program = std::path::absolute(&program).map_err(|error| error.to_string())?;
    }
    let env = std::env::vars_os().filter_map(|(name, value)| {
        let name = name.into_string().ok()?;
        let Ok(value) = value.into_string() else {
            eprintln!("meridian-next: {name} isn't UTF-8, so the agent runs without it");
            return None;
        };
        Some((name, value))
    });
    let request = SpawnRequest {
        prompt,
        program,
        args,
        cwd: std::env::current_dir().map_err(|error| error.to_string())?,
        env: env.collect(),
    };
    Ok((request, background))
}

async fn ask(request: ClientRequest) -> io::Result<ClientResponse> {
    let home = Home::from_environment()?;
    let mut daemon = home.connect_or_start(&std::env::current_exe()?).await?;
    daemon.send(&Opening::Client(request)).await?;
    match daemon.receive().await? {
        Some(ClientResponse::Error { message }) => Err(io::Error::other(message)),
        Some(response) => Ok(response),
        None => Err(gone()),
    }
}

fn gone() -> io::Error {
    let kind = io::ErrorKind::ConnectionReset;
    error(kind, "the daemon ended before it answered")
}

async fn ask_thread(handle: &str, wait: bool) -> io::Result<ThreadState> {
    let handle = handle.to_owned();
    match ask(ClientRequest::SpawnShow { handle, wait }).await? {
        ClientResponse::Thread(state) => Ok(state),
        other => Err(io::Error::other(format!("unexpected answer {other:?}"))),
    }
}

async fn spawn(request: SpawnRequest, background: bool) -> io::Result<ExitCode> {
    let handle = match ask(ClientRequest::Spawn(request)).await? {
        ClientResponse::Spawned { handle } => handle,
        other => return Err(io::Error::other(format!("unexpected answer {other:?}"))),
    };
    if background {
        println!("{handle}");
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!("{handle} started");
    let state = loop {
        match ask_thread(&handle, true).await {
            // The next daemon knows the spawn too.
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
            state => break state?,
        }
    };
    println!("{}", state.last_text);
    if state.status == Status::Ok {
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!("{}", describe(&state));
    Ok(ExitCode::FAILURE)
}

fn describe(state: &ThreadState) -> String {
    let status = serde_json::json!(state.status);
    let mut text = format!("{} {}", state.handle, status.as_str().unwrap_or_default());
    if let Some(error) = &state.error {
        text += &format!(": {error}");
    }
    text
}

async fn show(handle: &str, json: bool) -> io::Result<ExitCode> {
    let state = ask_thread(handle, false).await?;
    if json {
        println!("{}", serde_json::to_string(&state)?);
    } else {
        println!("{}", describe(&state));
        if !state.last_text.is_empty() {
            println!("\n{}", state.last_text);
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn stop() -> io::Result<ExitCode> {
    let home = Home::from_environment()?;
    let Ok(mut daemon) = home.connect().await else {
        println!("no daemon was running");
        return Ok(ExitCode::SUCCESS);
    };
    daemon
        .send(&Opening::Client(ClientRequest::DaemonStop))
        .await?;
    match daemon.receive().await? {
        Some(ClientResponse::Stopping) => {}
        _ => return Err(gone()),
    }
    // It keeps the connection open until it has stopped.
    while let Ok(Some(_)) = daemon.receive::<ClientResponse>().await {}
    println!("stopped");
    Ok(ExitCode::SUCCESS)
}
