//! `session search`. The daemon says which conversations there are, and this program searches them.

use super::args::Args;
use super::session::find;
use super::{Action, Common, DONE, Entry, Reply, action};
use crate::session_search::{
    Found, One, Scope, across, conversations, in_one, resolve_open_commands,
};
use std::io;

pub const COMMANDS: &[Entry] = &[Entry {
    name: "session search",
    summary: "search across sessions or within one session",
    usage: "\
usage:
  meridian-next session search <text> [--workspace | --global | --work <name>] [--limit <n>]
  meridian-next session search <text> <session> [--limit <n>]
  meridian-next session search <text> --file <path> [--limit <n>]

  Find where something was said or done, each place with the command that opens it: `session search \"retry limit\"`.
  Of this project's sessions, or of those named below, it finds words in the newest sessions first. Several words have to stand
  side by side, signs between them don't count (`a-b` finds `a_b`), and the last word may go on if it has three letters or
  more: `retr` finds `retry`, but not `autoretry`. What was said in the last moments may be missing; then the second line says
  so and the next search finds it. A change or deletion made outside Meridian may also be found only by the search after.
  In one session, named as for `session log`, it finds any piece of text, from the beginning on.

  --workspace             the projects in this one's [workspace] too
  --global                every project on this machine
  --work <name>           only the sessions of this work item
  --limit <n>             at most so many places: 100, or in one session all of them
  --file <path>           in this file, which one of the CLIs wrote",
    parse,
}];

fn parse(mut args: Args, common: &mut Common) -> Result<Action, String> {
    let scope = Scope {
        workspace: args.flag("--workspace"),
        global: args.flag("--global"),
        work: args.value("--work")?,
    };
    let limit = args.value("--limit")?.map(|it| it.parse().ok());
    let limit: Option<usize> = match limit {
        Some(None | Some(0)) => return Err("--limit must be at least 1.".to_owned()),
        limit => limit.flatten(),
    };
    let file = args.value("--file")?;
    let words = args.words()?;
    let (text, one) = match (words.as_slice(), file) {
        ([text], None) => (text, None),
        ([text], Some(name)) => (text, Some((name, true))),
        ([text, name], None) => (text, Some((name.clone(), false))),
        ([_, _], Some(_)) => return Err("name either a session or --file, not both".to_owned()),
        _ => {
            let problem = "expected one text and at most one session. Put several words in quotes: session search \"two words\"";
            return Err(problem.to_owned());
        }
    };
    let text = text.clone();
    if text.trim().is_empty() {
        return Err("there is no text to search for".to_owned());
    }
    let scopes = [scope.workspace, scope.global, scope.work.is_some()];
    let scopes = scopes.iter().filter(|it| **it).count();
    if scopes > 1 {
        return Err("Use only one of --workspace, --global and --work.".to_owned());
    }
    let Some((name, is_file)) = one else {
        if common.machine.is_some() {
            return Err("a search is of this machine's sessions; drop --machine.".to_owned());
        }
        return Ok(action(async move |client, json| {
            let kept = conversations(client, &scope).await?;
            let mut found = tokio::task::spawn_blocking(move || across(&kept, &text, limit))
                .await
                .map_err(io::Error::other)??;
            resolve_open_commands(client, &mut found).await?;
            Ok(Reply::new(found.written(json), json, DONE))
        }));
    };
    if scopes > 0 {
        return Err(
            "one session is all that is searched; drop --workspace, --global and --work."
                .to_owned(),
        );
    }
    if is_file && common.machine.is_some() {
        return Err("--file is a file on this machine; drop --machine.".to_owned());
    }
    let one = One { name, is_file };
    Ok(action(async move |client, json| {
        let kept = find(client, &one.name, one.is_file).await?;
        reply(json, move || in_one(kept.open()?, &one, &text, limit)).await
    }))
}

/// Other calls of the tool go on meanwhile.
async fn reply(
    json: bool,
    search: impl FnOnce() -> io::Result<Found> + Send + 'static,
) -> io::Result<Reply> {
    let found = tokio::task::spawn_blocking(search);
    let found = found.await.map_err(io::Error::other)??;
    Ok(Reply::new(found.written(json), json, DONE))
}
