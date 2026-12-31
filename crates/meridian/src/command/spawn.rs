//! `spawn`: start an agent, wait for it and print its report.

use super::args::{Args, absolute, parse_harness, parse_program};
use super::wait::Waiting;
use super::{Action, DONE, Reply, environment, say_warnings};
use crate::client::{Client, unexpected};
use meridian::plain::aside;
use meridian::wire::{
    Accepted, ClientRequest, ClientResponse, Continued, NewSpawn, SpawnFrom, SpawnRequest, Task,
    ThreadRef,
};
use serde_json::json;
use std::io;
use std::path::{Path, PathBuf};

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
pub fn read_named(path: String, for_tool: bool) -> io::Result<String> {
    let text = match path.as_str() {
        "-" if for_tool => Err(io::Error::other("there is no stdin to read here")),
        "-" => io::read_to_string(io::stdin()),
        path if for_tool => meridian::files::read(Path::new(path)),
        path => std::fs::read_to_string(path),
    };
    text.map_err(|why| io::Error::new(why.kind(), format!("{path}: {why}")))
}

/// On whichever system the other machine has.
fn is_absolute_anywhere(path: &str) -> bool {
    let mut letters = path.chars();
    let has_drive = letters.next().is_some_and(|it| it.is_ascii_alphabetic())
        && letters.next() == Some(':')
        && matches!(letters.next(), Some('\\' | '/'));
    path.starts_with(['/', '\\']) || has_drive
}

/// `is_elsewhere` when it is to run on another machine.
pub fn parse_spawn(mut args: Args, is_elsewhere: bool) -> Result<Action, String> {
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

async fn accepted(client: &Client, request: ClientRequest) -> io::Result<Accepted> {
    match client.ask(request).await? {
        ClientResponse::Accepted(accepted) => Ok(accepted),
        other => Err(unexpected(&other)),
    }
}

pub async fn spawn(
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
    let waited = waiting.wait(client).await?;
    let mut reply = waited.reply(json, &accepted.warnings)?;
    // Nobody sees stderr there, and the agent may want to go on with it.
    if client.origin.from_mcp && !json {
        reply.text = format!("{warnings}{started}\n\n{}", reply.text);
    }
    Ok(reply)
}
