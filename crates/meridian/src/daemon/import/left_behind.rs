//! `state/left-behind.jsonl`: what an import left where it was, a line for each. Neither the conversation nor a record of what came of
//! it is on this machine any more, so there is nothing to make a thread of. The file says what the ID meant, and how a backup of the CLI's
//! own files calls it. An entry stays until its session is a thread here, so it outlives Python's own files and a failed import.

use super::Known;
use super::table::{Conversation, Fate, Table};
use crate::transport::replace_private;
use crate::wire::{Refusal, utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FILE: &str = "left-behind.jsonl";

#[derive(Serialize, Deserialize)]
pub struct LeftBehind {
    project: String,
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

/// Merge new left-behind entries with what was already recorded, dropping an entry only once its session is a thread here.
/// Returns how many entries remain.
pub fn update(home: &Path, found: Vec<LeftBehind>, threads: &[Known]) -> io::Result<usize> {
    let path = path(home);
    let mut entries: BTreeMap<(String, Option<String>), LeftBehind> = BTreeMap::new();
    match fs::read_to_string(&path) {
        Ok(text) => {
            for line in text.lines() {
                if let Ok(entry) = serde_json::from_str::<LeftBehind>(line) {
                    entries.insert((entry.project.clone(), entry.chat.clone()), entry);
                }
            }
        }
        Err(why) if why.kind() == io::ErrorKind::NotFound => {}
        Err(why) => return Err(why),
    }
    for entry in found {
        entries.insert((entry.project.clone(), entry.chat.clone()), entry);
    }
    let mut here: HashSet<(&str, &str)> = HashSet::new();
    for thread in threads {
        here.insert((&thread.project, &thread.handle));
        if let Some(imported) = &thread.imported {
            if let Some(chat) = imported.chat.as_deref() {
                here.insert((&thread.project, chat));
            }
            if let Some(spawn) = imported.spawn.as_deref() {
                here.insert((&thread.project, spawn));
            }
        }
    }
    entries.retain(|_, entry| {
        let has_chat = entry
            .chat
            .as_deref()
            .is_some_and(|id| here.contains(&(entry.project.as_str(), id)));
        let has_spawn = entry
            .spawns
            .iter()
            .any(|id| here.contains(&(entry.project.as_str(), id.as_str())));
        !has_chat && !has_spawn
    });
    let mut text = Vec::new();
    for entry in entries.values() {
        serde_json::to_writer(&mut text, entry)?;
        text.push(b'\n');
    }
    let count = entries.len();
    // It is the same as long as nothing came back.
    if fs::read(&path).is_ok_and(|it| it == text) {
        return Ok(count);
    }
    replace_private(&path, &text)?;
    Ok(count)
}

fn matching(home: &Path, project: Option<&str>, id: &str) -> io::Result<Vec<LeftBehind>> {
    let text = match fs::read_to_string(path(home)) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        text => text?,
    };
    let quoted = format!("\"{id}\"");
    // Tens of thousands of lines, so only those are read that have it.
    let those = text.lines().filter(|it| it.contains(&quoted));
    let those = those.filter_map(|it| serde_json::from_str::<LeftBehind>(it).ok());
    let is_it = |it: &LeftBehind| {
        let is_here = project.is_none_or(|project| it.project == project);
        is_here && (it.chat.as_deref() == Some(id) || it.spawns.iter().any(|it| it == id))
    };
    Ok(those.filter(is_it).collect())
}

/// Projects where `id` was left behind.
pub fn projects(home: &Path, id: &str) -> io::Result<Vec<String>> {
    let projects: BTreeSet<String> = matching(home, None, id)?
        .into_iter()
        .map(|it| it.project)
        .collect();
    Ok(projects.into_iter().collect())
}

/// Why an ID that a session of Python Meridian's had means none here: in this project, or in any. `None` where none was called so.
pub fn why(home: &Path, project: Option<&str>, id: &str) -> io::Result<Option<io::Error>> {
    let mut those = matching(home, project, id)?;
    those.sort_by(|one, other| other.last_used.cmp(&one.last_used));
    let Some(latest) = those.first() else {
        return Ok(None);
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
    Ok(Some(io::Error::new(io::ErrorKind::NotFound, refusal)))
}
