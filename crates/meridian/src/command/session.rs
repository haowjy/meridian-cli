//! `session log`. The daemon only says where a thread's conversation is, and this program reads it: that can take a second, and the daemon
//! has one thread for everybody.

use super::args::{Args, absolute};
use super::thread::at_home;
use super::{Action, Commands, Common, DONE, Reply, action};
use crate::client::{Client, code_of, program, unexpected};
use crate::session_log::page::{Place, Window};
use crate::session_log::{Asked, Known, View, show};
use meridian::limits::is_handle;
use meridian::transcripts::{self, Transcript};
use meridian::transport::error;
use meridian::wire::{ClientRequest, ClientResponse, Status, ThreadState};
use meridian_engine::adapter::HarnessKind;
use serde_json::json;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next session log <session> [options]
  meridian-next session log --file <path> [options]
      Read back what was said and done in a session: the newest turns, up to 8 of them and 8 KB. The session is a
      spawn or a chat, open or ended (p12, c3), or any session of Claude, Codex, OpenCode, Pi or agy by the ID that
      its CLI gives it, also one that Meridian didn't start. Other commands don't take such an ID. Each turn shows
      the last thing that was said in it, whole, and how many tool calls it had. The numbers don't change as the
      session goes on, so they can be cited. The first lines say which turns these are, and give the commands for
      those before and after. With --json, `spawn_status` has the words of `spawn list`: starting, running, waiting,
      cancelling, ok, failed, cancelled; `failed (exit 1)` where an exit code is known. `spawn_agent` is a chat's too.
      --expand <turn>              what a turn is made of, one line for each tool call: `session log c3 --expand 25`
      --expand <turn>.<item>       one item in full, with all that a tool was given and gave back: `--expand 25.2`
      --user                       only what the user wrote
      --tools                      only the tool calls, one line each, from the first on
      --around <turn>              this turn and those beside it
      --from <turn>                from this turn on
      --before <turn>              what comes right before this turn; with --from, all in between
                                   With --tools these also take an item (25.2), and with --expand an item of the turn.
      --limit <n>                  at most so many turns or items; alone, the newest
      --no-truncate                as much as was asked for, however long
      --file <path>                read this file, which one of these CLIs wrote (not OpenCode, which has a database)
",
    parse: &[("session log", parse)],
};

fn number(text: &str) -> Option<usize> {
    let is_one = !text.is_empty() && text.bytes().all(|it| it.is_ascii_digit());
    text.parse().ok().filter(|_| is_one)
}

/// `25` or `25.2`.
fn place(text: &str) -> Option<(usize, Option<usize>)> {
    match text.trim().split_once('.') {
        Some((turn, item)) => Some((number(turn)?, Some(number(item)?))),
        None => Some((number(text.trim())?, None)),
    }
}

fn parse(mut args: Args, common: &mut Common) -> Result<Action, String> {
    if args.flag("--raw") {
        return Err(
            "--raw was removed; use --json to see messages, tool inputs and results unchanged."
                .to_owned(),
        );
    }
    let (is_users, is_tools) = (args.flag("--user"), args.flag("--tools"));
    let expand = args.value("--expand")?.map(|it| {
        let problem = "--expand takes a turn number (N) or an item (N.K).";
        place(&it).ok_or(problem)
    });
    let view = match (expand.transpose()?, is_users, is_tools) {
        (Some(_), true, _) | (Some(_), _, true) => {
            return Err("--expand inspects one turn; drop --user and --tools.".to_owned());
        }
        (_, true, true) => {
            return Err("--user shows only the user's messages; drop --tools.".to_owned());
        }
        (Some((turn, Some(item))), ..) => View::Item(turn, item),
        (Some((turn, None)), ..) => View::Turn(turn),
        (None, true, _) => View::User,
        (None, _, true) => View::Tools,
        (None, ..) => View::Turns,
    };
    let window = parse_window(&mut args, view)?;
    let is_whole = args.flag("--no-truncate");
    let file = args.value("--file")?;
    let is_file = file.is_some();
    let name = match file {
        Some(_) if common.machine.is_some() => {
            return Err("--file is a file on this machine; drop --machine.".to_owned());
        }
        Some(path) => {
            let [] = args.positional("either a session or --file")?;
            path
        }
        None => {
            let [session] = args.positional("one session, such as p12, or --file <path>")?;
            session
        }
    };
    let asked = Asked {
        name,
        is_file,
        view,
        window,
        is_whole,
    };
    Ok(action(async move |client, json| {
        let kept = find(client, &asked.name, asked.is_file).await?;
        let known = known(&kept);
        // Other calls of the tool go on meanwhile.
        let read = tokio::task::spawn_blocking(move || show(kept.open()?, &asked, known, json));
        let text = read.await.map_err(io::Error::other)??;
        Ok(Reply::new(text, json, DONE))
    }))
}

fn parse_window(args: &mut Args, view: View) -> Result<Window, String> {
    let read = |name: &'static str, value: Option<String>| -> Result<Option<Place>, String> {
        let Some(value) = value else {
            return Ok(None);
        };
        let place = place(&value).filter(|it| it.1 != Some(0));
        let place = match (view, place) {
            (View::Turn(turn), Some((item @ 1.., None))) => Some((turn, item)),
            (View::Turn(turn), Some((of, Some(item)))) if of == turn => Some((turn, item)),
            (View::Turn(turn), Some((of, Some(item)))) => {
                return Err(format!(
                    "{name} {of}.{item} is in turn {of}, not turn {turn}; use an item in turn {turn} (K or {turn}.K), or \
                     --expand {of}."
                ));
            }
            (View::Turn(turn), _) => {
                return Err(format!(
                    "{name} takes an item number (K or {turn}.K), with K >= 1."
                ));
            }
            (View::Tools, Some((turn, item))) => Some((turn, item.unwrap_or(0))),
            (_, Some((turn, _))) => Some((turn, 0)),
            (_, None) => None,
        };
        let problem = format!("{name} takes a turn (N) or item (N.K), with N >= 0 and K >= 1.");
        place.map(Some).ok_or(problem)
    };
    let from = match args.optional_value("--from") {
        Some(None) => return Err("--from needs a value".to_owned()),
        given => read("--from", given.flatten())?,
    };
    let before = read("--before", args.value("--before")?)?;
    let around = read("--around", args.value("--around")?)?;
    let limit = args
        .value("--limit")?
        .map(|it| number(&it).filter(|it| *it > 0));
    let limit = match limit {
        Some(None) => return Err("--limit must be at least 1.".to_owned()),
        limit => limit.flatten(),
    };
    let window = Window {
        from,
        before,
        around,
        limit,
    };
    if let View::Item(..) = view
        && (window.is_placed() || limit.is_some())
    {
        return Err(
            "--expand N.K prints one item whole; drop --limit, --from, --before and --around."
                .to_owned(),
        );
    }
    let unit = match view {
        View::Tools | View::Turn(_) => "items",
        _ => "turns",
    };
    match (from, before) {
        _ if around.is_some() && from.or(before).is_some() => Err(format!(
            "Use --around N alone, or --from and --before; --limit sets how many {unit}."
        )),
        (Some(_), Some(_)) if limit.is_some() => {
            Err("--from A --before B is already a range; drop --limit.".to_owned())
        }
        (Some(from), Some(before)) if from >= before => {
            Err("--from A --before B needs A less than B.".to_owned())
        }
        _ => Ok(window),
    }
}

/// Where a conversation is to be looked for. That blocks, so it comes after everything that was asked of the daemon.
pub(super) enum Kept {
    File(String),
    /// By an ID of its CLI's, where the CLIs keep theirs now.
    Anywhere(String),
    Of(Box<ThreadState>, HarnessKind, String),
}

impl Kept {
    pub(super) fn open(self) -> io::Result<Transcript> {
        let (state, cli, id) = match self {
            Self::File(path) => {
                return transcripts::open(&absolute(path).map_err(io::Error::other)?);
            }
            Self::Anywhere(id) => {
                let found = transcripts::find_anywhere(&id)?;
                return found.ok_or_else(|| {
                    let problem = format!(
                        "there is no session {id} here: Meridian started none that is called so, and no CLI has one with that ID \
                         where it keeps them now"
                    );
                    error(ErrorKind::NotFound, problem)
                });
            }
            Self::Of(state, cli, id) => (state, cli, id),
        };
        let store = match &state.native_store {
            Some(store) => PathBuf::from(store),
            None => transcripts::own_store(cli)?.unwrap_or_default(),
        };
        let handle = &state.handle;
        transcripts::find(cli, &store, &id)?.ok_or_else(|| {
            let problem = format!(
                "{} has no conversation {id} of {handle} in {} any more. What Meridian has of it: {} spawn show {handle}",
                cli.name(),
                store.display(),
                program()
            );
            error(ErrorKind::NotFound, problem)
        })
    }
}

/// The thread that is meant, if Meridian has one. **Only here a CLI's own ID means a thread**, as this does nothing to it.
async fn thread(client: &Client, name: &str) -> io::Result<Option<ThreadState>> {
    let why = match client.show(name, None).await {
        Ok(state) => return Ok(Some(state)),
        Err(why) => why,
    };
    // One of Meridian's own form is never tried as a CLI's: it could then come to mean another session.
    if code_of(&why) != "not_found" || client.machine.is_some() || is_handle(name) {
        return Err(why);
    }
    // A copy of a CLI's directory has the same IDs.
    let native_id = name.to_owned();
    match client.ask(ClientRequest::ThreadsOf { native_id }).await? {
        ClientResponse::Thread(state) => Ok(Some(*state)),
        ClientResponse::ThreadsOf { handles } if handles.is_empty() => Ok(None),
        ClientResponse::ThreadsOf { handles } => {
            let several = handles.join(" and ");
            let problem = format!("{name} is the conversation of {several}. Name one of them");
            Err(error(ErrorKind::InvalidInput, problem))
        }
        other => Err(unexpected(&other)),
    }
}

pub(super) async fn find(client: &Client, name: &str, is_file: bool) -> io::Result<Kept> {
    if is_file {
        return Ok(Kept::File(name.to_owned()));
    }
    let Some(state) = thread(client, name).await? else {
        return Ok(Kept::Anywhere(name.to_owned()));
    };
    let handle = &state.handle;
    let refuse = |why: String| Err(error(ErrorKind::NotFound, why));
    let (_, there) = at_home(&state);
    if state.machine.is_some() || state.runs_on.is_some() {
        let machine = state.runs_on.as_ref().map(|it| &it.machine);
        let machine = machine.or(state.machine.as_ref());
        let machine = machine.map_or("another machine", |it| it);
        let as_there = if there != handle {
            format!(" (as {there})")
        } else {
            String::new()
        };
        return refuse(format!(
            "the conversation of {handle} is on {machine}{as_there}, and is read there"
        ));
    }
    if let Some(shown) = state.only_showed() {
        return refuse(format!(
            "{handle} has no conversation of its own; it showed that of {shown}"
        ));
    }
    let Some((cli, id)) = state.harness.zip(state.native_id.clone()) else {
        return refuse(match &state.cannot_continue {
            Some(why) => why.clone(),
            None => format!("{handle} has no conversation yet"),
        });
    };
    if !transcripts::is_readable(cli) {
        return refuse(format!(
            "Meridian can't read what {} keeps of {handle}",
            cli.name()
        ));
    }
    Ok(Kept::Of(Box::new(state), cli, id))
}

fn known(kept: &Kept) -> Known {
    let state = match kept {
        Kept::File(_) => return Known::labelled("file"),
        Kept::Anywhere(_) => return Known::labelled("untracked"),
        Kept::Of(state, ..) => state,
    };
    let status = json!(state.status);
    let status = status.as_str().unwrap_or_default();
    let is_spawn = !state.is_chat();
    Known {
        label: None,
        agent: state.agent.clone(),
        status: is_spawn.then(|| match (state.status, state.exit_code) {
            (Status::Failed, Some(code)) => format!("{status} (exit {code})"),
            _ => status.to_owned(),
        }),
        report_command: (is_spawn && !state.report.is_empty())
            .then(|| format!("{} spawn show {}", program(), state.handle)),
    }
}
