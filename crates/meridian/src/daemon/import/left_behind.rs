//! `state/left-behind.jsonl`: what the last import left where it was, a line for each. Neither the conversation nor a record of what came of
//! it is on this machine any more, so there is nothing to make a thread of. The file says what the ID meant, and how a backup of the CLI's
//! own files calls it. It is no journal: every import writes it anew, as a conversation may be put back.

use super::table::{Conversation, Fate, Table};
use crate::transport::replace_private;
use crate::wire::{Refusal, utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const FILE: &str = "left-behind.jsonl";

#[derive(Serialize, Deserialize)]
struct LeftBehind {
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

/// Returns how many there are.
pub fn write(home: &Path, table: &Table) -> io::Result<usize> {
    let (mut text, mut count) = (Vec::new(), 0);
    for record in &table.records {
        let Some(chat) = record.chat.filter(|_| record.fate == Fate::LeaveBehind) else {
            continue;
        };
        let (session, store) = match &record.conversation {
            Conversation::Gone { native_id, store } => (Some(native_id.clone()), store.clone()),
            _ => (None, None),
        };
        let left = LeftBehind {
            project: record.project.to_owned(),
            chat: Some(chat.id.clone()),
            spawns: chat.spawn_ids.iter().rev().cloned().collect(),
            cli: chat.cli.clone(),
            session,
            store,
            started: utc(chat.created_ms),
            last_used: utc(chat.last_ms()),
        };
        serde_json::to_writer(&mut text, &left)?;
        text.push(b'\n');
        count += 1;
    }
    let path = path(home);
    // It is the same as long as nothing came back.
    if fs::read(&path).is_ok_and(|it| it == text) {
        return Ok(count);
    }
    replace_private(&path, &text)?;
    Ok(count)
}

/// Why an ID that a session of Python Meridian's had means none here: in this project, or in any. `None` where none was called so.
pub fn why(home: &Path, project: Option<&str>, id: &str) -> io::Result<Option<io::Error>> {
    let text = match fs::read_to_string(path(home)) {
        Err(why) if why.kind() == io::ErrorKind::NotFound => return Ok(None),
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
    let mut those: Vec<_> = those.filter(is_it).collect();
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
