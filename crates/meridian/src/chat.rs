//! A chat: the CLI has this terminal to itself, and this program waits beside it. Nothing passes through
//! here, so the CLI runs on when this program is killed.
//!
//! **A chat's CLI has the terminal to itself** (`chat.rs`). `meridian-next` starts it, waits beside it and relays
//! nothing, so the CLI runs on when `meridian-next` is killed. Its environment is made there, and goes to the daemon too
//! (never written to disk) for Mars, CLI checks and any server's shim. A shell with job control takes the terminal back
//! once `meridian-next` is dead, and Claude then exits: only a relay could prevent that.

mod agy;

use crate::client::{Client, unexpected};
use crate::command::{how_to_continue, would_start};
use meridian::ignore_interrupts;
use meridian::image::Image;
use meridian::limits::{PROXY_SECRET_VARIABLE, child_environment, with_configured};
use meridian::plain::{aside, plain};
use meridian::transport::Home;
use meridian::wire::{
    ChatLaunch, ChatStartRequest, ClientRequest, ClientResponse, ShimOf, TerminalInfo,
};
use meridian_engine::adapter::{Surroundings, agy_tui, tui_resumes_by};
use meridian_engine::{AttemptSpec, LaunchMode, cleanup_attempt, start_cli};
use serde_json::Value;
use std::io::{self, IsTerminal};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;
use tokio::task::{LocalSet, spawn_blocking};

/// How long herdr gets to name the terminal. The chat starts without a name otherwise.
const NAME_LIMIT: Duration = Duration::from_millis(500);

pub async fn chat(
    client: &Client,
    mut request: ChatStartRequest,
    env: Vec<(String, String)>,
    json: bool,
) -> io::Result<ExitCode> {
    let home = Home::from_environment()?;
    request.env = env.clone();
    let mut launch = match client.ask(ClientRequest::ChatStart(request)).await? {
        ClientResponse::ChatLaunch(launch) => launch,
        ClientResponse::WouldStart(it) => {
            println!("{}", plain(&would_start(&it, json)?));
            return Ok(ExitCode::SUCCESS);
        }
        other => return Err(unexpected(&other)),
    };
    for warning in &launch.warnings {
        aside(&format!("Warning: {}", plain(warning)));
    }
    let (handle, proc_num) = (launch.handle.clone(), launch.proc_num);
    let exited = |code, signal| ClientRequest::ChatExited {
        handle: handle.clone(),
        proc_num,
        code,
        signal,
    };
    let (attempt_id, record_path) = (launch.attempt_id.clone(), launch.record_path.clone());
    let configured = launch.env.iter().map(|(name, value)| (name, value));
    let of_cli = with_configured(env.clone(), configured);
    let directory = launch.cwd.clone();
    let started = ignore_interrupts(true).and_then(|()| {
        let hook = agy::hook_name(&home, &handle, proc_num);
        let links = agy::prepare(&mut launch, &hook)?;
        let program = launch.program.clone();
        let mut spec = spec(launch, of_cli.clone(), &home)?;
        let agy = match links {
            None => None,
            Some(links) => {
                let way = agy::Way::new()?;
                let token = way.variable();
                let token = token.map(|(name, value)| (name.into(), value.into()));
                spec.env.push(agy_tui::runner_marker());
                spec.env.extend(token);
                Some((links, program, way, Image::own(&home)?.path))
            }
        };
        let (cli, _) = start_cli(spec).map_err(io::Error::other)?;
        Ok((cli, agy))
    });
    let (mut cli, agy) = match started {
        Ok(started) => started,
        Err(error) => {
            ignore_interrupts(false)?;
            // Nothing can start under this attempt any more, so the daemon needn't wait for it.
            let _ = cleanup_attempt(&attempt_id, &record_path, Duration::ZERO);
            let _ = client.ask(exited(None, None)).await;
            return Err(error);
        }
    };
    // The daemon also finds the record, and later the exit, by itself. This is only sooner, and says
    // how it exited.
    let started = ClientRequest::ChatStarted {
        handle: handle.clone(),
        proc_num,
    };
    let _ = client.ask(started).await;
    let mut differs = None;
    let exit = match agy {
        None => cli.wait().map_err(io::Error::other)?,
        Some((mut links, program, way, daemon)) => {
            let chat = ShimOf {
                thread_handle: handle.clone(),
                proc_num,
                shim_key: links.shim_key.clone(),
            };
            let pid = cli.record().pid;
            let beside = async {
                let follower =
                    agy::Client::start(home, daemon, chat, &mut links, program, way, pid);
                let exit = spawn_blocking(move || cli.wait().map_err(io::Error::other)).await?;
                follower.leave().await;
                exit
            };
            let exit = LocalSet::new().run_until(beside).await?;
            differs = links.differs();
            exit
        }
    };
    ignore_interrupts(false)?;
    if let Some(warning) = differs {
        aside(&format!("Warning: {}", plain(&warning)));
    }
    let shown = match client.ask(exited(exit.code, exit.signal)).await {
        Ok(ClientResponse::ChatExited { shown_handle }) => shown_handle,
        _ => handle.clone(),
    };
    if io::stdout().is_terminal() {
        let cli = Surroundings {
            env: &of_cli,
            directory: &directory,
        };
        let shell = Surroundings {
            env: &env,
            directory: &std::env::current_dir().unwrap_or_default(),
        };
        if let Ok(state) = client.show(&shown, None).await
            && let Some((harness, native_id)) = state.harness.zip(state.native_id)
            && let Some(command) = tui_resumes_by(harness, &native_id, cli, shell)
        {
            aside(&format!("\n{command}"));
        }
        aside(&format!("\n{}", how_to_continue(&shown)));
    }
    let code = exit.code.or(exit.signal.map(|signal| 128 + signal));
    // Windows has codes that don't fit.
    let code = code.and_then(|code| u8::try_from(code).ok());
    Ok(code.unwrap_or(1).into())
}

fn spec(launch: ChatLaunch, env: Vec<(String, String)>, home: &Home) -> io::Result<AttemptSpec> {
    let mut env = child_environment(
        env,
        &home.root,
        &home.launchers(),
        launch.project_root.as_deref(),
        launch.token,
    )?;
    env.retain(|(name, _)| !launch.env_remove.contains(name));
    let variable = launch.proxy_secret_variable;
    let variable = variable.unwrap_or_else(|| PROXY_SECRET_VARIABLE.to_owned());
    env.extend(launch.proxy_secret.map(|secret| (variable, secret)));
    let env = env.into_iter();
    Ok(AttemptSpec {
        attempt_id: launch.attempt_id,
        record_path: launch.record_path,
        program: launch.program,
        args: launch.args.into_iter().map(Into::into).collect(),
        cwd: Some(launch.cwd),
        env: env
            .map(|(name, value)| (name.into(), value.into()))
            .collect(),
        mode: LaunchMode::NativeTui,
        own_files: None,
        stdin_piped: false,
        stdout_piped: false,
        stderr_piped: false,
    })
}

pub fn terminal() -> TerminalInfo {
    let is_set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    match std::env::var("HC_TERMINAL_ID") {
        // Inside tmux it names the terminal that tmux itself is shown in.
        Ok(id) if !id.is_empty() && !is_set("TMUX_PANE") => {
            let name = herdr_name(id.clone());
            TerminalInfo::Herdr { id, name }
        }
        _ => TerminalInfo::Plain,
    }
}

fn herdr_name(id: String) -> Option<String> {
    let (sender, name) = std::sync::mpsc::channel();
    // Left behind when herdr takes too long.
    std::thread::spawn(move || {
        let mut command = Command::new("hc");
        command.args(["get", &id, "--json"]).stdin(Stdio::null());
        let output = command.output().ok()?;
        let about: Value = serde_json::from_slice(&output.stdout).ok()?;
        let named = [&about["name"], &about["labels"]["where"]];
        let mut named = named.into_iter().filter_map(Value::as_str);
        let name = named.find(|name| !name.trim().is_empty())?;
        sender.send(name.to_owned()).ok()
    });
    name.recv_timeout(NAME_LIMIT).ok()
}
