//! Which thread each of Python Meridian's records becomes, settled for all of them before anything is written: a parent, a fork or `--from`
//! names another by an ID that two projects may each have given, and only this table says which thread that is.

use super::Known;
use crate::ids::Ids;
use crate::python::{Chat, Project, Spawn, stores_of};
use crate::{stores, transcripts};
use meridian_engine::adapter::HarnessKind;
use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

/// One spawn's record, one chat's, or both where the two are of one session. **A spawn is never two of these, and two are never one**: a
/// chat that several spawns name is that of one of them, and the others stand alone.
pub struct Record<'a> {
    pub project: &'a str,
    pub chat: Option<&'a Chat>,
    pub spawn: Option<&'a Spawn>,
    /// All that it was called, the one that it is called now first. In its project no other record has one of them.
    pub ids: Vec<String>,
    pub conversation: Conversation,
    pub fate: Fate,
    /// The thread that it is or becomes.
    pub handle: Option<String>,
    /// An earlier import brought it.
    pub known: Option<&'a Known>,
}

/// What its CLI has of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conversation {
    /// It never got as far as one.
    None,
    /// In this store, as [`stores::recorded`] writes that.
    Kept { native_id: String, store: String },
    /// Another thread has it: the one that went on with it last.
    Of(String),
    /// It isn't where the CLI had it, or nothing tells where that was.
    Gone {
        native_id: String,
        store: Option<String>,
    },
    /// Nobody can look.
    Unknown { native_id: String, why: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Import,
    /// Neither the conversation nor a spawn's record is left.
    LeaveBehind,
    /// It isn't over.
    Runs,
    /// Whether there is anything to import can't be seen now.
    Unseen,
}

impl<'a> Record<'a> {
    fn new(project: &'a str, chat: Option<&'a Chat>, spawn: Option<&'a Spawn>) -> Self {
        Self {
            project,
            chat,
            spawn,
            ids: Vec::new(),
            conversation: Conversation::None,
            fate: Fate::Import,
            handle: None,
            known: None,
        }
    }

    pub fn cli(&self) -> Option<HarnessKind> {
        let name = self.chat.map(|it| it.cli.as_str());
        let name = name.or_else(|| self.spawn?.cli.as_deref())?;
        let of = |it: &str| serde::Deserialize::deserialize(serde_json::Value::from(it)).ok();
        of(name)
    }

    /// Whether a person had it in their terminal.
    pub fn is_chat(&self) -> bool {
        match self.spawn {
            Some(spawn) => spawn.is_primary,
            None => self.chat.is_some_and(|it| it.is_primary),
        }
    }

    pub fn last_ms(&self) -> u64 {
        let chat = self.chat.map_or(0, Chat::last_ms);
        chat.max(self.spawn.map_or(0, Spawn::last_ms))
    }

    pub fn created_ms(&self) -> u64 {
        let chat = self.chat.map(|it| it.created_ms);
        let created = chat
            .into_iter()
            .chain(self.spawn.and_then(Spawn::created_ms));
        created.min().unwrap_or_default()
    }

    fn runs(&self) -> bool {
        self.chat.is_some_and(|it| it.runs) || self.spawn.is_some_and(|it| it.runs)
    }

    /// The ID that it keeps where it can.
    fn own_id(&self) -> Option<&str> {
        let kind = if self.is_chat() { 'c' } else { 'p' };
        let id = self.ids.first()?;
        id.starts_with(kind).then_some(id)
    }
}

pub struct Table<'a> {
    pub records: Vec<Record<'a>>,
    by_id: HashMap<(&'a str, String), usize>,
    /// The stores that can't be read, each with why.
    pub problems: Vec<String>,
}

impl<'a> Table<'a> {
    /// Every record there is. None has a handle yet, or is known to have a conversation.
    pub fn new(home: &Path, projects: &'a [Project], known: &'a [Known]) -> Self {
        let mut records = Vec::new();
        for project in projects {
            pair(project, &mut records);
        }
        let mut table = Self {
            records,
            by_id: HashMap::new(),
            problems: Vec::new(),
        };
        table.name();
        table.recognize(known);
        table.look_for_conversations(home);
        table
    }

    /// What this project means by an ID.
    pub fn record(&self, project: &'a str, id: &str) -> Option<&Record<'a>> {
        let at = self.by_id.get(&(project, id.to_owned()))?;
        Some(&self.records[*at])
    }

    /// The thread that that is.
    pub fn handle(&self, project: &'a str, id: &str) -> Option<&str> {
        self.record(project, id)?.handle.as_deref()
    }

    /// First the ID by which a record is known, then what else it was called. The one used last has it where two were called the same.
    fn name(&mut self) {
        let mut latest: Vec<_> = (0..self.records.len()).collect();
        latest.sort_by_key(|at| Reverse(self.records[*at].last_ms()));
        let candidates = |record: &Record| {
            let spawn = record.spawn.map(|it| it.id.clone());
            let chat = record.chat.map(|it| it.id.clone());
            let own = match record.is_chat() {
                true => [chat, spawn],
                false => [spawn, chat],
            };
            let own: Vec<_> = own.into_iter().flatten().collect();
            let chat_of_spawn = record.spawn.and_then(|it| it.chat_id.clone());
            let earlier = record.chat.map_or(&[][..], |it| &it.spawn_ids);
            let others = chat_of_spawn
                .into_iter()
                .chain(earlier.iter().rev().cloned());
            (own, others.collect::<Vec<_>>())
        };
        for is_own in [true, false] {
            for at in &latest {
                let record = &mut self.records[*at];
                let (own, others) = candidates(record);
                for id in if is_own { own } else { others } {
                    let key = (record.project, id.clone());
                    if let Entry::Vacant(free) = self.by_id.entry(key) {
                        free.insert(*at);
                        record.ids.push(id);
                    }
                }
            }
        }
        for record in &mut self.records {
            // A spawn whose record Python has deleted is known only by its chat's.
            let kind = if record.is_chat() { 'c' } else { 'p' };
            record.ids.sort_by_key(|it| !it.starts_with(kind));
        }
    }

    /// Those that an earlier import brought. Each stays the thread that it is.
    fn recognize(&mut self, known: &'a [Known]) {
        let mut by_id = HashMap::new();
        for it in known {
            let Some(imported) = &it.imported else {
                continue;
            };
            for id in [&imported.spawn, &imported.chat].into_iter().flatten() {
                by_id.insert((it.project.as_str(), id.as_str()), it);
            }
        }
        let mut found = HashSet::new();
        for by_spawn in [true, false] {
            for record in &mut self.records {
                let id = match by_spawn {
                    true => record.spawn.map(|it| it.id.as_str()),
                    false => record.chat.map(|it| it.id.as_str()),
                };
                let it = id.and_then(|id| by_id.get(&(record.project, id)));
                if let Some(it) = it.filter(|_| record.known.is_none())
                    && found.insert(&it.handle)
                {
                    record.known = Some(it);
                    record.handle = Some(it.handle.clone());
                }
            }
        }
    }

    /// Only where a CLI had it: a copy of its directory has the same IDs.
    fn look_for_conversations(&mut self, home: &Path) {
        let mut looked = Stores::default();
        for record in &mut self.records {
            let native_id = record.chat.and_then(|it| it.native_id.as_ref());
            let native_id = native_id.or_else(|| record.spawn?.native_id.as_ref());
            if let Some((native_id, cli)) = native_id.zip(record.cli()) {
                let recorded = record.chat.and_then(|it| it.native_store.as_deref());
                let account = record.chat.and_then(|it| it.account.as_deref());
                let account = account.or_else(|| record.spawn?.account.as_deref());
                let stores = stores_of(home, cli, recorded, account);
                record.conversation = looked.find(cli, stores, native_id);
            }
            let has_one = matches!(record.conversation, Conversation::Kept { .. });
            record.fate = match &record.conversation {
                _ if record.runs() => Fate::Runs,
                _ if has_one || record.spawn.is_some() || record.known.is_some() => Fate::Import,
                Conversation::Unknown { .. } => Fate::Unseen,
                _ => Fate::LeaveBehind,
            };
        }
        self.problems.extend(looked.problems);
    }

    /// Give each that is to be a thread its handle, and take that in `machine/ids`. An ID that two were called stays with the one used last, and
    /// one that a thread here has already stays with that.
    pub fn give_handles(&mut self, ids: &Ids, known: &[Known]) -> io::Result<()> {
        let mut used: HashSet<String> = known.iter().map(|it| it.handle.clone()).collect();
        let mut waiting: Vec<_> = (0..self.records.len())
            .filter(|at| {
                let record = &self.records[*at];
                record.handle.is_none() && matches!(record.fate, Fate::Import | Fate::Runs)
            })
            .collect();
        waiting.sort_by_key(|at| Reverse(self.records[*at].last_ms()));
        let mut without = Vec::new();
        while !waiting.is_empty() {
            let (mut wanted, mut later) = (Vec::new(), Vec::new());
            let mut asked = HashSet::new();
            for at in waiting {
                match self.records[at].own_id() {
                    Some(id) if used.contains(id) => without.push(at),
                    Some(id) if !asked.insert(id.to_owned()) => later.push(at),
                    Some(_) => wanted.push(at),
                    None => without.push(at),
                }
            }
            let names = wanted.iter().map(|at| {
                let record = &self.records[*at];
                (record.own_id().unwrap_or_default(), record.project)
            });
            let taken = ids.take(&names.collect::<Vec<_>>())?;
            for (at, is_taken) in wanted.into_iter().zip(taken) {
                match self.records[at].own_id().map(str::to_owned) {
                    Some(id) if is_taken => {
                        used.insert(id.clone());
                        self.records[at].handle = Some(id);
                    }
                    _ => without.push(at),
                }
            }
            waiting = later;
        }
        self.pass_all_used(ids)?;
        // In the order of their use, so that a repeated import would give them again in the same one.
        without.sort_by_key(|at| self.records[*at].created_ms());
        for at in without {
            let record = &mut self.records[at];
            // One that runs isn't imported yet, and the next import couldn't know what this one had called it.
            if record.fate == Fate::Import {
                let kind = if record.is_chat() { 'c' } else { 'p' };
                record.handle = Some(ids.next(kind, record.project)?);
            }
        }
        Ok(())
    }

    /// No new thread may have an ID that a session of Python Meridian's had, also one that is left behind.
    fn pass_all_used(&self, ids: &Ids) -> io::Result<()> {
        let mut highest: BTreeMap<char, (u64, &(&str, String))> = BTreeMap::new();
        for named in self.by_id.keys() {
            let (_, id) = named;
            let Some(kind) = id.chars().next().filter(|it| matches!(it, 'p' | 'c')) else {
                continue;
            };
            let Ok(number) = id[1..].parse() else {
                continue;
            };
            let known = highest.entry(kind).or_insert((number, named));
            // Two projects may have it, and the same one takes it each time.
            *known = (*known).max((number, named));
        }
        let highest = highest
            .values()
            .map(|(_, (project, id))| (id.as_str(), *project));
        ids.take(&highest.collect::<Vec<_>>()).map(drop)
    }

    /// **A conversation is one thread's**, so that whatever looks for it finds the same: that of the one that went on with it last. A
    /// thread that Meridian here has gone on with keeps it.
    pub fn share_out(&mut self, known: &[Known]) {
        let mut sharing: BTreeMap<(&str, String, String), Vec<usize>> = BTreeMap::new();
        for (at, record) in self.records.iter().enumerate() {
            if let (Conversation::Kept { native_id, store }, Some(cli)) =
                (&record.conversation, record.cli())
                && record.handle.is_some()
            {
                let key = (cli.name(), store.clone(), native_id.clone());
                sharing.entry(key).or_default().push(at);
            }
        }
        let mut held = HashMap::new();
        for it in known {
            let is_free = it.imported.as_ref().is_some_and(|it| it.is_untouched);
            if let Some((cli, store, native_id)) = it.conversation.as_ref().filter(|_| !is_free) {
                let key = (cli.as_str(), store.clone(), native_id.clone());
                held.insert(key, &it.handle);
            }
        }
        for (key, those) in sharing {
            let latest = those
                .iter()
                .max_by_key(|at| (self.records[**at].last_ms(), &self.records[**at].handle));
            let latest = latest.and_then(|at| self.records[*at].handle.clone());
            let Some(owner) = held.get(&key).map(|it| (*it).to_owned()).or(latest) else {
                continue;
            };
            for at in those {
                if self.records[at].handle.as_ref() != Some(&owner) {
                    self.records[at].conversation = Conversation::Of(owner.clone());
                }
            }
        }
    }
}

/// The chats and spawns of one project, each once.
fn pair<'a>(project: &'a Project, records: &mut Vec<Record<'a>>) {
    let mut naming: BTreeMap<&str, Vec<&Spawn>> = BTreeMap::new();
    for spawn in project.spawns.values() {
        if let Some(chat) = &spawn.chat_id {
            naming.entry(chat).or_default().push(spawn);
        }
    }
    let number = |it: &Spawn| it.id.get(1..).and_then(|it| it.parse::<u64>().ok());
    let mut paired = HashSet::new();
    for chat in project.chats.values() {
        let those = naming.get(chat.id.as_str()).map_or(&[][..], |it| it);
        let last = chat.spawn_ids.last();
        let own = those.iter().find(|it| Some(&it.id) == last).copied();
        let own = own.or_else(|| those.iter().copied().max_by_key(|it| number(it)));
        // One that never said which chat it had.
        let own = own.or_else(|| {
            let named = chat.spawn_ids.iter().rev();
            let mut named = named.filter_map(|it| project.spawns.get(it));
            named.find(|it| it.chat_id.is_none() && !paired.contains(&it.id))
        });
        paired.extend(own.map(|it| &it.id));
        records.push(Record::new(&project.id, Some(chat), own));
    }
    let alone = project
        .spawns
        .values()
        .filter(|it| !paired.contains(&it.id));
    records.extend(alone.map(|it| Record::new(&project.id, None, Some(it))));
}

/// What each store has, so that none is gone through twice.
#[derive(Default)]
struct Stores {
    found: HashMap<(&'static str, PathBuf), Store>,
    problems: Vec<String>,
}

struct Store {
    /// As it is recorded.
    name: String,
    ids: Result<HashSet<String>, String>,
}

impl Stores {
    fn find(&mut self, cli: HarnessKind, stores: Vec<PathBuf>, native_id: &str) -> Conversation {
        let native_id = native_id.to_owned();
        let mut first = None;
        // Python had one for a CLI that this build doesn't know, and that one is of no use to anybody here.
        let stores = match cli.is_known() {
            true => stores,
            false => Vec::new(),
        };
        for path in stores {
            let problems = &mut self.problems;
            let store = self.found.entry((cli.name(), path));
            let store = store.or_insert_with_key(|(_, path)| {
                let ids = transcripts::all(cli, path).map_err(|it| it.to_string());
                problems.extend(ids.as_ref().err().cloned());
                Store {
                    name: stores::recorded(path),
                    ids,
                }
            });
            match &store.ids {
                Ok(ids) if ids.contains(&native_id) => {
                    let store = store.name.clone();
                    return Conversation::Kept { native_id, store };
                }
                Ok(_) => first = first.or_else(|| Some(store.name.clone())),
                Err(why) => {
                    let why = why.clone();
                    return Conversation::Unknown { native_id, why };
                }
            }
        }
        Conversation::Gone {
            native_id,
            store: first,
        }
    }
}
