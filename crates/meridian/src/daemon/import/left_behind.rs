//! `state/left-behind.jsonl`: what an import left where it was, a line for each. Neither the conversation nor a record of what came of
//! it is on this machine any more, so there is nothing to make a thread of. The file says what the ID meant, and how a backup of the CLI's
//! own files calls it. An entry stays until its session is a thread here, so it outlives Python's own files and a failed import.

use super::Known;
use super::table::{Conversation, Fate, Identity, Table};
use crate::transport::replace_private;
use crate::wire::{Refusal, utc};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FILE: &str = "left-behind.jsonl";

/// The left-behind IDs kept in memory: per ID, the projects where it was left behind and whether it was that session's own ID there.
#[derive(Default)]
pub struct Names {
    loaded: RefCell<Option<Snapshot>>,
}

/// Built off the daemon's thread by an import or on first need.
#[derive(Default)]
pub struct Snapshot {
    projects: Vec<String>,
    by_id: HashMap<String, Vec<(u32, bool)>>,
}

#[derive(Deserialize)]
struct Entry {
    project: String,
    #[serde(default)]
    is_chat: bool,
    #[serde(default)]
    chat: Option<String>,
    #[serde(default)]
    spawns: Vec<String>,
}

fn own_id<'a>(is_chat: bool, chat: Option<&'a str>, spawns: &'a [String]) -> Option<&'a str> {
    if is_chat {
        chat.or_else(|| spawns.first().map(String::as_str))
    } else {
        spawns.first().map(String::as_str).or(chat)
    }
}

impl Snapshot {
    fn from_entries<'a>(entries: impl Iterator<Item = &'a LeftBehind>) -> Self {
        let mut built = Self::default();
        let mut index = HashMap::new();
        for entry in entries {
            let own = own_id(entry.is_chat, entry.chat.as_deref(), &entry.spawns);
            let ids = entry.chat.iter().chain(&entry.spawns).map(String::as_str);
            built.record(&mut index, &entry.project, own, ids);
        }
        built.by_id.shrink_to_fit();
        built
    }

    fn load(home: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(path(home)) {
            Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            text => text?,
        };
        let mut built = Self::default();
        let mut index = HashMap::new();
        for line in text.lines() {
            let Ok(entry) = serde_json::from_str::<Entry>(line) else {
                continue;
            };
            let own = own_id(entry.is_chat, entry.chat.as_deref(), &entry.spawns);
            let ids = entry.chat.iter().chain(&entry.spawns).map(String::as_str);
            built.record(&mut index, &entry.project, own, ids);
        }
        built.by_id.shrink_to_fit();
        Ok(built)
    }

    fn record<'a>(
        &mut self,
        index: &mut HashMap<String, u32>,
        project: &str,
        own: Option<&str>,
        ids: impl Iterator<Item = &'a str>,
    ) {
        let slot = match index.get(project) {
            Some(&slot) => slot,
            None => {
                let slot = self.projects.len() as u32;
                self.projects.push(project.to_owned());
                index.insert(project.to_owned(), slot);
                slot
            }
        };
        for id in ids {
            let is_own = own == Some(id);
            let list = self.by_id.entry(id.to_owned()).or_default();
            if let Some((_, had)) = list.iter_mut().find(|(p, _)| *p == slot) {
                *had |= is_own;
            } else {
                list.push((slot, is_own));
            }
        }
    }
}

impl Names {
    /// Projects where `id` was left behind, sorted by project name, and whether any entry there has `id` as its own ID.
    pub fn of(&self, home: &Path, id: &str) -> io::Result<Vec<(String, bool)>> {
        if self.loaded.borrow().is_none() {
            *self.loaded.borrow_mut() = Some(Snapshot::load(home)?);
        }
        let loaded = self.loaded.borrow();
        let snapshot = loaded.as_ref().expect("loaded above");
        let Some(entries) = snapshot.by_id.get(id) else {
            return Ok(Vec::new());
        };
        let mut found: Vec<_> = entries
            .iter()
            .map(|&(slot, is_own)| (snapshot.projects[slot as usize].clone(), is_own))
            .collect();
        found.sort_by(|one, other| one.0.cmp(&other.0));
        Ok(found)
    }

    pub fn replace(&self, snapshot: Snapshot) {
        *self.loaded.borrow_mut() = Some(snapshot);
    }
}

#[derive(Serialize, Deserialize)]
pub struct LeftBehind {
    project: String,
    #[serde(default)]
    is_chat: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat: Option<String>,
    /// The spawns that it ran in, the last one first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    spawns: Vec<String>,
    cli: String,
    /// By its CLI. Absent where it never got as far as a conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store: Option<String>,
    started: String,
    last_used: String,
}

impl LeftBehind {
    fn identity(&self) -> Identity<'_> {
        Identity {
            project: self.project.as_str(),
            is_chat: self.is_chat,
            chat: self.chat.as_deref(),
            spawn: self.spawns.first().map(String::as_str),
        }
    }

    fn key(&self) -> (String, bool, Option<String>, Option<String>) {
        let spawn = if self.is_chat {
            None
        } else {
            self.spawns.first().cloned()
        };
        (self.project.clone(), self.is_chat, self.chat.clone(), spawn)
    }

    fn own_id(&self) -> Option<&str> {
        own_id(self.is_chat, self.chat.as_deref(), &self.spawns)
    }
}

pub fn path(home: &Path) -> PathBuf {
    home.join("state").join(FILE)
}

/// Collect the sessions that this scan leaves behind, without touching disk.
pub fn collect(table: &Table) -> Vec<LeftBehind> {
    let mut found = Vec::new();
    for record in &table.records {
        let Some(chat) = record.chat.filter(|_| record.fate == Fate::LeaveBehind) else {
            continue;
        };
        let (session, store) = match &record.conversation {
            Conversation::Gone { native_id, store } => (Some(native_id.clone()), store.clone()),
            _ => (None, None),
        };
        found.push(LeftBehind {
            project: record.project.to_owned(),
            is_chat: record.is_chat(),
            chat: Some(chat.id.clone()),
            spawns: chat.spawn_ids.iter().rev().cloned().collect(),
            cli: chat.cli.clone(),
            session,
            store,
            started: utc(chat.created_ms),
            last_used: utc(chat.last_ms()),
        });
    }
    found
}

/// Merge new left-behind entries with what was already recorded, dropping an entry only once that very session is a thread here.
/// Returns how many entries remain and the in-memory index built from them.
pub fn update(
    home: &Path,
    found: Vec<LeftBehind>,
    threads: &[Known],
) -> io::Result<(usize, Snapshot)> {
    let path = path(home);
    let mut entries: BTreeMap<(String, bool, Option<String>, Option<String>), LeftBehind> =
        BTreeMap::new();
    match fs::read_to_string(&path) {
        Ok(text) => {
            for line in text.lines() {
                if let Ok(entry) = serde_json::from_str::<LeftBehind>(line) {
                    entries.insert(entry.key(), entry);
                }
            }
        }
        Err(why) if why.kind() == io::ErrorKind::NotFound => {}
        Err(why) => return Err(why),
    }
    for entry in found {
        entries.insert(entry.key(), entry);
    }
    let mut here: HashMap<&str, Vec<Identity<'_>>> = HashMap::new();
    for thread in threads {
        if let Some(id) = Identity::of_known(thread) {
            here.entry(id.project).or_default().push(id);
        }
    }
    entries.retain(|_, entry| {
        let id = entry.identity();
        here.get(entry.project.as_str())
            .is_none_or(|those| !those.iter().any(|it| id.same(it)))
    });
    let mut text = Vec::new();
    for entry in entries.values() {
        serde_json::to_writer(&mut text, entry)?;
        text.push(b'\n');
    }
    let count = entries.len();
    let snapshot = Snapshot::from_entries(entries.values());
    // It is the same as long as nothing came back.
    if fs::read(&path).is_ok_and(|it| it == text) {
        return Ok((count, snapshot));
    }
    replace_private(&path, &text)?;
    Ok((count, snapshot))
}

/// Read the file to say what a left-behind ID was, once `Names::of` has settled that the answer is this refusal.
pub fn explain(
    home: &Path,
    project: Option<&str>,
    id: &str,
    own_only: bool,
) -> io::Result<io::Error> {
    let text = match fs::read_to_string(path(home)) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => String::new(),
        text => text?,
    };
    let quoted = format!("\"{id}\"");
    // Tens of thousands of lines, so only those are read that have it.
    let mut those: Vec<_> = text
        .lines()
        .filter(|it| it.contains(&quoted))
        .filter_map(|it| serde_json::from_str::<LeftBehind>(it).ok())
        .filter(|it| {
            let is_here = project.is_none_or(|project| it.project == project);
            let matches = match own_only {
                true => it.own_id() == Some(id),
                false => it.chat.as_deref() == Some(id) || it.spawns.iter().any(|s| s == id),
            };
            is_here && matches
        })
        .collect();
    those.sort_by(|one, other| {
        (other.own_id() == Some(id))
            .cmp(&(one.own_id() == Some(id)))
            .then_with(|| other.last_used.cmp(&one.last_used))
    });
    let Some(latest) = those.first() else {
        let message = format!(
            "{id} was a session of Python Meridian's, and there was nothing left of it to import"
        );
        return Ok(io::Error::new(
            io::ErrorKind::NotFound,
            Refusal::new("left_behind", message),
        ));
    };
    let cli = &latest.cli;
    let what = match (&latest.session, &latest.store) {
        (Some(session), Some(store)) => format!(
            "{cli} called it {session}, and has no such conversation in {store} any more. Put its file back there and run \
             `meridian-next import` again to have it here"
        ),
        (Some(session), None) => {
            format!("{cli} called it {session}, and nothing tells where that was kept")
        }
        (None, _) => format!("it never got as far as a conversation in {cli}"),
    };
    let others = match those.len() {
        1 => String::new(),
        count => format!(". {} more in other projects were called so", count - 1),
    };
    let message = format!(
        "{id} was a session of Python Meridian's in {}, last used {}, and there was nothing left of it to import: {what}{others}",
        latest.project, latest.last_used
    );
    let refusal = Refusal::new("left_behind", message);
    Ok(io::Error::new(io::ErrorKind::NotFound, refusal))
}
