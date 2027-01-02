//! The journal of a thread that was a session of Python Meridian's. It is written in one go, each line with the time of then.

use super::table::{Conversation, Record, Table};
use super::{Gone, HowStarted, Imported, Unknown};
use crate::config::load::is_shared_project;
use crate::daemon::state::{Answer, Created, Entry, Fact, Message, Outcome, ProcessEnd, Purpose};
use crate::python::{Launch, Policy, PolicyRef, Spawn, State};
use crate::transport::hash;
use meridian_engine::events::HarnessEvent;
use std::io;

/// How many spawns deep Python Meridian lets a person's own go.
const DEEPEST: u32 = 3;

pub struct Journal {
    pub hash: String,
    pub lines: Vec<u8>,
    pub reports: usize,
    /// Each by the name of its file in `answers/`, where two reports with the same text are one.
    pub answers: Vec<(String, String)>,
    pub has_conversation: bool,
}

/// The same record always gives the same bytes, or each import would write everything anew.
pub fn write<'a>(
    record: &Record<'a>,
    handle: &str,
    table: &Table<'a>,
    problems: &mut Vec<String>,
) -> io::Result<Journal> {
    let project = record.project;
    let spawn = record.spawn.filter(|it| !it.is_primary);
    let mut unknown = Unknown::default();
    let named = |id: &str| table.handle(project, id).map(str::to_owned);
    let find = |id: Option<&String>, unknown: &mut Option<String>| {
        let id = id?;
        let found = named(id).filter(|it| it != handle);
        if found.is_none() {
            *unknown = Some(id.clone());
        }
        found
    };
    let chat = record.chat;
    let parent = spawn.and_then(|it| it.last().parent_id.as_ref());
    let parent = find(parent, &mut unknown.parent);
    let forked_from = chat.and_then(|it| it.forked_from.as_ref());
    let forked_from = find(forked_from, &mut unknown.forked_from);
    let moved_from = chat.and_then(|it| it.moved_from.as_ref());
    let moved_from = find(moved_from, &mut unknown.moved_from);
    let mut from_threads = Vec::new();
    for id in chat.map_or(&[][..], |it| &it.context_from) {
        match named(id).filter(|it| it != handle) {
            Some(it) => from_threads.push(it),
            None => unknown.from.push(id.clone()),
        }
    }

    let mut lines = Lines::default();
    let launches = spawn.map_or(&[][..], |it| &it.launches);
    let started_ms = match spawn {
        Some(spawn) => spawn.last().started_ms,
        None => chat
            .map(|it| it.started_ms)
            .or_else(|| record.spawn?.last().started_ms),
    };
    let depth = DEEPEST.saturating_sub(depth(record, table));
    let mut created = Created::new(handle.to_owned(), project.to_owned(), depth);
    describe(record, &mut created);
    created.parent = parent;
    created.forked_from = forked_from;
    created.from_threads = from_threads;
    let mut old_ids = record.ids.clone();
    old_ids.retain(|it| it != handle);
    created.old_ids = old_ids;
    let mut imported = imported(record);
    imported.started_ms = started_ms;
    imported.unknown = unknown;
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
        Conversation::Of(other) => {
            imported.conversation_of = Some(other.clone());
            None
        }
        Conversation::None => None,
    };
    let has_conversation = conversation.is_some();
    // It is filled in below.
    created.imported = Some(Box::new(imported));
    let mut facts = vec![Fact::ThreadCreated(Box::new(created))];
    facts.extend(conversation.map(|native_id| log(HarnessEvent::NativeBound { native_id })));
    facts.extend(moved_from.map(|thread| Fact::MovedFrom { thread }));
    lines.add(record.created_ms(), facts);

    let mut answers = Vec::new();
    let mut reports = 0;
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
            reports += 1;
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
    let is_chat = record.is_chat();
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
        reports,
        answers,
        has_conversation,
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

/// How many spawns are above it.
fn depth(record: &Record, table: &Table) -> u32 {
    let parent = |it: &Record| {
        let spawn = it.spawn.filter(|it| !it.is_primary)?;
        spawn.last().parent_id.clone()
    };
    let (mut depth, mut at) = (0, parent(record));
    while let Some(id) = at.filter(|_| depth < DEEPEST) {
        depth += 1;
        at = table.record(record.project, &id).and_then(parent);
    }
    depth
}

fn policy<'a>(record: &Record<'a>) -> Option<&'a Policy> {
    let of_spawn = record.spawn.and_then(|it| it.policy.as_ref());
    let of_chat = || record.chat.and_then(|it| it.policy.as_ref());
    let policy = of_spawn.and_then(PolicyRef::read);
    policy.or_else(|| of_chat().and_then(PolicyRef::read))
}

/// What lists and `spawn show` say of it.
fn describe(record: &Record, created: &mut Created) {
    let (chat, spawn) = (record.chat, record.spawn);
    let text = |of_spawn: fn(&Spawn) -> &Option<String>, of_chat: Option<&String>| {
        let of_spawn = spawn.and_then(|it| of_spawn(it).as_ref());
        // A person's chat may have changed since the record that Python has of its program.
        match record.is_chat() {
            true => of_chat.or(of_spawn).cloned(),
            false => of_spawn.or(of_chat).cloned(),
        }
    };
    created.project_shared = is_shared_project(record.project);
    let root = text(
        |it| &it.control_root,
        chat.and_then(|it| it.control_root.as_ref()),
    );
    let ran_in = text(
        |it| &it.execution_cwd,
        chat.and_then(|it| it.execution_cwd.as_ref()),
    );
    let task = text(|it| &it.task_cwd, chat.and_then(|it| it.task_cwd.as_ref()));
    // Python's `execution_cwd` of a chat says where its agent works, as `task_cwd` does. The CLI itself starts in the project.
    let cwd = spawn.and_then(|it| it.execution_cwd.clone());
    created.cwd = cwd
        .or_else(|| root.clone())
        .or_else(|| ran_in.clone())
        .map(Into::into);
    created.task_dir = task.or(ran_in).or_else(|| root.clone()).map(Into::into);
    created.project_root = root.map(Into::into);
    let agent = policy(record).and_then(Policy::agent).map(str::to_owned);
    created.agent = agent.or_else(|| text(|it| &it.agent, chat.and_then(|it| it.agent.as_ref())));
    created.harness = record.cli();
    created.model = text(|it| &it.model, chat.and_then(|it| it.model.as_ref()));
    created.work_dir_name = text(|it| &it.work, chat.and_then(|it| it.work.as_ref()));
    created.description = spawn.and_then(|it| it.label.clone());
}

fn imported(record: &Record) -> Imported {
    let (chat, spawn) = (record.chat, record.spawn);
    let history = chat.and_then(|it| it.history_id.clone());
    let account = chat.and_then(|it| it.account.clone());
    let skills = spawn.map(|it| &it.skills).filter(|it| !it.is_empty());
    let skills = skills.or(chat.map(|it| &it.skills));
    Imported {
        chat: chat.map(|it| it.id.clone()),
        spawn: spawn.map(|it| it.id.clone()),
        history_id: history.or_else(|| spawn?.history_id.clone()),
        hash: String::new(),
        lines: 0,
        started_ms: None,
        unknown: Unknown::default(),
        conversation_of: None,
        gone: None,
        account: account.or_else(|| spawn?.account.clone()),
        skills: skills.cloned().unwrap_or_default(),
        how_started: policy(record).map(how_started),
    }
}

fn how_started(policy: &Policy) -> HowStarted {
    HowStarted {
        agent: policy.agent().map(str::to_owned),
        without_agent: policy.agent_opt_out,
        requested_skills: policy.requested_skills.clone(),
        skills: policy.skills.clone(),
        requested_model: policy.model_selection_requested_token.clone(),
        model: policy.model_selection_canonical_id.clone(),
        harness_model: policy.model_selection_harness_model_id.clone(),
        effort: policy.execution_policy.effort.clone(),
        approval: policy.execution_policy.approval.clone(),
        sandbox: policy.execution_policy.sandbox.clone(),
        args: policy.extra_args.clone(),
        subagents: policy.subagents.clone(),
        may_spawn: policy.may_spawn(),
        chosen_by: policy.field_provenance.clone(),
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
