//! `spawn`: start an agent, wait for it and print its report.

use super::args::{Args, absolute};
use super::start::{How, Reading, Start, read_named};
use super::thread::would_start;
use super::wait::Waiting;
use super::{Action, Commands, Common, DONE, Reply, action, environment, say_warnings};
use crate::client::{Client, unexpected};
use meridian::limits::is_variable;
use meridian::plain::aside;
use meridian::wire::{
    Accepted, ClientRequest, ClientResponse, Continued, NewSpawn, SpawnFrom, SpawnRequest, Task,
    ThreadRef,
};
use serde_json::json;
use std::io;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next spawn --agent <name> | --skills <names> | --harness <name> | --fork [<handle>] | --from [<handle>]
                      --prompt <text> | --prompt-file <path> [options]
      Run an agent and print its report: `spawn --bg -a coder --prompt-file brief.md`
      -a, --agent <name>           one of the project's agents, as Mars knows it: its instructions, model and
                                   harness. --harness and --model overrule the last two
      -s, --skills <name>[,...]    give it these skills of the project's too, with those that they bring along, or start one
                                   that has only them; repeatable: `spawn -s testing -p \"...\"`
      --harness <name>             claude, codex, agy, pi or opencode
      --fork [<handle>]            a copy of this conversation, a spawn's or a chat's, or of your own: it knows all
                                   that was said there, and the original goes on undisturbed. It runs just as that
                                   does, so it takes no other agent, skills, harness, model, effort, approval,
                                   instructions, directory or --arg.
                                   With most harnesses it reads the conversation from the prompt cache; where it
                                   can't, a warning says so. An agent forks itself and its own spawns
      --from [<handle>]            start a new agent that is told where the work of this session, a spawn's or a chat's,
                                   stands: its status and report, its work item and directory, and how to look
                                   further. It gets nothing of the conversation. Without a handle it is your own.
                                   Repeatable: `spawn --from p3 --from desk/p7 --prompt \"Merge what they did\"`.
                                   The first session's explicit choices of agent, harness, model and effort count here too,
                                   unless you name others; --agent \"\" is for none. Its --approval carries over only if
                                   stricter and you haven't set one here. From another project or machine come only
                                   the references
      -p, --prompt <text>          what it is to do
      --prompt-file <path>         read that from a file, or from stdin with -
      -f, --file <path>            a file that goes with the prompt: a text of at most 100 KiB as it is, anything else by its
                                   name, for the agent to read. Repeatable. It is looked for in --task-dir
      --system-prompt-file <path>  give the agent these instructions. Not with --agent or --skills, which bring their own
      -m, --model <name>           which of the harness's models
      --effort <level>             how hard it thinks: none, minimal, low, medium, high, xhigh or max, where supported.
                                   auto leaves it to the harness. By default the agent's own
      --approval <mode>            what it does unasked: open (everything), auto (a model of the harness's own decides) or
                                   confirm (a person does, in `attach`). By default the agent's own mode, or open. What an
                                   agent starts is never more open than the agent itself. pi and opencode only run open
      --yolo                       the same as --approval open
      --program <path>             run this instead of the harness's own program
      --arg <argument>             pass this to it; repeatable
      --task-dir <path>            the directory it works in; by default yours if you are an agent, else the one you
                                   are in. It is told so: every CLI starts in the root of its project, which is
                                   yours if you are an agent, else that of the directory you are in, whatever
                                   --task-dir says. The root of a linked worktree is the main checkout
      --env <name>=<value>         for its environment, above what this command has there. Repeatable. It isn't kept: started
                                   again later, as by a message once it has ended, the spawn goes without
      --work <name>                the work item it is part of; by default yours
      --desc <text>                what it is for, in one line, for the lists
      --dry-run                    start nothing, and print what would start: harness, model, effort, approval, directories and the
                                   CLI's command, and which rules of the agent's profile that CLI can't be held to. --json has
                                   the whole first prompt too. For a new spawn or a fork on this machine
      --bg                         return at once; --no-bg, which is the default, waits for the report. A spawn gets the report by itself once its turn has ended,
                                   and so does a chat, or with its person's next prompt. A person, or a chat in
                                   agy, gets it with `spawn wait`
      --continue <handle>          go on with an ended spawn, which becomes yours. It keeps its harness,
                                   directory and instructions
      --machine <machine>          run it on another machine that is trusted here (`hub list`), in the same place in
                                   this project, which needs the same `project.id` there, and with the environment
                                   of that user's login shell. It is one of your spawns here, by its handle here.
                                   Its files stay there. Only a person can use --program, --arg or --task-dir (an
                                   absolute path there). An ended one goes on only there
      What it asks permission for goes to the person who is attached to it (`attach`). While none is, it is declined: the
      agent hears why and goes on, and its report names the tool.
",
    parse: &[("spawn", parse)],
};

/// How long a prompt may get by the files that go with it. Of those that don't fit only the names go.
const MOST_WITH_FILES: usize = 1 << 20;

/// What a fork has from its parent, for good: it would miss the parent's prompt cache with anything else.
const FIXED_IN_A_FORK: &[&str] = &[
    "--agent",
    "--skills",
    "--harness",
    "--model",
    "--effort",
    "--approval",
    "--yolo",
    "--program",
    "--arg",
    "--task-dir",
    "--system-prompt-file",
];

/// On whichever system the other machine has.
fn is_absolute_anywhere(path: &str) -> bool {
    let mut letters = path.chars();
    let has_drive = letters.next().is_some_and(|it| it.is_ascii_alphabetic())
        && letters.next() == Some(':')
        && matches!(letters.next(), Some('\\' | '/'));
    path.starts_with(['/', '\\']) || has_drive
}

/// What was given for the agent's environment, above what this command itself has.
fn parse_env(args: &mut Args) -> Result<Vec<(String, String)>, String> {
    let given = args.values("--env")?;
    let pairs = given.iter().map(|it| {
        let pair = it.split_once('=').filter(|(name, _)| !name.is_empty());
        let pair = pair.map(|(name, value)| (name.to_owned(), value.to_owned()));
        // Not what was given, which may be a secret alone.
        pair.ok_or_else(|| "--env takes NAME=VALUE".to_owned())
    });
    pairs.collect()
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
        if let Some(fixed) = args.any_of(FIXED_IN_A_FORK) {
            return Err(format!(
                "--fork can't take {fixed}: a fork runs just as its parent does. `spawn {fixed}` without --fork starts \
                 a new agent"
            ));
        }
    }
    let start = Start::read(&mut args, "spawn", is_elsewhere)?;
    let background = args.flag("--bg");
    // Without either it is the same.
    args.flag("--no-bg");
    let system_prompt_file = args.value("--system-prompt-file")?;
    let description = args.value("--desc")?;
    let own_env = parse_env(&mut args)?;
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
    if system_prompt_file.is_some() && (start.agent.is_some() || !start.skills.is_empty()) {
        return Err("--agent and --skills bring their own instructions, so they can't be combined with --system-prompt-file".to_owned());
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
    let reading = Reading {
        anchor: task_dir.clone().map_or_else(|| absolute("."), Ok)?,
        for_tool: false,
        is_elsewhere,
        most: MOST_WITH_FILES,
    };
    let from = match (fork, resume) {
        (Some(parent), _) => SpawnFrom::Fork(parent.map_or(ThreadRef::Caller, ThreadRef::Thread)),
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
    let mut env = environment();
    env.retain(|(name, _)| !own_env.iter().any(|it| is_variable(name, &it.0)));
    let only_now: Vec<_> = own_env.iter().map(|it| it.0.clone()).collect();
    env.extend(own_env);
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
            SpawnFrom::Fork(_) => None,
        };
        if client.origin.from_mcp && program.is_some() {
            return Err(io::Error::other("--program is not allowed over MCP"));
        }
        let for_tool = client.origin.from_mcp;
        if let SpawnFrom::New(new) = &mut request.from {
            let read = |path| read_named(path, for_tool);
            new.system_prompt = system_prompt_file.map(read).transpose()?;
        }
        request.task.prompt = prompt.text(&Reading {
            for_tool,
            ..reading
        })?;
        let mut accepted = match client.ask(ClientRequest::Spawn(request)).await? {
            ClientResponse::Accepted(accepted) => accepted,
            ClientResponse::WouldStart(it) => {
                return Ok(Reply::new(would_start(&it, json)?, json, DONE));
            }
            other => return Err(unexpected(&other)),
        };
        if !only_now.is_empty() {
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
