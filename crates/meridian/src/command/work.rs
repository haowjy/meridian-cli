//! The `work` commands. Work items are files that Python Meridian has too, so each is read and changed in this process (`works.rs`). The
//! daemon says which item the caller is in, puts it into another, and lists the sessions of one.

use super::args::{Args, absolute, here};
use super::context::Here;
use super::{Action, Common, DONE, Entry, Reply, action, done, say_warnings};
use crate::client::{Client, program, unexpected};
use crate::listing::{self, WorkItem, WorkList, or_dash, shown_path};
use meridian::transport::error;
use meridian::wire::{
    ClientRequest, ClientResponse, PlaceChange, SpawnView, ThreadList, ThreadSummary,
};
use meridian::works::{Changes, Item, New, TaskDir};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

pub const COMMANDS: &[Entry] = &[
    Entry {
        name: "work",
        summary: "list this project's open work items",
        usage: "\
usage:
  meridian-next work

  The same as `work list`. A work item is one effort with a goal: a folder for its notes, and the sessions that work on it.
  Each is found by any name it has had.",
        parse: parse_bare,
    },
    Entry {
        name: "work list",
        summary: "list this project's work items",
        usage: "\
usage:
  meridian-next work list [--done | --all] [--limit <n>]

  Open work items of this project, the latest first, each followed by its parts.

  --done        the finished ones instead, the last 10
  --all         both, without a limit
  --limit <n>   at most this many",
        parse: parse_list,
    },
    Entry {
        name: "work show",
        summary: "show a work item and its sessions",
        usage: "\
usage:
  meridian-next work show [<item>]

  Goal, status, directories, parts and sessions of a work item (default: yours).",
        parse: parse_show,
    },
    Entry {
        name: "work start",
        summary: "make a work item and enter it",
        usage: "\
usage:
  meridian-next work start \"<name>\" [--goal <text>] [--description <text>] [--parent <item>] [--task-dir <directory>]

  Make a work item and put this session into it. One of this name that is there already is entered, and opened again if it was
  done; it keeps the goal and description it has.

  --goal         what is true when it is done
  --parent       the work item that this one is part of
  --task-dir     where its sessions work, such as a worktree (default: the project)",
        parse: parse_start,
    },
    Entry {
        name: "work switch",
        summary: "enter another work item",
        usage: "\
usage:
  meridian-next work switch <item>

  Put this session into a work item that is there already. One that was done is opened again. What the session starts from now
  on is for that item too; what it has started stays where it is.",
        parse: parse_switch,
    },
    Entry {
        name: "work update",
        summary: "change a work item's status, goal or description",
        usage: "\
usage:
  meridian-next work update [<item>] [--status <text>] [--goal <text>] [--description <text>]
                            [--parent <item> | --no-parent]

  Change a work item (default: yours).

  --status       a few words on where it stands. `done` finishes it, and anything else opens a finished one again
  --parent       the work item that this one is part of; --no-parent makes it one by itself",
        parse: parse_update,
    },
    Entry {
        name: "work done",
        summary: "finish a work item",
        usage: "\
usage:
  meridian-next work done [<item>]

  Mark a work item as done (default: yours). Its folder stays where it is, and so do its sessions. `work update <item>
  --status open` opens it again.",
        parse: parse_done,
    },
    Entry {
        name: "work rename",
        summary: "give a work item another name",
        usage: "\
usage:
  meridian-next work rename [<item>] <new name>

  Rename a work item (default: yours). Its folder stays where it is, and its old names go on finding it.",
        parse: parse_rename,
    },
    Entry {
        name: "work path",
        summary: "print your work item's directory",
        usage: "\
usage:
  meridian-next work path [<path>]

  Print the directory of this session's work item, or the path of a file in it. The folders above that file are made.",
        parse: parse_path,
    },
    Entry {
        name: "work sessions",
        summary: "list the sessions of a work item",
        usage: "\
usage:
  meridian-next work sessions [<item>] [--all] [--primary]

  The chats and spawns that run in a work item (default: yours).

  --all        those that have ended too
  --primary    only the chats",
        parse: parse_sessions,
    },
    Entry {
        name: "work task-dir",
        summary: "show or set where a work item's sessions work",
        usage: "\
usage:
  meridian-next work task-dir [[<item>] <directory>]
  meridian-next work task-dir [<item>] --clear

  Print or set the directory in which new spawns of a work item work (default: of yours), such as a worktree. --clear has them
  work in the project again. Sessions that run stay where they are. `task-dir set` is for this session's spawns alone.",
        parse: parse_task_dir,
    },
];

const DONE_LISTED: usize = 10;
/// More sessions than a work item has.
const ALL_SESSIONS: usize = 10_000;

/// Python Meridian's that aren't built, with what to do instead. An agent that learned them there can't ask.
const NOT_HERE: &[(&str, &str)] = &[
    (
        "reopen",
        "`work update <item> --status open` opens it again, and so does `work start <item>`, which enters it too",
    ),
    (
        "delete",
        "`work done <item>` finishes it. To be rid of it, a person deletes its folder, which `work show <item>` names",
    ),
    (
        "clear",
        "a session keeps its work item until `work switch <item>` or `work start <name>` puts it into another",
    ),
    ("current", "`work show` shows the one that you are in"),
    ("root", "`context` names the folder that work items are in"),
];

fn parse_bare(args: Args, _: &mut Common) -> Result<Action, String> {
    let words = args.words_alone();
    let Some(word) = words.first() else {
        args.positional::<0>("nothing more")?;
        return list(Shown::Open, None);
    };
    Err(match NOT_HERE.iter().find(|it| it.0 == word) {
        Some((_, instead)) => format!("there is no `work {word}` here: {instead}"),
        None => {
            let own = COMMANDS
                .iter()
                .filter_map(|it| it.name.strip_prefix("work "));
            let own = own.collect::<Vec<_>>().join(", ");
            format!("there is no `work {word}`, but {own}")
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Open,
    Done,
    All,
}

fn parse_list(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let shown = match (args.flag("--all"), args.flag("--done")) {
        (false, false) => Shown::Open,
        (false, true) => Shown::Done,
        (true, false) => Shown::All,
        (true, true) => {
            return Err("--all has those that are done too: leave out --done".to_owned());
        }
    };
    let limit = args.value("--limit")?.map(|it| it.parse()).transpose();
    let limit = limit.map_err(|_| "--limit needs a number")?;
    if limit == Some(0) {
        return Err("--limit is at least 1".to_owned());
    }
    if args.flag("--global") {
        return Err(
            "this lists one project's. -C <a directory of the project> names another".to_owned(),
        );
    }
    let [] = args.positional("only options")?;
    list(shown, limit)
}

fn list(shown: Shown, limit: Option<usize>) -> Result<Action, String> {
    let directory = here()?;
    let limit = limit.or((shown == Shown::Done).then_some(DONE_LISTED));
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let (mut items, mut warnings) = here.works()?.all();
        warnings.extend(here.context.problems.iter().cloned());
        items.retain(|it| match shown {
            Shown::Open => !it.is_done(),
            Shown::Done => it.is_done(),
            Shown::All => true,
        });
        // The latest first, as in every list.
        items.sort_by_cached_key(|it| std::cmp::Reverse((it.created_at(), it.name().to_owned())));
        let ordered = behind_parents(&items);
        let all = ordered.len();
        let ordered = ordered.into_iter().take(limit.unwrap_or(all));
        let (items, depths): (Vec<_>, Vec<_>) =
            ordered.map(|(it, depth)| (here.listed(it), depth)).unzip();
        let left_out = all - items.len();
        let list = WorkList { items, warnings };
        let text = match json {
            true => json!(list).to_string(),
            false => {
                let mut text = listing::work(&list, &depths);
                if left_out > 0 {
                    text += &format!("\n\n{} of {all}; --limit <n> shows more.", list.items.len());
                }
                text
            }
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

/// Each behind the one that it is part of, where that is there too, and how many it is below.
fn behind_parents(items: &[Item]) -> Vec<(&Item, usize)> {
    let is_there = |folder: &str| items.iter().any(|it| it.folder == folder);
    let mut left: Vec<&Item> = items.iter().collect();
    let mut ordered = Vec::new();
    let mut above: Vec<&Item> = Vec::new();
    // By hand two can be made part of each other. Then none of them is at the top, and they come last.
    for only_top in [true, false] {
        loop {
            let is_next = |it: &&Item| match (above.last(), only_top) {
                (Some(parent), _) => it.parent() == Some(&parent.folder),
                (None, true) => !it.parent().is_some_and(is_there),
                (None, false) => true,
            };
            match left.iter().position(is_next) {
                Some(at) => {
                    let item = left.remove(at);
                    ordered.push((item, above.len()));
                    above.push(item);
                }
                None if above.pop().is_none() => break,
                None => {}
            }
        }
    }
    ordered
}

/// Every session of an item's, the latest first.
async fn sessions(
    client: &Client,
    item: &Item,
    directory: Option<PathBuf>,
) -> io::Result<Vec<ThreadSummary>> {
    let path = item.path.to_string_lossy().into_owned();
    let request = ClientRequest::SpawnList {
        project: None,
        project_root: directory,
        view: Some(SpawnView::All),
        limit: ALL_SESSIONS,
        global: false,
        // Another may have its name.
        work: Some(path),
        status: None,
        chats: true,
    };
    match client.ask(request).await? {
        ClientResponse::Threads(ThreadList { threads, .. }) => Ok(threads),
        other => Err(unexpected(&other)),
    }
}

/// One that is over has its last process's whole time.
fn runs(thread: &ThreadSummary) -> bool {
    matches!(
        &*thread.status,
        "starting" | "running" | "waiting" | "cancelling"
    )
}

fn parse_show(args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let name = one_at_most(args)?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory.clone()).await?;
        if name.is_none() && here.own_item()?.is_none() {
            let text = match json {
                true => "null".to_owned(),
                false => here.no_item(),
            };
            return Ok(Reply::new(text, json, DONE));
        }
        let item = here.item(name.as_deref())?;
        let works = here.works()?;
        let (all, _) = works.all();
        let mut parts: Vec<_> = all
            .iter()
            .filter(|it| it.parent() == Some(&item.folder))
            .collect();
        parts.sort_by_cached_key(|it| std::cmp::Reverse(it.created_at()));
        let (task_dir, warning) = match works.task_dir(&item) {
            Some(TaskDir::Here(path)) => (Some(path), None),
            Some(TaskDir::NotHere(why)) => (None, Some(why)),
            None => (None, None),
        };
        let sessions = sessions(client, &item, directory).await?;
        let (chats, spawns): (Vec<_>, Vec<_>) =
            sessions.iter().partition(|it| it.chat_id.is_some());
        let (active, finished): (Vec<_>, Vec<_>) = spawns.into_iter().partition(|it| runs(it));
        let mut counts = BTreeMap::new();
        for spawn in &finished {
            *counts.entry(spawn.status.clone()).or_insert(0) += 1;
        }
        let shown = here.listed(&item);
        if json {
            let spawns = active.iter().map(|it| {
                json!({"id": it.handle, "status": it.status, "model": it.model, "desc": it.desc})
            });
            let chats = chats.iter().map(|it| {
                json!({
                    "chat_id": it.handle, "harness": it.harness, "status": activity(it), "model": it.model,
                    "agent": it.agent,
                })
            });
            let mut told = json!(shown);
            told["task_dir"] = json!(task_dir);
            told["warning"] = json!(warning);
            told["children"] = json!(parts.iter().map(|it| here.listed(it)).collect::<Vec<_>>());
            told["spawns"] = json!(spawns.collect::<Vec<_>>());
            told["spawn_counts"] = json!(counts);
            told["sessions"] = json!(chats.collect::<Vec<_>>());
            return Ok(Reply::new(told.to_string(), json, DONE));
        }
        let warnings = say_warnings(client, warning.as_slice(), json);
        let mut text = warnings + &about(&shown, task_dir.as_deref());
        if !parts.is_empty() {
            let rows = parts.iter().map(|it| {
                let about = it.goal().or(it.description()).unwrap_or_default();
                [
                    it.name().to_owned(),
                    it.status().to_owned(),
                    about.to_owned(),
                ]
            });
            let rows = listing::rows(["PART", "STATUS", "GOAL"], rows.collect());
            text += &format!("\n\n{rows}");
        }
        if !active.is_empty() {
            let rows = active.iter().map(|it| {
                let desc = it.desc.clone().unwrap_or_default();
                let agent = it.agent.as_deref().or(it.harness.as_deref());
                [it.handle.clone(), or_dash(agent), it.status.clone(), desc]
            });
            let rows = listing::rows(["SPAWN", "AGENT", "STATUS", "DESC"], rows.collect());
            text += &format!("\n\n{rows}");
        }
        if !counts.is_empty() {
            let each = counts
                .iter()
                .map(|(status, count)| format!("{count} {status}"));
            text += &format!(
                "\n\nEnded spawns: {} (`{} work sessions {} --all` lists them)",
                each.collect::<Vec<_>>().join(", "),
                program(),
                shown.name
            );
        }
        if !chats.is_empty() {
            text += &format!("\n\n{}", session_rows(chats.into_iter()));
        }
        Ok(Reply::new(text, json, DONE))
    }))
}

/// `Dir:` is what scripts look for.
fn about(item: &WorkItem, task_dir: Option<&Path>) -> String {
    let none = || "(none)".to_owned();
    let task_dir = task_dir.map_or_else(|| "(project root)".to_owned(), shown_path);
    let mut lines = vec![
        format!("Work: {}", item.name),
        format!("Status: {}", item.status),
        format!("Goal: {}", item.goal.clone().unwrap_or_else(none)),
        format!(
            "Description: {}",
            match &*item.description {
                "" => none(),
                text => text.to_owned(),
            }
        ),
        format!("Created: {}", item.created_at),
        format!("Dir: {}", shown_path(&item.work_dir)),
        format!("Task dir: {task_dir}"),
    ];
    lines.extend(item.parent.as_ref().map(|it| format!("Part of: {it}")));
    lines.join("\n")
}

/// Python Meridian's words for it.
fn activity(thread: &ThreadSummary) -> &'static str {
    match runs(thread) {
        true => "active",
        false => "stopped",
    }
}

fn session_rows<'a>(sessions: impl Iterator<Item = &'a ThreadSummary>) -> String {
    let rows = sessions.map(|it| {
        [
            it.handle.clone(),
            activity(it).to_owned(),
            or_dash(it.harness.as_deref()),
            or_dash(it.agent.as_deref()),
            or_dash(it.model.as_deref()),
            it.desc.clone().unwrap_or_default(),
        ]
    });
    let heads = ["SESSION", "STATUS", "HARNESS", "AGENT", "MODEL", "DESC"];
    listing::rows(heads, rows.collect())
}

fn parse_sessions(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let (all, primary) = (args.flag("--all"), args.flag("--primary"));
    let name = one_at_most(args)?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory.clone()).await?;
        let item = here.item(name.as_deref())?;
        let mut sessions = sessions(client, &item, directory).await?;
        sessions.retain(|it| (all || runs(it)) && (!primary || it.chat_id.is_some()));
        if json {
            let sessions = sessions.iter().map(|it| {
                json!({
                    "chat_id": it.chat_id, "spawn_id": it.spawn_id, "status": activity(it), "harness": it.harness,
                    "agent": it.agent, "model": it.model, "desc": it.desc, "created_at": it.created_at,
                })
            });
            let told = json!({
                "work_id": item.name(), "all": all, "primary": primary, "sessions": sessions.collect::<Vec<_>>(),
            });
            return Ok(Reply::new(told.to_string(), json, DONE));
        }
        let text = match (sessions.is_empty(), all) {
            (true, true) => "No sessions.".to_owned(),
            (true, false) if primary => {
                "No chat is open in it. --all lists those that were.".to_owned()
            }
            (true, false) => "No session runs in it. --all lists those that have ended.".to_owned(),
            (false, _) => session_rows(sessions.iter()),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

fn one_at_most(args: Args) -> Result<Option<String>, String> {
    let mut words = args.words()?;
    match words.len() {
        0 | 1 => Ok(words.pop()),
        _ => Err("expected one work item at most; quote a name that has spaces".to_owned()),
    }
}

/// Put this session into the item. Whoever runs this elsewhere has none to put.
async fn enter(client: &Client, here: &Here, item: &Item) -> io::Result<bool> {
    if !here.is_session() {
        return Ok(false);
    }
    // Another may have its name.
    let path = item.path.to_string_lossy().into_owned();
    let change = PlaceChange::Work(path);
    done(client, ClientRequest::ThreadPlace { change }).await?;
    Ok(true)
}

fn parse_start(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let new = New {
        goal: args.value("--goal")?,
        description: args.value("--desc")?,
        parent: args.value("--parent")?,
        task_dir: args.value("--task-dir")?.map(absolute).transpose()?,
    };
    let [name] = args.positional("one name; quote one that has spaces")?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory.clone()).await?;
        entered(client, &here, directory, &name, &new, json).await
    }))
}

fn parse_switch(args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let [name] = args.positional("one work item")?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory.clone()).await?;
        // Only one that is there.
        here.works()?.get(&name)?;
        entered(client, &here, directory, &name, &New::default(), json).await
    }))
}

async fn entered(
    client: &Client,
    here: &Here,
    directory: Option<PathBuf>,
    name: &str,
    new: &New,
    json: bool,
) -> io::Result<Reply> {
    let works = here.works()?;
    let started = works.start(name, new)?;
    let mut warnings = Vec::new();
    let program = program();
    let called = started.item.name().to_owned();
    if !started.kept.is_empty() {
        let kept = started.kept.join(" and ");
        warnings.push(format!(
            "{called} was there already and keeps its {kept}. `{program} work update {called}` changes that"
        ));
    }
    let is_in = enter(client, here, &started.item).await?;
    if !is_in {
        warnings.push(format!(
            "Meridian started no session here, so none has entered {called}"
        ));
    }
    // Its link leads there by now.
    let here = Here::ask(client, directory).await?;
    let shown = here.listed(&started.item);
    let task_dir = match works.task_dir(&started.item) {
        Some(TaskDir::Here(path)) => Some(path),
        Some(TaskDir::NotHere(why)) => {
            warnings.push(why);
            None
        }
        None => None,
    };
    if json {
        let mut told = json!(shown);
        told["created"] = json!(started.is_new);
        told["task_dir"] = json!(task_dir);
        told["warning"] = json!((!warnings.is_empty()).then(|| warnings.join("\n")));
        return Ok(Reply::new(told.to_string(), json, DONE));
    }
    let what = match (started.is_new, started.is_reopened) {
        (true, _) => "Made",
        (_, true) => "Opened again",
        _ => "Entered",
    };
    let what = match (what, is_in) {
        ("Entered", false) => "Found",
        (what, _) => what,
    };
    let mut text = say_warnings(client, &warnings, json);
    text += &format!(
        "{what}: {called} ({})\nDir: {}",
        shown.status,
        shown_path(&shown.work_dir)
    );
    if let Some(path) = task_dir {
        text += &format!("\nTask dir: {}", shown_path(&path));
    }
    Ok(Reply::new(text, json, DONE))
}

fn parse_update(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let parent = args.value("--parent")?;
    let parent = match (parent, args.flag("--no-parent")) {
        (Some(_), true) => return Err("give --parent or --no-parent, not both".to_owned()),
        (Some(parent), false) if parent.trim().is_empty() => {
            return Err("--no-parent takes it out of the one that it is part of".to_owned());
        }
        (Some(parent), false) => Some(Some(parent)),
        (None, true) => Some(None),
        (None, false) => None,
    };
    let changes = Changes {
        status: args.value("--status")?,
        goal: args.value("--goal")?,
        description: args.value("--desc")?,
        parent,
        task_dir: None,
    };
    let is_nothing = changes.status.is_none()
        && changes.goal.is_none()
        && changes.description.is_none()
        && changes.parent.is_none();
    if is_nothing {
        return Err(
            "say what to change: --status, --goal, --description, --parent or --no-parent"
                .to_owned(),
        );
    }
    let name = one_at_most(args)?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let item = here.works()?.update(&word(&here, name)?, &changes)?;
        Ok(changed(&here, &item, "Updated", json))
    }))
}

fn parse_done(args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let name = one_at_most(args)?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let item = here.item(name.as_deref())?;
        if item.is_done() {
            return Ok(changed(&here, &item, "Already done", json));
        }
        let changes = Changes {
            status: Some("done".to_owned()),
            ..Changes::default()
        };
        let item = here.works()?.update(&word(&here, name)?, &changes)?;
        Ok(changed(&here, &item, "Done", json))
    }))
}

fn parse_rename(args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let mut words = args.words()?.into_iter();
    let (name, new) = match (words.next(), words.next(), words.next()) {
        (Some(new), None, _) => (None, new),
        (Some(name), Some(new), None) => (Some(name), new),
        _ => return Err("expected [<item>] <new name>; quote a name that has spaces".to_owned()),
    };
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let item = here.works()?.rename(&word(&here, name)?, &new)?;
        Ok(changed(&here, &item, "Renamed", json))
    }))
}

/// What finds the item that is meant, for a change: the caller's own by its path, as another may have its name.
fn word(here: &Here, name: Option<String>) -> io::Result<String> {
    match name {
        Some(name) => Ok(name),
        None => {
            let own = here.must_have_own()?;
            Ok(own.path.to_string_lossy().into_owned())
        }
    }
}

fn changed(here: &Here, item: &Item, what: &str, json: bool) -> Reply {
    let shown = here.listed(item);
    let text = match json {
        true => json!(shown).to_string(),
        false => format!("{what}: {} ({})", shown.name, shown.status),
    };
    Reply::new(text, json, DONE)
}

fn parse_path(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let named = args.value("--relpath")?;
    let words = args.words()?;
    let below = match (named, &words[..]) {
        (below, []) => below,
        (None, [below]) => Some(below.clone()),
        _ => return Err("expected one path at most".to_owned()),
    };
    let below = below.map(PathBuf::from);
    let leads_out = |it: &Path| {
        let mut parts = it.components();
        parts.any(|it| !matches!(it, Component::Normal(_) | Component::CurDir))
    };
    if below.as_deref().is_some_and(leads_out) {
        return Err(
            "expected a path in the work item's directory, such as notes/plan.md".to_owned(),
        );
    }
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let own = here.directory_of(&here.item(None)?);
        let path = match &below {
            None => own,
            Some(below) => {
                let path = own.join(below);
                let above = path.parent().expect("it is below another");
                std::fs::create_dir_all(above).map_err(|problem| {
                    error(problem.kind(), format!("{}: {problem}", shown_path(above)))
                })?;
                path
            }
        };
        let text = match json {
            true => json!({ "path": path }).to_string(),
            false => shown_path(&path),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

fn parse_task_dir(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let named = args.value("--task-dir")?;
    let clears = args.flag("--clear");
    let mut words = args.words()?;
    let wanted = match (named, clears) {
        (Some(_), true) => return Err("give a directory or --clear, not both".to_owned()),
        (Some(path), false) => Some(Some(absolute(path)?)),
        (None, true) => Some(None),
        (None, false) => words.pop().map(absolute).transpose()?.map(Some),
    };
    let name = words.pop();
    if !words.is_empty() {
        return Err("expected [<item>] <directory>".to_owned());
    }
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let works = here.works()?;
        let item = match wanted {
            None => here.item(name.as_deref())?,
            Some(task_dir) => {
                let changes = Changes {
                    task_dir: Some(task_dir),
                    ..Changes::default()
                };
                works.update(&word(&here, name)?, &changes)?
            }
        };
        let (path, source, warning) = match works.task_dir(&item) {
            Some(TaskDir::Here(path)) => (Some(path), "work-item", None),
            Some(TaskDir::NotHere(why)) => {
                let root = here.context.project_root.clone();
                (root, "project-root", Some(why))
            }
            None => (here.context.project_root.clone(), "project-root", None),
        };
        if json {
            let told = json!({"work": item.name(), "task_dir": path, "source": source, "warning": warning});
            return Ok(Reply::new(told.to_string(), json, DONE));
        }
        let nowhere = || error(ErrorKind::NotFound, "it has none, and this is no project");
        let text = shown_path(&path.ok_or_else(nowhere)?);
        let warnings = say_warnings(client, warning.as_slice(), json);
        Ok(Reply::new(warnings + &text, json, DONE))
    }))
}
