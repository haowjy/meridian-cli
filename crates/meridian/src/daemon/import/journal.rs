//! The journal of a thread that was a session of Python Meridian's. It is written in one go, each line with the time of then.

use super::table::{Conversation, Record, Table};
use super::{Gone, Imported};
use crate::config::load::is_shared_project;
use crate::daemon::state::{
    Answer, Created, Entry, Fact, Message, Outcome, ProcessEnd, Purpose, Recipe,
    State as ThreadState,
};
use crate::limits::Limits;
use crate::places::Places;
use crate::python::{Chat, Launch, Policies, Policy, Spawn, State};
use crate::transport::{error, hash};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::Approval;
use meridian_engine::events::HarnessEvent;
use std::io;

/// How many spawns deep Python Meridian lets a person's own go.
const DEEPEST: u32 = 3;

pub struct Journal {
    pub hash: String,
    pub lines: Vec<u8>,
    /// Each by the name of its file in `answers/`, where two reports with the same text are one.
    pub answers: Vec<(String, String)>,
}

/// Whether `new_bytes` keeps every launch, outcome, report, conversation and spawn record that `old_bytes` has, and how it was started.
/// Only absence (`Some -> None` / missing record) rejects a replacement; a changed value means Python went on and must come over.
pub fn keeps_everything(old_bytes: &[u8], new_bytes: &[u8]) -> io::Result<bool> {
    let old = read_state(old_bytes)?;
    let new = read_state(new_bytes)?;
    if old.native_id.is_some() && new.native_id.is_none() {
        return Ok(false);
    }
    let has_record = |state: &ThreadState| {
        state
            .imported
            .as_ref()
            .is_some_and(|it| it.has_spawn_record)
    };
    if has_record(&old) && !has_record(&new) {
        return Ok(false);
    }
    if old.process.recipe().is_some() && new.process.recipe().is_none() {
        return Ok(false);
    }
    for old_a in &old.assignments {
        let Some(new_a) = new.assignments.iter().find(|it| it.id == old_a.id) else {
            return Ok(false);
        };
        if old_a.outcome.is_some() && new_a.outcome.is_none() {
            return Ok(false);
        }
        if new_a.answers.len() < old_a.answers.len() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn read_state(bytes: &[u8]) -> io::Result<ThreadState> {
    let whole = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let mut state = ThreadState::default();
    for line in bytes[..whole].split_inclusive(|byte| *byte == b'\n') {
        let entry: Entry = serde_json::from_slice(line)
            .map_err(|why| error(io::ErrorKind::InvalidData, why.to_string()))?;
        state.apply(entry);
    }
    Ok(state)
}

/// The same record always gives the same bytes, or each import would write everything anew.
pub fn write<'a>(
    record: &Record<'a>,
    handle: &str,
    table: &Table<'a>,
    policies: &mut Policies,
    problems: &mut Vec<String>,
) -> io::Result<Journal> {
    let project = record.project;
    let spawn = record.spawn.filter(|it| !it.is_primary);
    let named = |id: &str| table.handle(project, id).map(str::to_owned);
    let find = |id: Option<&String>| named(id?).filter(|it| it != handle);
    let chat = record.chat;
    let parent = spawn
        .and_then(|it| it.last().parent_id.as_deref())
        .and_then(|id| table.handle_and_created(project, id))
        .filter(|(p_handle, p_created)| *p_handle != handle && *p_created < record.created_ms())
        .map(|(p_handle, _)| p_handle.to_owned());
    let forked_from = find(chat.and_then(|it| it.forked_from.as_ref()));
    let from_threads = chat
        .map_or(&[][..], |it| &it.context_from)
        .iter()
        .filter_map(|id| named(id).filter(|it| it != handle))
        .collect();

    let mut lines = Lines::default();
    let launches = spawn.map_or(&[][..], |it| &it.launches);
    let started_ms = match spawn {
        Some(spawn) => spawn.last().started_ms,
        None => chat
            .map(|it| it.started_ms)
            .or_else(|| record.spawn?.last().started_ms),
    };
    let is_chat = record.is_chat();
    let policy = match record.policy() {
        Some(recorded) => policies.read(project, recorded, problems),
        // Of an older build. Python too goes on with such a one by its agent as that is now.
        None => {
            let agent = record.said(|it| &it.agent, |it| &it.agent);
            let model = record.said(|it| &it.model, |it| &it.model);
            Some(Policy::of_record(agent, model).into())
        }
    };
    let policy = policy.as_deref();
    let depth = match policy.is_none_or(|it| it.might_spawn(is_chat)) {
        true => DEEPEST.saturating_sub(depth(record, table)),
        false => 0,
    };
    // What its permission mode was is in its recipe.
    let at_birth = Limits {
        may_spawn: depth > 0,
        remaining_depth: depth,
        approval: Approval::Open,
    };
    let mut created = Created::new(handle.to_owned(), project.to_owned(), at_birth);
    describe(record, &mut created);
    created.parent = parent;
    created.forked_from = forked_from;
    created.from_threads = from_threads;
    let mut old_ids = record.ids.clone();
    old_ids.retain(|it| it != handle);
    created.old_ids = old_ids;
    let mut imported = imported(record);
    imported.started_ms = started_ms;
    imported.python = Some(policies.directory_of(project));
    let conversation = match &record.conversation {
        Conversation::Kept { native_id, store } => {
            created.native_store = Some(store.clone());
            Some(native_id.clone())
        }
        Conversation::Gone { native_id, store } => {
            let (native_id, store) = (native_id.clone(), store.clone());
            imported.gone = Some(Gone { native_id, store });
            None
        }
        Conversation::Unknown { native_id, .. } => {
            let (native_id, store) = (native_id.clone(), None);
            imported.gone = Some(Gone { native_id, store });
            None
        }
        Conversation::None => None,
    };
    created.recipe =
        policy.and_then(|it| recipe(it, &created, at_birth, conversation.as_ref(), is_chat));
    // It is filled in below.
    created.imported = Some(Box::new(imported));
    let mut facts = vec![Fact::ThreadCreated(Box::new(created))];
    facts.extend(conversation.map(|native_id| log(HarnessEvent::NativeBound { native_id })));
    lines.add(record.created_ms(), facts);

    let mut answers = Vec::new();
    for launch in launches {
        let from = launch.parent_id.as_ref();
        let from = from.map_or_else(
            || "owner".to_owned(),
            |it| named(it).unwrap_or_else(|| format!("python/{it}")),
        );
        let id = format!("python.{}", launch.number);
        // What it was asked is in the conversation.
        let asked = Message::new(
            id.clone(),
            from,
            Purpose::Request,
            false,
            String::new(),
            None,
            false,
        );
        lines.add(
            launch.started_ms.unwrap_or_default(),
            vec![Fact::Message(asked)],
        );
        let ids = vec![id.clone()];
        let mut facts = vec![log(HarnessEvent::MessageSaved { ids })];
        let report = launch.read_report(problems);
        let (outcome, reason) = outcome(launch, report.is_some());
        if let Some(report) = report {
            let file = format!("{}.md", &hash(&report)[..32]);
            facts.push(Fact::Answer(Answer {
                file: file.clone(),
                message_ids: vec![id],
                unfinished: false,
                worked: false,
            }));
            if answers.iter().all(|(it, _)| *it != file) {
                answers.push((file, report));
            }
        }
        facts.push(Fact::AssignmentEnded {
            outcome,
            reason,
            running: Vec::new(),
        });
        lines.add(launch.ended_ms.unwrap_or_default(), facts);
    }

    let last = record.spawn.map(Spawn::last);
    let mut end = ProcessEnd::default();
    let mut facts = Vec::new();
    if let Some(last) = last {
        end.cancelled = last.state == State::Cancelled;
        // The state of a chat follows from this alone. Where the two contradict each other, Python goes by its own word for it.
        let code = last.exit_code;
        let code = code.filter(|it| !is_chat || (*it == 0) == (last.state == State::Succeeded));
        if is_chat && last.state == State::Failed && code.is_none() {
            end.error = outcome(last, false).1;
        }
        facts.extend(code.map(|code| {
            log(HarnessEvent::HarnessExited {
                code: Some(code),
                signal: None,
                killed: 0,
                error: last.error.clone().filter(|_| is_chat && code != 0),
            })
        }));
    }
    facts.push(Fact::ProcessEnded(end));
    let ended_ms = match spawn {
        Some(spawn) => spawn.last().ended_ms.unwrap_or_else(|| spawn.last_ms()),
        None => record.last_ms(),
    };
    lines.add(ended_ms, facts);
    let (hash, lines) = lines.finish()?;
    Ok(Journal {
        hash,
        lines,
        answers,
    })
}

fn log(event: HarnessEvent) -> Fact {
    Fact::Log { event, at_ms: None }
}

/// The lines, of which none is earlier than the one before it: what Python recorded in two files needn't agree.
#[derive(Default)]
struct Lines(Vec<Entry>);

impl Lines {
    fn add(&mut self, at_ms: u64, facts: Vec<Fact>) {
        let last = self.0.last().map_or(0, |it| it.ts_ms);
        self.0.push(Entry {
            ts_ms: at_ms.max(last),
            log: None,
            request: None,
            process: None,
            facts,
        });
    }

    /// With the hash of all of them in the first, which is of what it says without that.
    fn finish(mut self) -> io::Result<(String, Vec<u8>)> {
        let count = self.0.len() as u64;
        self.on_imported(|it| it.lines = count);
        let hash = hash(self.to_text()?);
        self.on_imported(|it| it.hash.clone_from(&hash));
        Ok((hash, self.to_text()?))
    }

    fn on_imported(&mut self, change: impl FnOnce(&mut Imported)) {
        let first = self.0.first_mut().and_then(|it| it.facts.first_mut());
        if let Some(Fact::ThreadCreated(created)) = first
            && let Some(imported) = &mut created.imported
        {
            change(imported);
        }
    }

    fn to_text(&self) -> io::Result<Vec<u8>> {
        let mut text = Vec::new();
        for entry in &self.0 {
            serde_json::to_writer(&mut text, entry)?;
            text.push(b'\n');
        }
        Ok(text)
    }
}

/// A parent must be strictly older than its spawn, so there can be no circle.
fn parent_of<'a>(record: &Record<'a>, table: &'a Table<'a>) -> Option<&'a Record<'a>> {
    let spawn = record.spawn.filter(|it| !it.is_primary)?;
    let id = spawn.last().parent_id.as_deref()?;
    let parent = table.record(record.project, id)?;
    (parent.created_ms() < record.created_ms()).then_some(parent)
}

/// How many spawns are above it.
fn depth(record: &Record, table: &Table) -> u32 {
    let (mut depth, mut at) = (0, parent_of(record, table));
    while let Some(parent) = at.filter(|_| depth < DEEPEST) {
        depth += 1;
        at = parent_of(parent, table);
    }
    depth
}

/// How to go on with it, by what Python would go on with it. **Its agent's instructions and rules are absent, so that Mars is asked for them
/// before the next start**: Python's name Python's commands, and the agent may be another by now. `None` where nothing says where it worked.
fn recipe(
    policy: &Policy,
    created: &Created,
    limits: Limits,
    conversation: Option<&String>,
    is_chat: bool,
) -> Option<Recipe> {
    let harness = created.harness.filter(|it| it.is_known())?;
    let places = Places {
        task_dir_gone: false,
        task_dir: created.task_dir.clone()?,
        cwd: created.cwd.clone()?,
    };
    let mode = match is_chat {
        true => LaunchMode::NativeTui,
        false => LaunchMode::Contained,
    };
    let text = |it: &str| it.to_owned();
    // One that was held to something stays held to it, whatever its profile says by now. An open one goes by its profile.
    let (approval, is_chosen) = (policy.approval(), policy.is_chosen("approval"));
    Some(Recipe {
        args: policy.extra_args.clone(),
        agent: policy.agent().map(text),
        skills: policy.skills(),
        model: policy.model().map(text),
        harness_model: policy.model_selection_harness_model_id.clone(),
        effort: policy.effort().map(text),
        model_override: policy.chosen_model().map(text),
        effort_override: policy
            .effort()
            .filter(|_| policy.is_chosen("effort"))
            .map(text),
        approval_override: Some(approval).filter(|it| is_chosen || !it.is_open()),
        harness_chosen: policy.is_chosen("harness"),
        sandbox: policy.sandbox().map(text),
        native_store: created.native_store.clone(),
        resume: conversation.cloned(),
        ..Recipe::new(harness, mode, places, limits)
    })
}

/// What lists and `spawn show` say of it.
fn describe(record: &Record, created: &mut Created) {
    let spawn = record.spawn;
    let text = |of_spawn: fn(&Spawn) -> &Option<String>, of_chat: fn(&Chat) -> &Option<String>| {
        record.said(of_spawn, of_chat).cloned()
    };
    created.project_shared = is_shared_project(record.project);
    let root = text(|it| &it.control_root, |it| &it.control_root);
    let ran_in = text(|it| &it.execution_cwd, |it| &it.execution_cwd);
    let task = text(|it| &it.task_cwd, |it| &it.task_cwd);
    // Python's `execution_cwd` of a chat says where its agent works, as `task_cwd` does. The CLI itself starts in the project.
    let cwd = spawn.and_then(|it| it.execution_cwd.clone());
    created.cwd = cwd
        .or_else(|| root.clone())
        .or_else(|| ran_in.clone())
        .map(Into::into);
    created.task_dir = task.or(ran_in).or_else(|| root.clone()).map(Into::into);
    created.project_root = root.map(Into::into);
    created.agent = text(|it| &it.agent, |it| &it.agent);
    created.harness = record.cli();
    created.model = text(|it| &it.model, |it| &it.model);
    created.work_dir_name = text(|it| &it.work, |it| &it.work);
    created.description = spawn.and_then(|it| it.label.clone());
}

fn imported(record: &Record) -> Imported {
    Imported {
        chat: record.chat_id().map(str::to_owned),
        spawn: record.spawn_id().map(str::to_owned),
        has_spawn_record: record.spawn.is_some(),
        hash: String::new(),
        lines: 0,
        started_ms: None,
        gone: None,
        python: None,
    }
}

fn outcome(launch: &Launch, has_report: bool) -> (Outcome, Option<String>) {
    let why = |otherwise: &str| Some(launch.error.clone().unwrap_or_else(|| otherwise.to_owned()));
    match launch.state {
        State::Succeeded => (Outcome::Ok, None),
        State::Cancelled => (Outcome::Cancelled, why("cancelled")),
        State::Failed => {
            let code = launch
                .exit_code
                .map(|it| format!("its CLI exited with code {it}"));
            let otherwise = code.unwrap_or_else(|| "it failed, and nothing says why".to_owned());
            (Outcome::Failed, why(&otherwise))
        }
        // As Python itself settles one whose program was killed.
        State::Open if has_report => (Outcome::Ok, None),
        State::Open => (
            Outcome::Failed,
            why("its program ended without saying how it went"),
        ),
    }
}
