//! What Python Meridian recorded of the sessions it ran, as its own code reads that: `src/meridian/lib/state/`, in
//! `session_fold.py` and `spawn/`. **Nothing here writes or locks**: other programs use that home meanwhile, and a file's times may be
//! what one of them goes by.
//!
//! The records are of many builds, and some are damaged. What can't be read is named in [`Project::problems`] and passed over.

mod policy;
mod sessions;
mod spawns;
mod time;

use crate::transport::names_in;
use meridian_engine::adapter::{HarnessKind, Surroundings, native_store};
use meridian_engine::{HOME_VARIABLE, running_since};
pub use policy::{Policies, Policy, PolicyRef};
use serde::Deserialize;
pub use sessions::Chat;
pub use spawns::{Launch, Spawn, State};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// One of the directories in `projects/`.
pub struct Project {
    /// The directory's name, which is the project's ID.
    pub id: String,
    pub chats: BTreeMap<String, Chat>,
    pub spawns: BTreeMap<String, Spawn>,
    pub problems: Vec<String>,
}

/// The directories in `projects/`, whatever they hold.
pub fn projects(home: &Path) -> io::Result<Vec<String>> {
    let mut names = names_in(&home.join("projects"))?;
    names.sort();
    Ok(names)
}

pub fn read(home: &Path, id: String) -> Project {
    let directory = home.join("projects").join(&id);
    let mut project = Project {
        id,
        chats: BTreeMap::new(),
        spawns: BTreeMap::new(),
        problems: Vec::new(),
    };
    let journal = directory.join("sessions.jsonl");
    match sessions::read(&journal, &mut project.problems) {
        Ok(chats) => project.chats = chats,
        Err(why) => project
            .problems
            .push(format!("{}: {why}", journal.display())),
    }
    let spawns = directory.join("spawns");
    match spawns::read(&spawns, &mut project.problems) {
        Ok(found) => project.spawns = found,
        Err(why) => project
            .problems
            .push(format!("{}: {why}", spawns.display())),
    }
    project.settle(&directory);
    project
}

impl Project {
    /// What needs more than one record: which still run.
    fn settle(&mut self, directory: &Path) {
        for id in open_chats(directory, &self.spawns) {
            if let Some(chat) = self.chats.get_mut(&id) {
                chat.runs = true;
            }
        }
    }
}

/// Whether one that was imported from this project runs there now, or another session with its conversation: that of a chat is in the
/// records of the spawns that it ran in, which are far shorter than `sessions.jsonl`.
pub fn runs_now(
    directory: &Path,
    chat: Option<&str>,
    spawn: Option<&str>,
    conversation: Option<(HarnessKind, &str)>,
) -> bool {
    // What can't be read says nothing, as for an import.
    let spawns = spawns::read(&directory.join("spawns"), &mut Vec::new()).unwrap_or_default();
    let open = open_chats(directory, &spawns);
    let is_it = |it: &Spawn| {
        let its = it.cli.as_deref().zip(it.native_id.as_deref());
        spawn == Some(&it.id)
            || its.is_some() && its == conversation.map(|(cli, id)| (cli.name(), id))
    };
    let is_open = |it: &Spawn| it.runs || it.chats().any(|chat| open.contains(chat));
    chat.is_some_and(|it| open.contains(it)) || spawns.values().any(|it| is_it(it) && is_open(it))
}

fn open_chats(directory: &Path, spawns: &BTreeMap<String, Spawn>) -> BTreeSet<String> {
    let mut open = BTreeSet::from_iter(with_live_owner(directory));
    // The one that such a process has gone on with has no owner of its own.
    for spawn in spawns.values().filter(|it| it.runs) {
        open.extend(spawn.chats().cloned());
    }
    open
}

/// The chats that a program has open, by the leases that those wrote.
fn with_live_owner(directory: &Path) -> Vec<String> {
    #[derive(Deserialize)]
    struct Lease {
        owner_pid: Option<u32>,
        owner_created_at_epoch: Option<f64>,
    }
    let directory = directory.join("sessions");
    // Without them nothing says who has a chat open.
    let mut chats = names_in(&directory).unwrap_or_default();
    chats.retain_mut(|name| {
        let Some(chat) = name.strip_suffix(".lease.json").map(str::to_owned) else {
            return false;
        };
        let lease = fs::read(directory.join(&*name)).ok();
        *name = chat;
        let lease = lease.and_then(|it| serde_json::from_slice::<Lease>(&it).ok());
        lease.is_some_and(|it| runs(it.owner_pid, it.owner_created_at_epoch))
    });
    chats
}

/// Whether the process that was born then still runs. It is taken to where nothing tells: whoever says that a session has ended while it
/// runs would have it opened twice.
fn runs(pid: Option<u32>, born: Option<f64>) -> bool {
    /// The clock may have been set since.
    const TOLERANCE: Duration = Duration::from_secs(1);
    let Some(pid) = pid else {
        return false;
    };
    let Ok(Some(since)) = running_since(pid) else {
        return false;
    };
    let Some(born) = born.and_then(|it| Duration::try_from_secs_f64(it).ok()) else {
        return true;
    };
    since.abs_diff(born) <= TOLERANCE
}

/// Where the conversation is, in the terms of [`crate::stores`]: Python records the directory that its file is in, which is below that.
/// An old record says nothing. Then it is where that CLI keeps them when nothing says otherwise, the first of these that has it.
pub fn stores_of(
    home: &Path,
    cli: HarnessKind,
    recorded: Option<&str>,
    account: Option<&str>,
) -> Vec<PathBuf> {
    let above = |path: &Path, levels: usize| path.ancestors().nth(levels).map(Path::to_owned);
    // Of the conversations that Python's Pi had for itself, some are in this directory and some in one of it for each project.
    let own_of_pi = Path::new("meridian-pi").join("sessions");
    if let Some(recorded) = recorded.map(Path::new) {
        let store = match cli {
            HarnessKind::Claude | HarnessKind::Agy => above(recorded, 2),
            HarnessKind::Codex => above(recorded, 1),
            HarnessKind::Pi if !recorded.ends_with(&own_of_pi) => above(recorded, 1),
            _ => None,
        };
        return vec![store.unwrap_or_else(|| recorded.to_owned())];
    }
    if let (HarnessKind::Claude, Some(account)) = (cli, account) {
        return vec![account.into()];
    }
    let person = std::env::home_dir().unwrap_or_default();
    let env = [(
        HOME_VARIABLE.to_owned(),
        person.to_string_lossy().into_owned(),
    )];
    let surroundings = Surroundings {
        env: &env,
        directory: &person,
    };
    let mut stores = Vec::new();
    if cli == HarnessKind::Pi {
        stores.push(home.join(own_of_pi));
    }
    stores.extend(native_store(cli, surroundings));
    stores
}
