//! `spawn`: start an agent, wait for it and print its report.

use super::args::{Args, absolute};
use super::start::{How, Reading, Start, read_named};
use super::thread::would_start;
use super::wait::Waiting;
use super::{Action, Common, DONE, Entry, Reply, action, environment_with, say_warnings};
use crate::client::{Client, unexpected};
use crate::sent;
use meridian::plain::aside;
use meridian::wire::{
    Accepted, ClientRequest, ClientResponse, Continued, Forked, NewSpawn, SpawnFrom, SpawnRequest,
    Task, ThreadRef,
};
use serde_json::json;
use std::io;

pub const COMMANDS: &[Entry] = &[Entry {
    name: "spawn",
    summary: "start, continue or fork an agent and get its report",
    usage: "\
usage:
  meridian-next spawn --agent <name> | --skills <names> | --harness <name> | --fork [<handle>] | --from [<handle>]
                      --prompt <text> | --prompt-file <path> [options]
  meridian-next spawn --continue <handle> --prompt <text> | --prompt-file <path> [options]

  Start an agent and print its report: `meridian-next spawn --bg -a coder --prompt-file brief.md`

  -a, --agent <name>           agent profile from Mars (instructions, model, harness; --harness/--model override)
  -s, --skills <name>[,...]    add skills with dependencies; repeatable, works without -a
  --harness <name>             claude, codex, agy, pi or opencode
  --fork [<handle>]            copy a conversation, a spawn's or a chat's (default: yours); the original runs on
                               undisturbed. Keeps what you don't name: agent, skills (-s adds), model, effort,
                               approval, directory, work item. Another harness can't read the conversation. Another
                               agent, model or skill costs the prompt cache, and a warning says so where the first
                               turn reads the whole conversation at full price. An agent forks only itself and its
                               own spawns
  --from [<handle>]            start fresh, briefed on a session's status, report, work item and directory (no
                               conversation copy; default: yours; repeatable). First source's explicit agent,
                               harness, model and effort carry over unless overridden; naming another -a puts its
                               profile above what the source had (--agent \"\" for none). Its --approval carries over
                               only if stricter and none is set here. Another project or machine passes only references
  -p, --prompt <text>          task prompt
  --prompt-file <path>         read prompt from file (- for stdin)
  -f, --file <path>            attach file (text up to 100 KiB inline, else by path; repeatable; relative to cwd, not
                               --task-dir)
  --system-prompt-file <path>  custom instructions, below those of the agent
  -m, --model <name>           model override
  --effort <level>             none, minimal, low, medium, high, xhigh, max, or auto for the harness's own (default:
                               agent's own)
  --approval <mode>            open (asks nothing), auto (CLI's model decides), or confirm (person decides in
                               `attach`). Default: agent's own, else open. Never more open than the agent that
                               starts it; pi and opencode only run open
  --yolo                       same as --approval open
  --program <path>             override the harness binary
  --arg <argument>             extra CLI argument (repeatable)
  --task-dir <path>            directory to work in (default: yours if you are an agent, else cwd). The agent is told
                               it; the CLI itself starts in the project root (main checkout for a linked worktree)
  --env <name>=<value>         extra env var (repeatable; not kept when the spawn is started again; not with --machine)
  --work <name>                work item (default: caller's, or parent's on --fork)
  --desc <text>                one-line description for lists
  --dry-run                    print what would start, and which rules of the profile the CLI can't be held to, without
                               starting it (--json includes the full first prompt). Not with --machine
  --bg / --no-bg               --bg returns at once; --no-bg (default) waits for the report. An agent gets its spawns'
                               reports by itself after its turn; a person gets them with `spawn wait`
  --continue <handle>          continue an ended spawn, which becomes yours. Keeps its agent, skills, harness, directory,
                               instructions and description; takes -m, --effort, --approval, --program, --arg, --work.
                               A running one gets the prompt as a message, and takes none of those
  --machine <machine>          run on a trusted hub machine (`hub list`), in the same place in the project with the same
                               `project.id`, with that user's login shell environment. It is your spawn by its handle
                               here; its files stay there, and once ended it continues only there. Only a person can
                               use --program, --arg or --task-dir (absolute) with it

  A permission request waits while a person is attached (`attach`). With nobody there for 5s it is declined: the agent
  hears why and goes on, and its report names the tool.",
    parse,
}];

/// How long a prompt may get by the files that go with it. Of those that don't fit only the names go.
const MOST_WITH_FILES: usize = 1 << 20;

/// On whichever system the other machine has.
fn is_absolute_anywhere(path: &str) -> bool {
    let mut letters = path.chars();
    let has_drive = letters.next().is_some_and(|it| it.is_ascii_alphabetic())
        && letters.next() == Some(':')
        && matches!(letters.next(), Some('\\' | '/'));
    path.starts_with(['/', '\\']) || has_drive
}

fn parse(mut args: Args, common: &mut Common) -> Result<Action, String> {
    // It is to run on another machine.
    let is_elsewhere = common.machine.is_some();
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
        if args.any_of(&["--from"]).is_some() {
            return Err(
                "--from can't be combined with --fork, which has the whole conversation already"
                    .to_owned(),
            );
        }
    }
    let start = Start::read(&mut args, "spawn", is_elsewhere)?;
    let background = args.flag("--bg");
    // Without either it is the same.
    args.flag("--no-bg");
    let system_prompt_file = args.value("--system-prompt-file")?;
    let description = args.value("--desc")?;
    let own_env = args.env()?;
    let [] = args.positional("only options")?;
    if !own_env.is_empty() && is_elsewhere {
        return Err(
            "--env can't be combined with --machine: the agent gets the environment of that user's login shell"
                .to_owned(),
        );
    }
    if start.resume.is_some() && (system_prompt_file.is_some() || description.is_some()) {
        return Err("a continued spawn keeps its instructions and description".to_owned());
    }
    if !start.prompt.is_given() {
        return Err("--prompt or --prompt-file is required".to_owned());
    }
    let names_one = start.names_one();
    let Start {
        how,
        resume,
        from: sources,
        harness,
        agent,
        skills,
        task_dir,
        work,
        prompt,
        dry_run,
    } = start;
    let How {
        program,
        args: passed,
        model,
        effort,
        approval,
    } = how;
    // One that is relative means this project's directory here, and that place in the project there.
    let (task_dir, task_dir_there) = match task_dir {
        Some(it) if is_elsewhere && is_absolute_anywhere(&it) => (None, Some(it)),
        it => (it.map(absolute).transpose()?, None),
    };
    let from = match (fork, resume) {
        (Some(parent), _) => SpawnFrom::Fork(Forked {
            parent: parent.map_or(ThreadRef::Caller, ThreadRef::Thread),
            harness,
            program,
            args: passed,
            model,
            effort,
            approval,
            system_prompt: None,
            task_dir,
            agent,
            skills,
        }),
        (None, Some(handle)) => SpawnFrom::Continued(Continued {
            handle,
            program,
            args: passed,
            model,
            effort,
            approval,
        }),
        (None, None) if !names_one && sources.is_empty() => {
            return Err("--agent, --skills, --harness, --fork or --from is required".to_owned());
        }
        (None, None) => SpawnFrom::New(NewSpawn {
            harness,
            program,
            args: passed,
            model,
            effort,
            approval,
            system_prompt: None,
            caller_dir: Some(absolute(".")?),
            task_dir,
            agent,
            skills,
            task_dir_there,
            from: sources,
        }),
    };
    let only_now: Vec<_> = own_env.iter().map(|it| it.0.clone()).collect();
    let env = environment_with(own_env);
    let mut request = SpawnRequest {
        task: Task {
            prompt: String::new(),
            work,
            description,
            dry_run,
        },
        from,
        env,
    };
    Ok(action(async move |client, json| {
        // It is there for a person and for tests. The agent's shell may be in a sandbox of its CLI's, and its tool isn't.
        let program = match &request.from {
            SpawnFrom::New(new) => new.program.as_ref(),
            SpawnFrom::Continued(continued) => continued.program.as_ref(),
            SpawnFrom::Fork(forked) => forked.program.as_ref(),
        };
        if client.origin.from_mcp && program.is_some() {
            return Err(io::Error::other("--program is not allowed over MCP"));
        }
        let for_tool = client.origin.from_mcp;
        let system_prompt = system_prompt_file.map(|path| read_named(path, for_tool));
        let system_prompt = system_prompt.transpose()?;
        match &mut request.from {
            SpawnFrom::New(new) => new.system_prompt = system_prompt,
            SpawnFrom::Fork(forked) => forked.system_prompt = system_prompt,
            SpawnFrom::Continued(_) => {}
        }
        request.task.prompt = prompt.text(&Reading {
            for_tool,
            is_elsewhere,
            most: MOST_WITH_FILES,
        })?;
        let mut accepted = match client.ask(ClientRequest::Spawn(request)).await? {
            ClientResponse::Accepted(accepted) => accepted,
            ClientResponse::WouldStart(it) => {
                return Ok(Reply::new(would_start(&it, json)?, json, DONE));
            }
            // It is on a person's screen.
            ClientResponse::Held(held) => {
                let text = sent::held(&held, json);
                return Ok(Reply::new(text, json, u8::from(held.refused)));
            }
            other => return Err(unexpected(&other)),
        };
        if accepted.joined && !accepted.note {
            let handle = &accepted.handle;
            let env = match only_now.is_empty() {
                true => "",
                false => ", and without the --env",
            };
            accepted.warnings.push(format!(
                "{handle} is running, so it got this as a message{env}. One report covers this and what it was doing"
            ));
        } else if !accepted.joined && !only_now.is_empty() {
            accepted.warnings.push(format!(
                "--env isn't kept: {} has {} for now, and not if it is started again later, as by a message once it has ended",
                accepted.handle,
                only_now.join(", ")
            ));
        }
        follow(client, accepted, background, json).await
    }))
}

/// What is said of one that has started, and its report unless it runs in the background.
async fn follow(
    client: &mut Client,
    accepted: Accepted,
    background: bool,
    json: bool,
) -> io::Result<Reply> {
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
    if accepted.note {
        // No report of it is owed to whoever asks.
        let text = warnings + &sent::accepted(&accepted, true, json);
        return Ok(Reply::new(text, json, DONE));
    }
    let started = match accepted.joined {
        true => format!("{handle} goes on"),
        false => format!("{handle} started"),
    };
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
