//! `sessions.jsonl`: a line for each thing that happened to a chat. Python never shortens it, so the file can be larger than memory should
//! hold, and is read line by line. This follows `project_session_event` in `session_fold.py`.

use super::{Policy, PolicyRef, or_default, time};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;

/// A chat as its last line leaves it. Python calls each time that a program had it open a generation, and what isn't said of the first
/// one is of the last.
#[derive(Debug, Clone)]
pub struct Chat {
    pub id: String,
    /// **Not the same for good**: a generation that a harness's own `/clear` or `/resume` began has another.
    pub history_id: Option<String>,
    /// A person had it in their terminal.
    pub is_primary: bool,
    pub cli: String,
    pub native_id: Option<String>,
    /// The directory or database that its conversation is in, by Python's reckoning ([`super::stores_of`]).
    pub native_store: Option<String>,
    pub model: Option<String>,
    pub agent: Option<String>,
    pub skills: Vec<String>,
    pub control_root: Option<String>,
    pub task_cwd: Option<String>,
    pub execution_cwd: Option<String>,
    /// Claude's directory for the account that it had.
    pub account: Option<String>,
    pub work: Option<String>,
    pub policy: Option<PolicyRef>,
    /// Of the first generation.
    pub created_ms: u64,
    pub started_ms: u64,
    pub stopped_ms: Option<u64>,
    /// The spawns that its generations ran in, the last one last.
    pub spawn_ids: Vec<String>,
    pub forked_from: Option<String>,
    pub context_from: Vec<String>,
    pub moved_from: Option<String>,
    pub runs: bool,
    generation: String,
}

impl Chat {
    /// The last time that anything is known to have happened to it.
    pub fn last_ms(&self) -> u64 {
        self.stopped_ms.unwrap_or_default().max(self.started_ms)
    }

    /// Whether this would make another conversation of it, or put it in another place. Python passes such a line over.
    fn contradicts(&self, cli: Option<&str>, store: Option<&str>, native_id: Option<&str>) -> bool {
        let differ = |one: Option<&str>, other: Option<&str>| {
            let some = |it: Option<&str>| it.filter(|it| !it.is_empty()).map(str::to_owned);
            some(one)
                .zip(some(other))
                .is_some_and(|(one, other)| one != other)
        };
        differ(Some(&self.cli), cli)
            || differ(self.native_store.as_deref(), store)
            || differ(self.native_id.as_deref(), native_id)
    }
}

#[derive(Deserialize)]
struct Row {
    #[serde(default = "first_version")]
    v: serde_json::Value,
    #[serde(default)]
    event: String,
    #[serde(default)]
    chat_id: Option<String>,
    #[serde(default)]
    history_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    harness_session_id: Option<String>,
    #[serde(default)]
    native_store: Option<Store>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    control_root: Option<String>,
    #[serde(default)]
    task_cwd: Option<String>,
    #[serde(default)]
    execution_cwd: Option<String>,
    #[serde(default)]
    claude_config_dir: Option<String>,
    #[serde(default)]
    active_work_id: Option<String>,
    #[serde(default)]
    launch_policy_hash: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    launch_policy_snapshot: Option<Box<Policy>>,
    #[serde(default)]
    session_instance_id: String,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    stopped_at: Option<String>,
    #[serde(default)]
    spawn_id: Option<String>,
    #[serde(default)]
    forked_from_chat_id: Option<String>,
    #[serde(default)]
    context_from_chat_id: Option<String>,
    #[serde(default)]
    context_from_chat_ids: Vec<String>,
    #[serde(default)]
    moved_from_chat_id: Option<String>,
    #[serde(default)]
    paths: Option<Move>,
}

fn first_version() -> serde_json::Value {
    1.into()
}

/// A `relocate` says what it replaces.
#[derive(Deserialize)]
#[serde(untagged)]
enum Store {
    Is(String),
    Moved { old: String, new: String },
}

impl Store {
    fn path(self) -> Option<String> {
        match self {
            Self::Is(path) => some(Some(path)),
            Self::Moved { .. } => None,
        }
    }
}

/// A directory that was moved, by every name that it had.
#[derive(Deserialize)]
struct Move {
    old: String,
    new: String,
    #[serde(default)]
    also: Vec<String>,
    /// These stayed.
    #[serde(default)]
    keep: Vec<String>,
}

fn some(text: Option<String>) -> Option<String> {
    let text = text?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn read(journal: &Path, problems: &mut Vec<String>) -> io::Result<BTreeMap<String, Chat>> {
    let mut chats = BTreeMap::new();
    let file = match File::open(journal) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(chats),
        file => file?,
    };
    let mut lines = BufReader::with_capacity(1 << 20, file);
    let (mut line, mut number, mut unread) = (Vec::new(), 0, Vec::new());
    loop {
        line.clear();
        if lines.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        number += 1;
        // The last one may be half written, or be what a killed program left.
        let is_whole = line.ends_with(b"\n");
        if line.trim_ascii().is_empty() {
            continue;
        }
        match serde_json::from_slice::<Row>(&line) {
            Ok(row) if row.v == 1 => apply(&mut chats, row),
            Ok(_) => unread.push(number),
            Err(_) if is_whole => unread.push(number),
            Err(_) => {}
        }
    }
    if let Some(first) = unread.first() {
        problems.push(format!(
            "{}: {} lines can't be read, the first of them line {first}",
            journal.display(),
            unread.len()
        ));
    }
    Ok(chats)
}

fn apply(chats: &mut BTreeMap<String, Chat>, mut row: Row) {
    let Some(id) = some(row.chat_id.take()) else {
        return;
    };
    let known = chats.get_mut(&id);
    match (row.event.as_str(), known) {
        ("start", known) => {
            if let Some(chat) = start(id, row, known.as_deref()) {
                chats.insert(chat.id.clone(), chat);
            }
        }
        ("stop", Some(chat)) if is_of(chat, &row) => {
            let stopped = row.stopped_at.as_deref().and_then(time::read);
            chat.stopped_ms = stopped.or(chat.stopped_ms);
            name_generation(chat, row.session_instance_id);
        }
        ("update", Some(chat)) => update(chat, row),
        ("relocate", Some(chat)) => relocate(chat, row),
        // The rest is about models, and changes no chat.
        _ => {}
    }
}

fn is_of(chat: &Chat, row: &Row) -> bool {
    chat.generation.trim() == row.session_instance_id.trim()
}

fn name_generation(chat: &mut Chat, named: String) {
    if !named.trim().is_empty() {
        chat.generation = named;
    }
}

fn start(id: String, row: Row, known: Option<&Chat>) -> Option<Chat> {
    let cli = row.harness?;
    let native_id = some(row.harness_session_id);
    let native_store = row.native_store.and_then(Store::path);
    if known
        .is_some_and(|it| it.contradicts(Some(&cli), native_store.as_deref(), native_id.as_deref()))
    {
        return None;
    }
    let started_ms = row.started_at.as_deref().and_then(time::read)?;
    let mut context_from = row.context_from_chat_ids;
    if let Some(first) = some(row.context_from_chat_id)
        && !context_from.contains(&first)
    {
        context_from.insert(0, first);
    }
    let own = Chat {
        history_id: row.history_id,
        is_primary: row.kind.as_deref() == Some("primary"),
        cli,
        native_id,
        native_store,
        model: some(row.model),
        agent: some(row.agent),
        skills: row.skills,
        control_root: some(row.control_root),
        task_cwd: some(row.task_cwd),
        execution_cwd: some(row.execution_cwd),
        account: some(row.claude_config_dir),
        work: some(row.active_work_id),
        policy: PolicyRef::of(row.launch_policy_hash, row.launch_policy_snapshot),
        created_ms: started_ms,
        started_ms,
        stopped_ms: None,
        spawn_ids: some(row.spawn_id).into_iter().collect(),
        forked_from: some(row.forked_from_chat_id),
        context_from,
        moved_from: some(row.moved_from_chat_id),
        runs: false,
        generation: row.session_instance_id,
        id,
    };
    let Some(before) = known else {
        return Some(own);
    };
    let mut spawn_ids = before.spawn_ids.clone();
    own.spawn_ids
        .iter()
        .for_each(|it| name_spawn(&mut spawn_ids, it));
    // Where it came from is said once, by the first that says it.
    let context_from = match before.context_from.is_empty() {
        true => own.context_from.clone(),
        false => before.context_from.clone(),
    };
    Some(Chat {
        native_id: own.native_id.clone().or_else(|| before.native_id.clone()),
        native_store: own
            .native_store
            .clone()
            .or_else(|| before.native_store.clone()),
        created_ms: before.created_ms,
        forked_from: before.forked_from.clone().or(own.forked_from.clone()),
        moved_from: before.moved_from.clone().or(own.moved_from.clone()),
        context_from,
        spawn_ids,
        ..own
    })
}

fn name_spawn(all: &mut Vec<String>, id: &str) {
    all.retain(|it| it != id);
    all.push(id.to_owned());
}

fn update(chat: &mut Chat, row: Row) {
    if !is_of(chat, &row) {
        return;
    }
    let native_id = some(row.harness_session_id);
    let native_store = row.native_store.and_then(Store::path);
    if chat.contradicts(None, native_store.as_deref(), native_id.as_deref()) {
        return;
    }
    chat.native_id = native_id.or(chat.native_id.take());
    chat.native_store = chat.native_store.take().or(native_store);
    name_generation(chat, row.session_instance_id);
    if row.active_work_id.is_some() {
        chat.work = some(row.active_work_id);
    }
    if row.claude_config_dir.is_some() {
        chat.account = some(row.claude_config_dir);
    }
    if let Some(spawn) = some(row.spawn_id) {
        name_spawn(&mut chat.spawn_ids, &spawn);
    }
    chat.history_id = row.history_id.or(chat.history_id.take());
    let policy = PolicyRef::of(row.launch_policy_hash, row.launch_policy_snapshot);
    chat.policy = policy.or(chat.policy.take());
}

fn relocate(chat: &mut Chat, row: Row) {
    if let Some(moved) = row.paths {
        let paths = [
            &mut chat.control_root,
            &mut chat.task_cwd,
            &mut chat.execution_cwd,
        ];
        for path in paths.into_iter().flatten() {
            if let Some(new) = moved.apply(path) {
                *path = new;
            }
        }
    }
    if let Some(Store::Moved { old, new }) = row.native_store
        && chat.native_store.as_deref() == Some(&old)
    {
        chat.native_store = Some(new);
    }
}

fn without_slash(path: &str) -> &str {
    match path.trim_end_matches('/') {
        "" => "/",
        path => path,
    }
}

fn below<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(root.trim_end_matches('/'))?;
    (rest.is_empty() || rest.starts_with('/')).then(|| rest.trim_start_matches('/'))
}

impl Move {
    /// `rebase_path` in `paths.py`.
    fn apply(&self, path: &str) -> Option<String> {
        if self.keep.iter().any(|it| it == path) {
            return None;
        }
        let new = without_slash(&self.new);
        let mut olds = std::iter::once(&self.old).chain(&self.also);
        let rest = olds.clone().find_map(|old| below(path, old))?;
        // One that was recorded after the move, or was moved already. Where the new place is in the old one, that goes by each name of it.
        let mut inside = olds.clone().filter_map(|old| below(new, old));
        let is_there = |new: &str| below(path, new).is_some();
        let is_moved = is_there(new)
            || inside
                .any(|tail| olds.any(|old| is_there(&format!("{}/{tail}", without_slash(old)))));
        if is_moved {
            return None;
        }
        Some(match rest {
            "" => new.to_owned(),
            rest => format!("{}/{rest}", new.trim_end_matches('/')),
        })
    }
}
