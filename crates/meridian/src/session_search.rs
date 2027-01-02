//! `session search`: where something was said, each place with the command that opens it.
//!
//! **In one conversation it finds any piece of text**, and reads that conversation to its end. Across conversations it finds words
//! ([`words`]), in an index that this program only reads ([`index`]) and another process fills ([`fill`]): what isn't in yet is counted in
//! the answer. Neither says in an error what was searched for, or what was found.

pub mod fill;
mod index;
mod units;
mod words;

use crate::client::{Client, program, unexpected};
use crate::session_log::quoted;
use index::{Index, Known, Missing, is_damaged};
use meridian::stores;
use meridian::transcripts::{self, Place, Transcript, stamp_of};
use meridian::transport::{Home, error};
use meridian::wire::{ClientRequest, ClientResponse, now_ms};
use meridian_engine::adapter::HarnessKind;
use meridian_engine::transcript::squeezed;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use units::Unit;
use words::Query;

/// Across conversations, without `--limit`.
const USUAL: usize = 100;
/// What was said just now may still be on its way into the index.
const WAIT: Duration = Duration::from_millis(150);
const PREVIEW: usize = 200;

/// Which conversations a search is of: without any of these the project's own.
#[derive(Debug, Default)]
pub struct Scope {
    pub workspace: bool,
    pub global: bool,
    pub work: Option<String>,
}

impl Scope {
    pub fn everything() -> Self {
        Self {
            global: true,
            ..Self::default()
        }
    }
}

/// What names a conversation for good.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub cli: Cow<'static, str>,
    /// As `stores::recorded` has it.
    pub store: String,
    pub id: String,
}

/// A conversation that Meridian knows of.
pub struct Kept {
    pub key: Key,
    pub cli: HarnessKind,
    pub handle: String,
    pub project: String,
    /// See [`ConversationGroup::is_own`](meridian::wire::ConversationGroup::is_own).
    pub is_own: bool,
    pub updated_ms: u64,
    pub alive: bool,
}

/// One that was named.
pub struct One {
    pub name: String,
    pub is_file: bool,
}

/// What a search found, for both forms of the answer.
#[derive(Default)]
struct Found {
    matches: Vec<Match>,
    is_cut: bool,
    total: usize,
    /// Not in the index, or not as they are now.
    pending: usize,
    gone: usize,
    unreadable: usize,
    /// What else there is to say, such as why the index can't be used.
    warnings: Vec<String>,
}

struct Match {
    /// The project, or the CLI of one that was named.
    corpus: String,
    chat: String,
    session_id: String,
    source: &'static str,
    unit: Unit,
    preview: String,
    command: String,
}

/// Everything that a search of this scope covers, each conversation once, the one that was used last first.
pub async fn conversations(client: &Client, scope: &Scope) -> io::Result<Vec<Kept>> {
    let mut all: HashMap<Key, Kept> = HashMap::new();
    let mut stores: HashMap<PathBuf, String> = HashMap::new();
    let mut after = None;
    loop {
        let request = ClientRequest::Conversations {
            project_root: Some(std::env::current_dir()?),
            workspace: scope.workspace,
            global: scope.global,
            work: scope.work.clone(),
            after: after.take(),
        };
        let list = match client.ask(request).await? {
            ClientResponse::Conversations(list) => list,
            other => return Err(unexpected(&other)),
        };
        for group in list.groups {
            // One directory may have been recorded by more than one path.
            let recorded = || stores::recorded(&group.store);
            let store = stores.entry(group.store.clone()).or_insert_with(recorded);
            for it in group.conversations {
                let key = Key {
                    cli: group.harness.name().into(),
                    store: store.clone(),
                    id: it.id,
                };
                let kept = Kept {
                    key: key.clone(),
                    cli: group.harness,
                    handle: it.handle,
                    project: group.project.clone(),
                    is_own: group.is_own,
                    updated_ms: it.updated_ms,
                    alive: it.alive,
                };
                // Threads may share one. It goes by the one that was used last.
                match all.get(&key) {
                    Some(other) if other.updated_ms >= kept.updated_ms => {}
                    _ => drop(all.insert(key, kept)),
                }
            }
        }
        after = list.next;
        if after.is_none() {
            break;
        }
    }
    let mut all: Vec<_> = all.into_values().collect();
    all.sort_by(|one, other| {
        let newest = other.updated_ms.cmp(&one.updated_ms);
        newest.then_with(|| one.handle.cmp(&other.handle))
    });
    Ok(all)
}

/// Any piece of text, in one conversation.
pub fn in_one(
    transcript: Transcript,
    one: &One,
    text: &str,
    limit: Option<usize>,
    as_json: bool,
) -> io::Result<String> {
    let text = squeezed(text).to_lowercase();
    let cli = transcript.cli.name();
    let mut hits = Vec::new();
    let summary = units::read(transcript, &mut |unit| {
        if let Some(at) = piece(&unit.text, &text) {
            let preview = preview(&unit.text, at);
            hits.push((
                Unit {
                    text: String::new(),
                    ..unit
                },
                preview,
            ));
        }
    })?;
    hits.sort_by_key(|(unit, _)| (unit.turn, unit.item));
    let most = limit.unwrap_or(usize::MAX);
    let is_cut = hits.len() > most;
    let session_id = summary.id.unwrap_or_default();
    let of = match one.is_file {
        true => format!("--file {}", quoted(&one.name)),
        false => quoted(&one.name),
    };
    let matches = hits.into_iter().take(most).map(|(unit, preview)| Match {
        corpus: format!("{cli} transcript"),
        chat: match one.is_file {
            true => session_id.clone(),
            false => one.name.clone(),
        },
        session_id: session_id.clone(),
        source: cli,
        command: command(&of, &unit),
        preview,
        unit,
    });
    let found = Found {
        matches: matches.collect(),
        is_cut,
        total: 1,
        warnings: Vec::from_iter(
            summary
                .incomplete
                .then(|| "Part of this conversation couldn't be read.".to_owned()),
        ),
        ..Found::default()
    };
    Ok(found.written(as_json))
}

/// Words, in all of these, which come newest first.
pub fn across(
    kept: &[Kept],
    text: &str,
    limit: Option<usize>,
    as_json: bool,
) -> io::Result<String> {
    let query = Query::read(text).ok_or_else(|| {
        let problem = "a search across conversations finds words, and there is none in this. Name one session to look for signs in it";
        error(ErrorKind::InvalidInput, problem)
    })?;
    let home = Home::from_environment()?;
    let limit = limit.unwrap_or(USUAL);
    let mut found = Found {
        total: kept.len(),
        ..Found::default()
    };
    match look(&home, kept, &query, limit, &mut found) {
        Err(why) if is_damaged(&why) => {
            fill::start(&home, true)?;
            found.pending = found.total;
            let warning = format!("{why}. It is being made again");
            found.warnings.push(warning);
        }
        done => done?,
    }
    Ok(found.written(as_json))
}

fn look(
    home: &Home,
    kept: &[Kept],
    query: &Query,
    limit: usize,
    found: &mut Found,
) -> io::Result<()> {
    let begun = Instant::now();
    let now = now_ms();
    let state = home.root.join("state");
    let mut index = Index::open(&state)?;
    let mut known = index.as_ref().map_or(Ok(HashMap::new()), Index::known)?;
    let mut behind = behind(kept, &known);
    if !behind.is_empty() {
        fill::start(home, false)?;
        while begun.elapsed() < WAIT && !behind.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
            if index.is_none() {
                index = Index::open(&state)?;
            }
            if let Some(index) = &index {
                let mut left = Vec::new();
                for it in behind {
                    if index.seen_ms(&it.key)?.is_none_or(|seen| seen < now) {
                        left.push(it);
                    }
                }
                behind = left;
            }
        }
        found.pending = behind.len();
        known = index.as_ref().map_or(Ok(HashMap::new()), Index::known)?;
    }
    for it in kept {
        match known.get(&it.key).and_then(|it| it.missing) {
            Some(Missing::Gone) => found.gone += 1,
            Some(Missing::Unreadable) => found.unreadable += 1,
            None => {}
        }
    }
    let Some(index) = index else {
        return Ok(());
    };
    let mut hits = index.search(query, kept, &known, limit + 1)?;
    found.is_cut = hits.len() > limit;
    hits.truncate(limit);
    let matches = hits.into_iter().filter_map(|hit| {
        let kept = &kept[hit.of];
        let at = query.find(&hit.unit.text)?;
        // To this caller a handle of another project's may mean another thread, and its CLI's ID means this one.
        let name = match kept.is_own {
            true => &kept.handle,
            false => &kept.key.id,
        };
        Some(Match {
            corpus: kept.project.clone(),
            chat: kept.handle.clone(),
            session_id: kept.key.id.clone(),
            source: kept.cli.name(),
            preview: preview(&hit.unit.text, at),
            command: command(&quoted(name), &hit.unit),
            unit: hit.unit,
        })
    });
    found.matches = matches.collect();
    Ok(())
}

/// Those that aren't in the index as they are now. Only a few are asked after: a thread that did nothing since has the same conversation,
/// unless somebody went on with it without Meridian, and that the next filling finds.
fn behind<'a>(kept: &'a [Kept], known: &HashMap<Key, Known>) -> Vec<&'a Kept> {
    let mut stores: HashMap<(&str, &str), HashMap<String, Place>> = HashMap::new();
    let mut is_behind = |it: &&'a Kept| {
        let Some(known) = known.get(&it.key) else {
            return true;
        };
        let has_done_something = it.updated_ms > known.seen_ms;
        if !has_done_something && !it.alive {
            return false;
        }
        if known.stamp.is_empty() {
            return has_done_something;
        }
        let stamp = match known.path.is_empty() {
            false => stamp_of(Path::new(&known.path)),
            true => {
                let (cli, store) = (it.cli, Path::new(&it.key.store));
                let read = || transcripts::places(cli, store).unwrap_or_default();
                let places = stores
                    .entry((&it.key.cli, &it.key.store))
                    .or_insert_with(read);
                places.get(&it.key.id).and_then(Place::stamp)
            }
        };
        stamp.as_ref() != Some(&known.stamp)
    };
    kept.iter().filter(|it| is_behind(it)).collect()
}

/// The place opens with what was said around it, where a turn is one message, and else alone.
fn command(of: &str, unit: &Unit) -> String {
    let Unit { turn, item, .. } = unit;
    let program = program();
    match unit.role.as_str() {
        "user" => format!("{program} session log {of} --around {turn}"),
        _ => format!("{program} session log {of} --expand {turn}.{item}"),
    }
}

/// Where a piece, which is in lower case, is in a text.
fn piece(text: &str, wanted: &str) -> Option<Range<usize>> {
    let lower = text.to_lowercase();
    let start = lower.find(wanted)?;
    let end = start + wanted.len();
    if text.is_ascii() {
        return Some(start..end);
    }
    // Lower case may be longer or shorter.
    let mut length = 0;
    let mut first = None;
    for (at, it) in text.char_indices() {
        if length >= end {
            return Some(first?..at);
        }
        let next = length + it.to_lowercase().map(char::len_utf8).sum::<usize>();
        if first.is_none() && next > start {
            first = Some(at);
        }
        length = next;
    }
    Some(first?..text.len())
}

/// What is around the hit, which has brackets.
fn preview(text: &str, at: Range<usize>) -> String {
    let (before, hit, after) = (&text[..at.start], &text[at.clone()], &text[at.end..]);
    let room = PREVIEW.saturating_sub(hit.chars().count());
    let count = |text: &str| text.chars().take(room).count();
    let (left, right) = (count(before), count(after));
    // What one side doesn't need, the other may have.
    let left = left.min((room / 2).max(room.saturating_sub(right)));
    let right = right.min(room - left);
    let start = before.char_indices().rev().take(left).last();
    let start = start.map_or(before.len(), |it| it.0);
    let end = after
        .char_indices()
        .nth(right)
        .map_or(after.len(), |it| it.0);
    let hit_end = hit.char_indices().nth(PREVIEW).map_or(hit.len(), |it| it.0);
    format!(
        "{}{}[[{}]]{}{}",
        if start > 0 { "..." } else { "" },
        &before[start..],
        &hit[..hit_end],
        &after[..end],
        if end < after.len() || hit_end < hit.len() {
            "..."
        } else {
            ""
        },
    )
}

pub fn many(count: usize, one: &str) -> String {
    let more = if count == 1 { "" } else { "s" };
    format!("{count} {one}{more}")
}

impl Match {
    fn json(&self) -> Value {
        json!({
            "corpus": self.corpus,
            "chat_id": self.chat,
            "session_id": self.session_id,
            "source": self.source,
            "segment": self.unit.segment,
            "entry_ordinal": self.unit.turn,
            "item": format!("{}.{}", self.unit.turn, self.unit.item),
            "role": self.unit.role,
            "content_preview": self.preview,
            "open_command": self.command,
        })
    }

    fn text(&self) -> String {
        let Unit {
            turn, item, role, ..
        } = &self.unit;
        format!(
            "\n--- {} :: {} ({} {}) item {turn}.{item} [{role}] ---\n{}\nOpen: {}",
            self.corpus, self.chat, self.source, self.session_id, self.preview, self.command
        )
    }
}

impl Found {
    fn not_searched(&self) -> usize {
        self.pending + self.gone + self.unreadable
    }

    fn written(&self, as_json: bool) -> String {
        if as_json {
            let matches: Vec<_> = self.matches.iter().map(Match::json).collect();
            let written = json!({
                "matches": matches,
                "truncated": self.is_cut,
                "warnings": self.warnings,
                "sources_total": self.total,
                "sources_not_searched": self.not_searched(),
                "sources_pending": self.pending,
                "sources_gone": self.gone,
                "sources_unreadable": self.unreadable,
                "complete": !self.is_cut && self.not_searched() == 0,
            });
            return written.to_string();
        }
        let count = self.matches.len();
        let mut lines = vec![match count {
            0 => "Session search — no matches".to_owned(),
            1 => "Session search — 1 match".to_owned(),
            _ => format!("Session search — {count} matches"),
        }];
        if self.is_cut {
            lines[0] += ", and there are more: raise --limit, or search for less";
        }
        let all = many(self.total, "session");
        lines.push(match self.not_searched() {
            0 => format!("Searched {all}."),
            _ => {
                let kinds = [
                    (self.pending, "not in the index yet, or not as it is now"),
                    (
                        self.gone,
                        "without a conversation, as its CLI has none or has deleted it",
                    ),
                    (
                        self.unreadable,
                        "that can't be read: `session log` says why",
                    ),
                ];
                let kinds = kinds.iter().filter(|it| it.0 > 0);
                let kinds: Vec<_> = kinds.map(|it| format!("{} {}", it.0, it.1)).collect();
                let searched = self.total.saturating_sub(self.not_searched());
                format!("Searched {searched} of {all}: {}.", kinds.join("; "))
            }
        });
        if self.pending > 0 {
            lines.push(format!(
                "The index is being brought up to date: search again in a moment. If it stays so, `{} session index` in a terminal says why.",
                program()
            ));
        }
        lines.extend(self.warnings.iter().map(|it| format!("Warning: {it}")));
        lines.extend(self.matches.iter().map(Match::text));
        lines.join("\n")
    }
}
