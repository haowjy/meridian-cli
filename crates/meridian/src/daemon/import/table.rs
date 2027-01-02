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

/// Who a Python session is:
/// - A person's chat: its chat ID (or its spawn ID only if neither side has a chat ID).
/// - A spawn: its chat ID and its spawn ID together. Where one side lacks one of the two, the other decides;
///   where both have it and it differs, they are two sessions.
#[derive(Clone, Copy)]
pub struct Identity<'a> {
    pub project: &'a str,
    pub is_chat: bool,
    pub chat: Option<&'a str>,
    pub spawn: Option<&'a str>,
}

impl<'a> Identity<'a> {
    pub fn of_known(it: &'a Known) -> Option<Self> {
        let imp = it.imported.as_ref()?;
        Some(Self {
            project: it.project.as_str(),
            is_chat: it.handle.starts_with('c'),
            chat: imp.chat.as_deref(),
            spawn: imp.spawn.as_deref(),
        })
    }

    pub fn same(&self, other: &Self) -> bool {
        if self.project != other.project || self.is_chat != other.is_chat {
            return false;
        }
        if self.is_chat {
            return matches!(
                (self.chat.or(self.spawn), other.chat.or(other.spawn)),
                (Some(a), Some(b)) if a == b
            );
        }
        let agrees = |a: Option<&str>, b: Option<&str>| match (a, b) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        let shares_any = (self.chat.is_some() && other.chat.is_some())
            || (self.spawn.is_some() && other.spawn.is_some());
        shares_any && agrees(self.chat, other.chat) && agrees(self.spawn, other.spawn)
    }
}

/// One spawn's record, one chat's, or both where the two are of one session. A person's chat with several primary spawns is one record.
pub struct Record<'a> {
    pub project: &'a str,
    pub chat: Option<&'a Chat>,
    pub spawn: Option<&'a Spawn>,
    /// Earlier primary spawns of this chat that still have directories of their own.
    extra_spawns: Vec<&'a str>,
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
    fn new(
        project: &'a str,
        chat: Option<&'a Chat>,
        spawn: Option<&'a Spawn>,
        extra_spawns: Vec<&'a str>,
    ) -> Self {
        Self {
            project,
            chat,
            spawn,
            extra_spawns,
            ids: Vec::new(),
            conversation: Conversation::None,
            fate: Fate::Import,
            handle: None,
            known: None,
        }
    }

    /// Its chat ID, from `sessions.jsonl` or from the spawn's own record when only that is left.
    pub fn chat_id(&self) -> Option<&'a str> {
        self.chat
            .map(|it| it.id.as_str())
            .or_else(|| self.spawn.and_then(|it| it.chat_id.as_deref()))
    }

    /// Its spawn ID, from its own record or else the last one that its chat names (whether or not that record exists).
    pub fn spawn_id(&self) -> Option<&'a str> {
        self.spawn.map(|it| it.id.as_str()).or_else(|| {
            self.chat
                .and_then(|it| it.spawn_ids.last().map(String::as_str))
        })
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

#[derive(Clone, Copy)]
enum Owner<'a> {
    Record(usize),
    Known(&'a Known),
}

pub struct Table<'a> {
    pub records: Vec<Record<'a>>,
    by_id: HashMap<(&'a str, String), Owner<'a>>,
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
        table.recognize(known);
        table.look_for_conversations(home);
        table.name(known);
        table
    }

    /// What this project means by an ID, if it is in this scan.
    pub fn record(&self, project: &'a str, id: &str) -> Option<&Record<'a>> {
        match self.by_id.get(&(project, id.to_owned()))? {
            Owner::Record(at) => Some(&self.records[*at]),
            Owner::Known(_) => None,
        }
    }

    /// The thread that that is (including retained threads absent from this scan).
    pub fn handle(&self, project: &'a str, id: &str) -> Option<&str> {
        match self.by_id.get(&(project, id.to_owned()))? {
            Owner::Record(at) => self.records[*at].handle.as_deref(),
            Owner::Known(known) => Some(known.handle.as_str()),
        }
    }

    /// The handle and creation time of what `id` means in `project`, for parent-age checks.
    pub fn handle_and_created(&self, project: &'a str, id: &str) -> Option<(&str, u64)> {
        match self.by_id.get(&(project, id.to_owned()))? {
            Owner::Record(at) => {
                let record = &self.records[*at];
                Some((record.handle.as_deref()?, record.created_ms()))
            }
            Owner::Known(known) => Some((known.handle.as_str(), known.created_ms)),
        }
    }

    /// Names stay: every retained thread keeps its handle and old IDs in its project, except that a session's own ID
    /// (a chat's `c…`, a spawn's `p…`) goes before another thread's alias.
    fn name(&mut self, known: &'a [Known]) {
        let matched: HashMap<&str, usize> = self
            .records
            .iter()
            .enumerate()
            .filter_map(|(at, r)| Some((r.known?.handle.as_str(), at)))
            .collect();

        // Tier 1: own IDs of already-known threads first, then own IDs of records in this scan.
        for it in known {
            let owner = match matched.get(it.handle.as_str()) {
                Some(&at) => Owner::Record(at),
                None => Owner::Known(it),
            };
            let project = it.project.as_str();
            if let Entry::Vacant(free) = self.by_id.entry((project, it.handle.clone())) {
                free.insert(owner);
                if let Owner::Record(at) = owner {
                    self.records[at].ids.push(it.handle.clone());
                }
            }
            if let Some(imp) = &it.imported {
                let own_old = if it.handle.starts_with('c') {
                    imp.chat.as_deref()
                } else {
                    imp.spawn
                        .as_deref()
                        .filter(|s| it.handle == *s || it.old_ids.iter().any(|o| o == s))
                };
                if let Some(own_old) = own_old
                    && let Entry::Vacant(free) = self.by_id.entry((project, own_old.to_owned()))
                {
                    free.insert(owner);
                    if let Owner::Record(at) = owner {
                        self.records[at].ids.push(own_old.to_owned());
                    }
                }
            }
        }
        let mut by_own_priority: Vec<_> = (0..self.records.len())
            .filter(|at| matches!(self.records[*at].fate, Fate::Import | Fate::LeaveBehind))
            .collect();
        by_own_priority.sort_by_key(|at| {
            let r = &self.records[*at];
            Reverse((r.spawn.is_some(), r.last_ms()))
        });
        for &at in &by_own_priority {
            let record = &mut self.records[at];
            let own = if record.is_chat() {
                record.chat_id().or_else(|| record.spawn_id())
            } else {
                record.spawn_id().or_else(|| record.chat_id())
            };
            if let Some(id) = own {
                let key = (record.project, id.to_owned());
                if let Entry::Vacant(free) = self.by_id.entry(key) {
                    free.insert(Owner::Record(at));
                    record.ids.push(id.to_owned());
                }
            }
        }

        // Tier 2: aliases (old_ids) of already-known threads first, then other IDs of records in this scan.
        for it in known {
            let owner = match matched.get(it.handle.as_str()) {
                Some(&at) => Owner::Record(at),
                None => Owner::Known(it),
            };
            for id in &it.old_ids {
                if let Entry::Vacant(free) = self.by_id.entry((it.project.as_str(), id.clone())) {
                    free.insert(owner);
                    if let Owner::Record(at) = owner {
                        self.records[at].ids.push(id.clone());
                    }
                }
            }
        }
        let mut latest: Vec<_> = (0..self.records.len())
            .filter(|at| matches!(self.records[*at].fate, Fate::Import | Fate::LeaveBehind))
            .collect();
        latest.sort_by_key(|at| Reverse(self.records[*at].last_ms()));
        for &at in &latest {
            let record = &mut self.records[at];
            let chat = record.chat_id().map(str::to_owned);
            let spawn = record.spawn.map(|it| it.id.clone());
            let earlier = record.chat.map_or(&[][..], |it| &it.spawn_ids);
            let extra = record.extra_spawns.iter().map(|it| (*it).to_owned());
            let others: Vec<String> = chat
                .into_iter()
                .chain(spawn)
                .chain(earlier.iter().rev().cloned())
                .chain(extra)
                .collect();
            for id in others {
                let key = (record.project, id.clone());
                if let Entry::Vacant(free) = self.by_id.entry(key) {
                    free.insert(Owner::Record(at));
                    record.ids.push(id);
                }
            }
        }
        // Tier 3: skipped records (running or unreadable store) take only vacant IDs so they never steal known names,
        // while still resolving handles for child spawns that name them as parent or source.
        for at in 0..self.records.len() {
            if !matches!(self.records[at].fate, Fate::Runs | Fate::Unseen) {
                continue;
            }
            let record = &mut self.records[at];
            let own = if record.is_chat() {
                record.chat_id().or_else(|| record.spawn_id())
            } else {
                record.spawn_id().or_else(|| record.chat_id())
            };
            let chat = record.chat_id().map(str::to_owned);
            let spawn = record.spawn.map(|it| it.id.clone());
            let earlier = record.chat.map_or(&[][..], |it| &it.spawn_ids);
            let extra = record.extra_spawns.iter().map(|it| (*it).to_owned());
            let all: Vec<String> = own
                .map(str::to_owned)
                .into_iter()
                .chain(chat)
                .chain(spawn)
                .chain(earlier.iter().rev().cloned())
                .chain(extra)
                .collect();
            for id in all {
                let key = (record.project, id.clone());
                if let Entry::Vacant(free) = self.by_id.entry(key) {
                    free.insert(Owner::Record(at));
                    record.ids.push(id);
                }
            }
            if record.ids.is_empty()
                && let Some(id) = own
            {
                record.ids.push(id.to_owned());
            }
        }
        for record in &mut self.records {
            let kind = if record.is_chat() { 'c' } else { 'p' };
            record.ids.sort_by(|a, b| {
                (!a.starts_with(kind))
                    .cmp(&(!b.starts_with(kind)))
                    .then_with(|| a.cmp(b))
            });
        }
    }

    /// Those that an earlier import brought. One rule, one pass:
    /// - A person's chat: its chat ID (or its spawn ID only if neither side has a chat ID).
    /// - A spawn: its chat ID and its spawn ID together. Where one side doesn't know one of the two, the other decides;
    ///   where both know it and it differs, they are two sessions.
    fn recognize(&mut self, known: &'a [Known]) {
        let mut chat_by_key: HashMap<(&str, &str), &'a Known> = HashMap::new();
        let mut spawn_by_spawn: HashMap<(&str, &str), Vec<&'a Known>> = HashMap::new();
        let mut spawn_by_chat: HashMap<(&str, &str), Vec<&'a Known>> = HashMap::new();
        for it in known {
            let Some(imported) = &it.imported else {
                continue;
            };
            if it.handle.starts_with('c') {
                if let Some(key) = imported.chat.as_deref().or(imported.spawn.as_deref()) {
                    chat_by_key.insert((it.project.as_str(), key), it);
                }
            } else {
                if let Some(spawn) = imported.spawn.as_deref() {
                    spawn_by_spawn
                        .entry((it.project.as_str(), spawn))
                        .or_default()
                        .push(it);
                }
                if let Some(chat) = imported.chat.as_deref() {
                    spawn_by_chat
                        .entry((it.project.as_str(), chat))
                        .or_default()
                        .push(it);
                }
            }
        }
        let mut seen_keys: HashSet<(&str, bool, Option<&str>, Option<&str>)> = HashSet::new();
        let mut found = HashSet::new();
        for record in &mut self.records {
            let project = record.project;
            let (r_chat, r_spawn) = (record.chat_id(), record.spawn_id());
            let record_id = Identity {
                project,
                is_chat: record.is_chat(),
                chat: r_chat,
                spawn: r_spawn,
            };
            let key = (project, record.is_chat(), r_chat, r_spawn);
            if !seen_keys.insert(key) {
                self.problems.push(format!(
                    "{project}: two records share the same session key ({:?}, {:?})",
                    r_chat, r_spawn
                ));
            }
            let matched = if record.is_chat() {
                r_chat
                    .or(r_spawn)
                    .and_then(|k| chat_by_key.get(&(project, k)).copied())
                    .filter(|it| Identity::of_known(it).is_some_and(|k| record_id.same(&k)))
            } else {
                let candidates = r_spawn
                    .and_then(|s| spawn_by_spawn.get(&(project, s)))
                    .into_iter()
                    .flatten()
                    .chain(
                        r_chat
                            .and_then(|c| spawn_by_chat.get(&(project, c)))
                            .into_iter()
                            .flatten(),
                    )
                    .copied();
                let compatible = |it: &&'a Known| {
                    Identity::of_known(it).is_some_and(|k| record_id.same(&k))
                        && !found.contains(&it.handle)
                };
                // Prefer an exact (chat, spawn) match before a partial one where one side lacked a field.
                let mut best: Option<&'a Known> = None;
                for cand in candidates.filter(compatible) {
                    let imp = cand.imported.as_ref().expect("filtered above");
                    let exact = imp.chat.as_deref() == r_chat && imp.spawn.as_deref() == r_spawn;
                    if exact {
                        best = Some(cand);
                        break;
                    }
                    best.get_or_insert(cand);
                }
                best
            };
            if let Some(it) = matched
                && found.insert(&it.handle)
            {
                record.known = Some(it);
                record.handle = Some(it.handle.clone());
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

    /// Give each that is to be a thread its handle. **No old ID is claimed in `machine/ids/`**: Python reads those claims and would find
    /// its own old IDs ambiguous. An ID that two were called stays with the one used last, and one that a thread here has already stays
    /// with that. Only sessions that need a brand-new ID allocate one from `ids.next`, above every old ID.
    pub fn give_handles(&mut self, ids: &Ids, known: &[Known]) -> io::Result<()> {
        let mut used: HashSet<String> = known.iter().map(|it| it.handle.clone()).collect();
        let mut waiting: Vec<_> = (0..self.records.len())
            .filter(|at| {
                let record = &self.records[*at];
                record.handle.is_none() && matches!(record.fate, Fate::Import | Fate::Runs)
            })
            .collect();
        waiting.sort_by_key(|at| {
            let record = &self.records[*at];
            (Reverse(record.last_ms()), record.project)
        });
        let mut without = Vec::new();
        for at in waiting {
            match self.records[at].own_id().map(str::to_owned) {
                Some(id) if used.insert(id.clone()) => self.records[at].handle = Some(id),
                _ => without.push(at),
            }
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

    /// No new thread may have an ID that a session of Python Meridian's had, also one that is left behind or running.
    fn pass_all_used(&self, ids: &Ids) -> io::Result<()> {
        let (mut max_p, mut max_c) = (0u64, 0u64);
        let all_ids = self.by_id.keys().map(|(_, id)| id.as_str()).chain(
            self.records
                .iter()
                .flat_map(|r| r.ids.iter().map(String::as_str)),
        );
        for id in all_ids {
            let Some(kind) = id.chars().next().filter(|it| matches!(it, 'p' | 'c')) else {
                continue;
            };
            let Ok(number) = id[1..].parse::<u64>() else {
                continue;
            };
            if kind == 'p' {
                max_p = max_p.max(number);
            } else {
                max_c = max_c.max(number);
            }
        }
        ids.raise(max_p, max_c)
    }
}

/// The chats and spawns of one project, each once. A person's chat absorbs all of its primary spawns into one record.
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
        // When a chat names a last spawn, pair only with that spawn's record (or none); an earlier spawn never stands in for it.
        let last = chat.spawn_ids.last();
        let own = match last {
            Some(last) => those.iter().find(|it| it.id == *last).copied(),
            None => those.iter().copied().max_by_key(|it| number(it)),
        };
        let mut extra = Vec::new();
        if chat.is_primary {
            for spawn in those.iter().filter(|it| it.is_primary) {
                paired.insert(&spawn.id);
                if own.is_none_or(|it| it.id != spawn.id) {
                    extra.push(spawn.id.as_str());
                }
            }
        }
        paired.extend(own.map(|it| &it.id));
        records.push(Record::new(&project.id, Some(chat), own, extra));
    }
    let mut orphan_primaries: BTreeMap<&str, Vec<&Spawn>> = BTreeMap::new();
    for spawn in project
        .spawns
        .values()
        .filter(|it| !paired.contains(&it.id))
    {
        if let (true, Some(chat_id)) = (spawn.is_primary, spawn.chat_id.as_deref()) {
            orphan_primaries.entry(chat_id).or_default().push(spawn);
        } else {
            records.push(Record::new(&project.id, None, Some(spawn), Vec::new()));
        }
    }
    for those in orphan_primaries.values() {
        let own = those.iter().copied().max_by_key(|it| number(it));
        let extra = those
            .iter()
            .filter(|it| own.is_none_or(|o| o.id != it.id))
            .map(|it| it.id.as_str())
            .collect();
        records.push(Record::new(&project.id, None, own, extra));
    }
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
