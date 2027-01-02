//! One thread on disk: its journal, which is its record, its answers, and its process's log.

use super::briefing::place_notice;
use super::deliver::Owed;
use super::held::HeldMessage;
use super::index::{Found, ImportRow, Index, Summary};
use super::permissions::Attendance;
use super::room::{Rest, Room};
use super::state::{
    Answer, Assignment, Debt, Entry, Fact, MessageState, Outcome, Position, ProcessEnd,
    ProcessState, RequestRecord, State,
};
use crate::places::Places;
use crate::platform::create_private;
use crate::transport::{error, replace_private};
use crate::wire::{
    Awaited, Cursor, KeptOpen, LastMessage, LogEvent, LogLine, Permission, Status, TerminalInfo,
    ThreadState, now_ms, utc,
};
use meridian_engine::adapter::HarnessKind;
use meridian_engine::events::HarnessEvent;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// How long the daemon reads one log before everyone else gets a turn.
pub const PIECE: Duration = Duration::from_millis(2);

/// What to journal when the process with this number has been in a conversation.
pub type TakeVisit<'a> = dyn Fn(&Thread, u32, Visit) -> io::Result<Visited> + 'a;

/// A TUI is in a conversation.
pub struct Visit {
    pub native_id: String,
    /// The thread whose instructions it was opened with, unless they are this TUI's own.
    pub told_by: Option<String>,
    /// It is on the screen.
    pub shown: bool,
    pub goes_by: GoesBy,
    /// The person has just begun it. Another one may be an older one that nobody here knew, with work of its own.
    pub begins: bool,
}

/// The instructions of a conversation that a process is in.
#[derive(PartialEq, Eq)]
pub enum GoesBy {
    /// Nothing says it.
    Unsaid,
    /// Those with this name, which it was told.
    Told(String),
    /// Those of the process, and nobody else's.
    OfTheProcess,
    /// Those of the conversation before it on the screen, whose copy it is.
    OfTheOneBefore,
}

/// What follows from that.
#[derive(Default)]
pub struct Visited {
    /// The conversation's thread.
    pub handle: String,
    /// For the journal of the thread that the process belongs to.
    pub facts: Vec<Fact>,
}

/// What another machine said last of a spawn that it runs for this one. It is what was said, and settles nothing: it is
/// never journaled, and goes once the spawn is over here.
pub struct Said {
    pub at: Instant,
    pub state: Box<ThreadState>,
}

#[derive(PartialEq, Eq)]
struct Unjournaled {
    status: Status,
    is_waiting: bool,
    harness: Option<HarnessKind>,
    model: Option<String>,
}

pub struct Thread {
    pub handle: String,
    directory: PathBuf,
    /// Its project's.
    inputs: PathBuf,
    project: String,
    index: Rc<Index>,
    marked_open: bool,
    journal_length: u64,
    pub state: State,
    /// Its log is known to have more than was taken in.
    pub behind: bool,
    /// The last try to take that in failed.
    pub stuck: bool,
    /// How far a restarted daemon is with reading the running execution's text again, which only the log
    /// has. Until it has got to where the journal ends, the text is short.
    rereading: Option<u64>,
    /// Of one that another machine runs, while it does.
    pub said: Option<Said>,
    /// Nothing has come from that machine for so long that whoever waits is to be told.
    is_out_of_reach: bool,
    /// The permission requests of that spawn that were answered from here.
    answered_there: Vec<String>,
    /// As the index has it.
    indexed: Option<Unjournaled>,
    /// How many of its assignments the index has the reports of.
    indexed_reports: usize,

    /// The processes whose shims aren't let in any more.
    /// With why, when that isn't in the journal.
    pub given_up: BTreeMap<u32, Option<String>>,
    /// By process: wakes the task that serves its shim's connection. A new connection replaces it.
    pub connections: BTreeMap<u32, Rc<Notify>>,
    pub changed: Rc<Notify>,
    pub attendance: Attendance,
}

impl Thread {
    /// Not on disk until its first entry is.
    pub fn new(project_directory: &Path, project: &str, handle: String, index: Rc<Index>) -> Self {
        Self {
            directory: project_directory.join("threads").join(&handle),
            inputs: project_directory.join("inputs"),
            handle,
            project: project.to_owned(),
            index,
            marked_open: false,
            journal_length: 0,
            state: State::default(),
            behind: false,
            stuck: false,
            rereading: None,
            said: None,
            is_out_of_reach: false,
            answered_there: Vec::new(),
            indexed: None,
            indexed_reports: 0,
            given_up: BTreeMap::new(),
            connections: BTreeMap::new(),
            changed: Rc::default(),
            attendance: Attendance::default(),
        }
    }

    /// Read its journal, and index what it gained since the index last had it. `None` when the daemon was
    /// killed before it had accepted the spawn.
    pub fn load(mut self, indexed: Option<&Found>) -> io::Result<Option<Self>> {
        let path = self.journal_path();
        let journal = match fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            journal => journal?,
        };
        let newline = journal.iter().rposition(|byte| *byte == b'\n');
        let whole = newline.map_or(0, |at| at + 1);
        if whole < journal.len() {
            // A daemon was killed while it wrote this line, so before it acted on it.
            let file = OpenOptions::new().write(true).open(&path)?;
            file.set_len(whole as u64)?;
        }
        let mut requests = Vec::new();
        for line in journal[..whole].split_inclusive(|byte| *byte == b'\n') {
            let entry: Entry = serde_json::from_slice(line).map_err(|problem| {
                let (handle, path) = (&self.handle, path.display());
                let problem =
                    format!("{handle} can't be read, its journal is damaged: {path}: {problem}");
                error(io::ErrorKind::InvalidData, problem)
            })?;
            if self.journal_length >= indexed.map_or(0, |it| it.offset) {
                requests.extend(entry.request.clone());
            }
            self.journal_length += line.len() as u64;
            self.state.apply(entry);
        }
        // Looking at a thread writes nothing, unless the index has what another machine said to an earlier daemon. One
        // that is only marked as open was left so by a daemon that was killed before it wrote the line it was about to.
        self.marked_open = self.is_open();
        let is_indexed =
            |it: &Found| it.offset == self.journal_length && it.open == self.marked_open;
        let runs_there = self.state.process.remote().is_some() && self.state.is_alive();
        let is_indexed = indexed.is_some_and(is_indexed);
        if is_indexed {
            self.indexed_reports = self.ready_reports();
        }
        if (runs_there || !is_indexed)
            && let Err(error) = self.summarize(&requests)
        {
            // A thread that its reader can't find again is worse than an index that lags behind.
            if indexed.is_none() {
                return Err(error);
            }
            super::daemon_log!("can't index {}: {error}", self.handle);
        }
        let execution = self.state.process.execution.as_ref();
        self.rereading = execution.map(|execution| execution.started.offset);
        Ok((whole > 0).then_some(self))
    }

    fn is_open(&self) -> bool {
        self.journal_length > 0 && self.state.is_open()
    }

    /// Keep a large text that processes are started with, once however many start with it, by the hash that recipes name.
    pub fn keep_input(&self, name: &str, text: &str) -> io::Result<()> {
        let path = self.input_path(name);
        if !path.exists() {
            fs::create_dir_all(&self.inputs)?;
            replace_private(&path, text.as_bytes())?;
        }
        Ok(())
    }

    pub fn input_path(&self, hash: &str) -> PathBuf {
        self.inputs.join(hash)
    }

    pub fn inputs(&self) -> &Path {
        &self.inputs
    }

    fn journal_path(&self) -> PathBuf {
        self.directory.join("journal.jsonl")
    }

    fn log_path(&self) -> PathBuf {
        self.process_file(self.state.process.proc_num, "log")
    }

    pub fn process_file(&self, proc_num: u32, extension: &str) -> PathBuf {
        let name = format!("{proc_num}.{extension}");
        self.directory.join("procs").join(name)
    }

    /// Never one that a power loss left a file of.
    pub fn next_process(&self) -> u32 {
        let used = |number: &u32| {
            let exists = |extension| self.process_file(*number, extension).exists();
            exists("log") || exists("pid")
        };
        let mut numbers = self.state.process.proc_num + 1..;
        numbers.find(|it| !used(it)).expect("there is a next one")
    }

    pub fn is_connected_by(&self, proc_num: u32, connection: &Rc<Notify>) -> bool {
        let current = self.connections.get(&proc_num);
        current.is_some_and(|current| Rc::ptr_eq(current, connection))
    }

    /// On disk first, then in effect.
    pub fn record(&mut self, facts: Vec<Fact>) -> io::Result<()> {
        self.append(None, None, None, facts)
    }

    /// For its agent in a chat, which gets it with its person's next prompt.
    pub fn hold_place_notice(&mut self, places: &Places) -> io::Result<()> {
        let Some(text) = place_notice(places) else {
            return Ok(());
        };
        let notice = HeldMessage::notice(&self.state.held, text);
        self.record(vec![Fact::MessageHeld(notice)])
    }

    /// The conversation is known to go by these instructions.
    pub fn hold_instructions(&mut self, name: String) -> io::Result<()> {
        match self.state.instructions_held.as_ref() == Some(&name) {
            true => Ok(()),
            false => self.record(vec![Fact::InstructionsHeld { name }]),
        }
    }

    /// About a process that may not be the last one.
    pub fn record_of(&mut self, proc_num: u32, facts: Vec<Fact>) -> io::Result<()> {
        self.append(None, None, self.earlier(proc_num), facts)
    }

    /// The first prompt of a chat that is to open this conversation and isn't there yet. It stays with the conversation, as all that is
    /// said there does. A start that was cut off in between has held it already.
    pub fn hold_first(&mut self, from: String, text: String) -> io::Result<()> {
        let held = &self.state.held;
        if held
            .begins_with()
            .is_some_and(|it| it.from == from && it.text == text)
        {
            return Ok(());
        }
        let first = HeldMessage::first(held.next_id(), from, text);
        self.record(vec![Fact::MessageHeld(first)])
    }

    /// What follows from a conversation that a process is in. It may be nothing new.
    pub fn record_visit(&mut self, proc_num: u32, facts: Vec<Fact>) -> io::Result<()> {
        match facts.is_empty() {
            true => Ok(()),
            false => self.record_of(proc_num, facts),
        }
    }

    /// The number, unless it is the last process's, for which none is written.
    fn earlier(&self, proc_num: u32) -> Option<u32> {
        (proc_num != self.state.process.proc_num).then_some(proc_num)
    }

    /// This thread asked for something it may not have.
    pub fn refuse(&mut self, op: &str, target: Option<&str>, reason: &str) -> io::Result<()> {
        let refusal = self.state.refuse(op, target, reason);
        refusal.map_or(Ok(()), |fact| self.record(vec![fact]))
    }

    /// The effect of a client's request, which its answer is kept with.
    pub fn record_request(
        &mut self,
        facts: Vec<Fact>,
        request: Option<RequestRecord>,
    ) -> io::Result<()> {
        self.append(None, request, None, facts)
    }

    /// **Every fact is written here**, whatever it came from, and is in effect when this returns. It goes below whatever a later build has
    /// written that this one doesn't know: see [`Entry`].
    fn append(
        &mut self,
        log: Option<Position>,
        request: Option<RequestRecord>,
        process: Option<u32>,
        facts: Vec<Fact>,
    ) -> io::Result<()> {
        if !self.marked_open {
            self.index.mark_open(&self.handle, &self.project)?;
            self.marked_open = true;
        }
        if self.journal_length == 0 {
            fs::create_dir_all(&self.directory)?;
            create_private(&self.journal_path())?;
        }
        let starts = |it: &Fact| matches!(it, Fact::ProcessStarted { .. });
        if facts.iter().any(starts) {
            fs::create_dir_all(self.directory.join("procs"))?;
        }
        let entry = Entry {
            ts_ms: now_ms(),
            log,
            request,
            process,
            facts,
        };
        self.journal_length = append_line(&self.journal_path(), self.journal_length, &entry)?;
        let requests: Vec<_> = entry.request.clone().into_iter().collect();
        let changes_debts =
            |it: &Fact| matches!(it, Fact::ReportOwedTo { .. } | Fact::ReportNotOwedTo { .. });
        if entry.facts.iter().any(changes_debts) {
            self.indexed_reports = 0;
        }
        self.state.apply(entry);
        if let Err(error) = self.summarize(&requests) {
            // It stays marked as open there, so the next start reads it again. Until then `index_again` tries.
            super::daemon_log!("can't index {}: {error}", self.handle);
        }
        self.wake();
        Ok(())
    }

    /// Whatever that machine said before, and comes later, counts for nothing.
    pub fn hear(&mut self, mut state: Box<ThreadState>) {
        let is_old = |it: &Said| it.state.sequence > state.sequence;
        if self.state.process.ended.is_some() || self.said.as_ref().is_some_and(is_old) {
            return;
        }
        // That machine may have said it before it took the answer.
        let is_open = |it: &Permission| !self.answered_there.contains(&it.id);
        state.permissions.retain(is_open);
        let at = Instant::now();
        self.said = Some(Said { at, state });
        self.show_anew();
    }

    /// That machine has taken an answer to it. So nobody here is asked again, whatever of before that is still to come.
    pub fn close_permission(&mut self, id: String) {
        if let Some(said) = &mut self.said {
            said.state.permissions.retain(|it| it.id != id);
            self.show_anew();
        }
        self.answered_there.push(id);
    }

    /// Of its last process, on whichever machine that is.
    pub fn harness(&self) -> Option<HarnessKind> {
        let said = self.said.as_ref().and_then(|it| it.state.harness);
        match self.state.process.remote() {
            Some(remote) => said.or(remote.harness),
            None => self.state.harness,
        }
    }

    /// What lists show of it that its journal may not have.
    fn unjournaled(&self) -> Unjournaled {
        let said = self.said.as_ref().map(|it| &it.state);
        Unjournaled {
            status: self.status(self.state.assignments.last()),
            is_waiting: !self.permissions().is_empty(),
            harness: self.harness(),
            model: said
                .and_then(|it| it.model.clone())
                .or_else(|| self.state.model.clone()),
        }
    }

    /// After a change that isn't in its journal. Lists go by the index alone.
    pub fn show_anew(&mut self) {
        if self.indexed.as_ref() != Some(&self.unjournaled())
            && let Err(error) = self.summarize(&[])
        {
            super::daemon_log!("can't index {}: {error}", self.handle);
        }
        self.wake();
    }

    /// That machine may be another one from here on, set back to an older copy, and count from an earlier number.
    pub fn hear_anew(&mut self) {
        if let Some(said) = &mut self.said {
            said.state.sequence = None;
        }
    }

    pub fn is_out_of_reach(&self) -> bool {
        self.is_out_of_reach
    }

    pub fn set_out_of_reach(&mut self, is_it: bool) {
        if std::mem::replace(&mut self.is_out_of_reach, is_it) != is_it {
            self.wake();
        }
    }

    /// Whoever waits for it, watches it or serves its shim looks at it again.
    pub fn wake(&self) {
        self.changed.notify_waiters();
        self.connections.values().for_each(|it| it.notify_one());
    }

    /// How many of its reports are ready: all but that of the last assignment, while it is open or a spawn below it is
    /// still being cancelled with it.
    fn ready_reports(&self) -> usize {
        let is_open = self.state.open_assignment().is_some() || self.state.cancel.is_some();
        let assignments = self.state.assignments.len();
        assignments.saturating_sub(usize::from(is_open))
    }

    /// The reports of its latest assignment, and of those before it that the index may have otherwise, each with all who
    /// are owed it.
    pub fn reports_owed(&self) -> impl Iterator<Item = (Owed, Vec<String>)> {
        let assignments = &self.state.assignments;
        let last = assignments.len().saturating_sub(1);
        let from = self.indexed_reports.min(last);
        let ready = self.ready_reports();
        let assignments = assignments.iter().enumerate().skip(from);
        assignments.map(move |(at, assignment)| {
            let owed = Owed {
                debt: Debt {
                    spawn: self.handle.clone(),
                    assignment: assignment.id.clone(),
                },
                ready_ms: assignment.ended_ms.filter(|_| at < ready),
            };
            let recipients = State::owed_to(assignment).into_iter();
            (owed, recipients.map(str::to_owned).collect())
        })
    }

    /// The index doesn't know of a report of it, so that only the thread in memory says that somebody is owed it.
    pub fn is_unindexed(&self) -> bool {
        self.indexed_reports < self.ready_reports()
    }

    pub fn index_again(&mut self) -> io::Result<()> {
        self.summarize(&[])
    }

    fn summarize(&mut self, requests: &[RequestRecord]) -> io::Result<()> {
        let state = &self.state;
        let assignment = state.assignments.last();
        let unjournaled = self.unjournaled();
        let status = serde_json::json!(unjournaled.status);
        let recipe = state.process.recipe();
        let remote = state.process.remote();
        let started_for = assignment.and_then(Assignment::report_to);
        let open = self.is_open();
        let terminal = recipe.and_then(|it| it.terminal.as_ref());
        let debts = match self.is_unindexed() {
            true => self
                .reports_owed()
                .filter(|it| it.0.ready_ms.is_some())
                .collect(),
            false => Vec::new(),
        };
        let shows = state.is_chat().then(|| {
            let shown = state.running().map(|it| it.shown.as_ref());
            let shown = shown.map(|it| it.map_or(&self.handle, |it| &it.thread));
            shown.map(String::as_str).collect()
        });
        if let Err(error) = self.index.update(
            &Summary {
                handle: &self.handle,
                project: &self.project,
                project_shared: state.project_shared,
                parent: state.parent.as_deref(),
                forked_from: state.forked_from.as_deref(),
                from_threads: &state.from_threads,
                moved_from: state.moved_from.as_deref(),
                status: status.as_str().unwrap_or_default(),
                harness: unjournaled.harness.map(HarnessKind::name),
                agent: state.agent.as_deref(),
                model: unjournaled.model.as_deref(),
                work_dir_name: state.work_dir_name.as_deref(),
                description: state.description.as_deref(),
                project_root: state.project_root.as_deref(),
                task_dir: state.task_dir.as_deref(),
                cwd: state.cwd.as_deref(),
                open,
                alive: state.is_alive(),
                journal_offset: self.journal_length,
                created_ms: state.created_ms,
                updated_ms: state.updated_ms,
                started_ms: state.process.started_ms,
                ended_ms: state.process.ended_ms,
                idle_since_ms: state.idle.as_ref().map(|it| it.idle_since_ms),
                cache_deadline_ms: state.idle.as_ref().and_then(|it| it.cache_deadline_ms),
                native_id: state.native_id.as_deref(),
                native_store: state.native_store.as_deref(),
                waiting_permission: unjournaled.is_waiting,
                terminal_label: terminal.and_then(terminal_label),
                runs_on: remote.map(|it| it.asked.machine.as_str()),
                started_for: started_for.map(|it| it.machine.as_str()),
                start: started_for
                    .map(|it| &it.key)
                    .or(remote.map(|it| &it.asked.key))
                    .map(String::as_str),
                old_ids: &state.old_ids,
                imported: state.imported.as_ref().map(|it| ImportRow {
                    chat: it.chat.as_deref(),
                    spawn: it.spawn.as_deref(),
                    hash: &it.hash,
                    is_untouched: it.lines == state.lines,
                }),
                debts,
                shows,
            },
            requests,
        ) {
            // Keep request keys from the journal in memory so client retries don't double-deliver.
            self.index.remember_requests(requests);
            return Err(error);
        }
        self.marked_open = open;
        self.indexed_reports = self.ready_reports();
        self.indexed = Some(unjournaled);
        Ok(())
    }

    /// Take in whole lines that its running processes' logs have gained, and copy to the journal what it
    /// should keep. It stops after a while, and `behind` then says that there is more. `visit` says what
    /// follows from a TUI being in a conversation.
    pub fn read_logs(&mut self, visit: &TakeVisit) -> io::Result<()> {
        let (was_behind, was_stuck) = (self.behind, self.stuck);
        let has_log = |it: &&ProcessState| !it.is_tui() || it.has_server();
        let running = |thread: &Self| -> Vec<_> {
            let running = thread.state.running().filter(has_log);
            running.map(|it| (it.proc_num, it.read)).collect()
        };
        let before = running(self);
        let mut read = Ok(false);
        for (proc_num, _) in &before {
            read = match (read, self.read_piece(*proc_num, visit)) {
                (Ok(more), Ok(too)) => Ok(more || too),
                (Err(error), _) | (_, Err(error)) => Err(error),
            };
        }
        self.behind = *read.as_ref().unwrap_or(&true);
        self.stuck = read.is_err();
        // Whoever looks because of this looks at the log again, so not when nothing was new.
        let settled = was_behind && !self.behind || !was_stuck && self.stuck;
        if running(self) != before || settled {
            self.changed.notify_waiters();
        }
        read.map(drop)
    }

    /// Whether there is more.
    fn read_piece(&mut self, proc_num: u32, visit: &TakeVisit) -> io::Result<bool> {
        let begun = Instant::now();
        let Some(mut read) = self.state.running_process(proc_num).map(|it| it.read) else {
            return Ok(false);
        };
        let from = self.rereading.unwrap_or(read.offset);
        let mut log = match LogReader::open(&self.process_file(proc_num, "log"), from) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            log => log?,
        };
        while begun.elapsed() < PIECE {
            let Some(line) = log.next()? else {
                self.rereading = None;
                return Ok(false);
            };
            let line = log_for_state(line);
            if self.rereading.is_some() {
                self.rereading = Some(log.offset);
                if log.offset <= read.offset {
                    if let Ok(line) = line
                        && let LogEvent::Harness(event) = line.event
                        && !is_kept(&event)
                    {
                        self.state.see(event, line.ts_ms, line.ts_ms);
                    }
                    continue;
                }
                self.rereading = None;
            }
            read.offset = log.offset;
            let mut seen = None;
            let mut kept = Vec::new();
            // What can't be read is only passed over: these lines are another program's, perhaps of a later build.
            if let Ok(line) = line {
                read.line = line.line;
                match line.event {
                    LogEvent::Harness(HarnessEvent::SubagentHeld {
                        native_id,
                        works_for,
                    }) => {
                        let process = self.state.running_process(proc_num);
                        let held = process.and_then(|it| it.subagent(native_id, &works_for));
                        kept = held.map(Fact::ProcessHeld).into_iter().collect();
                    }
                    LogEvent::Harness(event) => match visit_of(event) {
                        SeenEvent::Visit(it) => kept = visit(self, proc_num, it)?.facts,
                        SeenEvent::Other(event) if is_kept(&event) => {
                            kept = self.kept_facts(event, line.ts_ms)?;
                        }
                        SeenEvent::Other(event) => seen = Some((event, line.ts_ms)),
                    },
                    LogEvent::ProxyReady { url } => kept = vec![Fact::ServerReady { url }],
                    LogEvent::ServerExited { error } => {
                        kept = vec![Fact::ServerEnded { error }];
                    }
                    LogEvent::CommandTaken { seq, .. } => read.taken = read.taken.max(seq),
                    LogEvent::ShimStarted { .. } => {}
                }
            }
            if !kept.is_empty() {
                let process = self.earlier(proc_num);
                self.append(Some(read), None, process, kept)?;
                continue;
            }
            self.state.with_process(proc_num, |state| {
                state.advance(read);
                if let Some((event, ts_ms)) = seen {
                    state.see(event, ts_ms, ts_ms);
                }
            });
        }
        Ok(true)
    }

    /// What the journal keeps of an event, whose text goes to its own file first and is only named there.
    fn kept_facts(&mut self, mut event: HarnessEvent, ts_ms: u64) -> io::Result<Vec<Fact>> {
        let ended = match &mut event {
            HarnessEvent::ExecutionCompleted { text } => Some((text, false)),
            HarnessEvent::ExecutionCancelled { text, .. }
            | HarnessEvent::ExecutionError { text, .. } => Some((text, true)),
            _ => None,
        };
        let mut facts = Vec::new();
        let ended = match ended {
            Some((text, is_unfinished)) => {
                let answer = self.save_answer(std::mem::take(text), is_unfinished)?;
                facts.extend(answer.map(Fact::Answer));
                Some(is_unfinished)
            }
            None => None,
        };
        let at_ms = Some(ts_ms);
        facts.push(Fact::Log { event, at_ms });
        if let Some(is_unfinished) = ended {
            facts.extend(self.state.idle_from(ts_ms, !is_unfinished));
        }
        Ok(facts)
    }

    /// Whole on disk before the journal names it. After a crash in between it is written again.
    fn save_answer(&mut self, text: String, unfinished: bool) -> io::Result<Option<Answer>> {
        let Some(execution) = &self.state.process.execution else {
            return Ok(None);
        };
        let text = if text.is_empty() {
            &execution.said.text
        } else {
            &text
        };
        if text.is_empty() {
            return Ok(None);
        }
        let file = format!(
            "{}-{}.md",
            self.state.process.proc_num, self.state.process.executions
        );
        let answers = self.directory.join("answers");
        fs::create_dir_all(&answers)?;
        replace_private(&answers.join(&file), text.as_bytes())?;
        Ok(Some(Answer {
            file,
            message_ids: self.state.carried(),
            unfinished,
            worked: self.state.process.worked || self.state.process.background,
        }))
    }

    /// Its CLI is proved gone and its log was read to the end.
    pub fn end_process(&mut self, proc_num: u32, end: ProcessEnd) -> io::Result<()> {
        let mut facts = Vec::new();
        facts.extend(self.save_answer(String::new(), true)?.map(Fact::Answer));
        facts.extend(self.state.idle_from(now_ms(), false));
        facts.push(Fact::ProcessEnded(end));
        self.record_of(proc_num, facts)
    }

    /// How it went on the machine that ran it, whole on disk before the line that names it. That line is all of its
    /// end.
    pub fn end_reported(&mut self, state: &ThreadState) -> io::Result<()> {
        let file = format!("{}-there.json", self.state.process.proc_num);
        self.keep_state(&file, state)?;
        let outcome = match state.status {
            Status::Ok => Outcome::Ok,
            Status::Cancelled => Outcome::Cancelled,
            _ => Outcome::Failed,
        };
        let reported = Fact::ReportedThere {
            file,
            harness: state.harness,
            model: state.model.clone(),
        };
        let end = ProcessEnd {
            cancelled: outcome == Outcome::Cancelled,
            ..ProcessEnd::default()
        };
        let mut facts = Vec::new();
        let remote = self.state.process.remote();
        if remote.is_some_and(|it| it.handle.is_none()) {
            // The answer to its start was lost.
            facts.push(Fact::AcceptedThere {
                handle: state.handle.clone(),
                warnings: Vec::new(),
            });
        }
        facts.push(reported);
        self.end_remote(facts, end, outcome, state.reason.clone(), None)
    }

    /// The process and its assignment, which end together: the machine that ran it reports only once.
    pub fn end_remote(
        &mut self,
        mut facts: Vec<Fact>,
        end: ProcessEnd,
        outcome: Outcome,
        reason: Option<String>,
        request: Option<RequestRecord>,
    ) -> io::Result<()> {
        facts.push(Fact::ProcessEnded(end));
        facts.push(Fact::AssignmentEnded {
            outcome,
            reason,
            running: Vec::new(),
        });
        self.said = None;
        self.answered_there.clear();
        self.record_request(facts, request)
    }

    fn keep_state(&self, file: &str, state: &ThreadState) -> io::Result<()> {
        let answers = self.directory.join("answers");
        fs::create_dir_all(&answers)?;
        replace_private(&answers.join(file), &serde_json::to_vec(state)?)
    }

    fn kept_state(&self, file: &str) -> io::Result<Box<ThreadState>> {
        let path = self.directory.join("answers").join(file);
        let read = || Ok(serde_json::from_slice(&fs::read(&path)?)?);
        let read: io::Result<_> = read();
        read.map_err(|it| error(it.kind(), format!("{}: {it}", path.display())))
    }

    /// The assignment that another machine asked for, once this machine's owner goes on with the thread: as it stood
    /// before that. Nothing that the thread has done since is that machine's to hear.
    pub fn left_behind(&self, assignment: &str) -> io::Result<Option<Box<ThreadState>>> {
        let it = self.assignment(assignment)?;
        if it.report_to().is_none() || it.proc_num == self.state.process.proc_num {
            return Ok(None);
        }
        self.kept_state(&left_behind_in(it)).map(Some)
    }

    /// Before the line that starts another process.
    pub fn leave_behind(&self, state: &ThreadState) -> io::Result<()> {
        self.keep_state(&left_behind_in(self.assignment(&state.assignment)?), state)
    }

    /// What the machine that ran it said of it at the end.
    pub fn reported(&self) -> io::Result<Option<Box<ThreadState>>> {
        let remote = self.state.process.remote();
        let file = remote.and_then(|it| it.report.as_ref());
        file.map(|it| self.kept_state(it)).transpose()
    }

    fn answer_path(&self, answer: &Answer) -> PathBuf {
        self.directory.join("answers").join(&answer.file)
    }

    fn read_answer(&self, answer: &Answer, room: &mut Room) -> io::Result<String> {
        let path = self.answer_path(answer);
        let text = fs::read_to_string(&path);
        let text = text.map_err(|it| error(it.kind(), format!("{}: {it}", path.display())))?;
        Ok(room.fit(&text, &path))
    }

    /// The answer to the latest request, then each later one that followed work, whole. Every other
    /// reply gets a line that says where it is, or comes last if that line would be of no use.
    fn report(&self, assignment: &Assignment, room: &mut Room) -> io::Result<String> {
        let finished = assignment
            .answers
            .iter()
            .filter(|answer| !answer.unfinished);
        let finished: Vec<_> = finished.collect();
        let main = finished.iter().rposition(|it| !it.message_ids.is_empty());
        let mut whole = Vec::new();
        let mut others = Vec::new();
        let mut last = Vec::new();
        for (at, answer) in finished.into_iter().enumerate() {
            if main.is_none_or(|main| at == main || (at > main && answer.worked)) {
                whole.push(self.read_answer(answer, room)?);
            } else {
                let place = match room.rest() {
                    Rest::InFiles => self.answer_path(answer).display().to_string(),
                    Rest::Nowhere => {
                        last.push(answer);
                        continue;
                    }
                };
                others.push(format!("(Another reply: {place})"));
            }
        }
        others.extend(assignment.refusals.iter().map(|it| format!("({it})")));
        let running = assignment.running.iter();
        others.extend(running.map(|spawn| format!("(Still running: {spawn})")));
        if !others.is_empty() {
            whole.push(others.join("\n"));
        }
        for answer in last {
            let text = self.read_answer(answer, room)?;
            whole.push(format!("(Another reply:)\n{text}"));
        }
        Ok(whole.join("\n\n"))
    }

    /// The text of an execution that hasn't finished, or never did.
    fn unfinished_text(&self, assignment: &Assignment, room: &mut Room) -> io::Result<String> {
        match (&self.state.process.execution, assignment.answers.last()) {
            (Some(execution), _) if assignment.outcome.is_none() => {
                Ok(room.fit(&execution.said.text, &self.log_path()))
            }
            (_, Some(answer)) if answer.unfinished => self.read_answer(answer, room),
            _ => Ok(String::new()),
        }
    }

    /// What to tell an agent whose last execution was cut off, before anything else.
    pub fn notice(&self, leftovers: &ProcessEnd) -> io::Result<Option<String>> {
        let mut parts = Vec::new();
        if let Some(assignment) = self.state.assignments.last() {
            let room = &mut Room::new(Room::NOTICE, Rest::InFiles);
            let text = self.unfinished_text(assignment, room)?;
            let cut_short = assignment.messages.iter().any(|message| {
                matches!(
                    message.state,
                    MessageState::Failed(_) | MessageState::Unknown
                )
            });
            let cut_off = match assignment.outcome {
                Some((Outcome::Cancelled, _)) => true,
                Some((Outcome::Failed, _)) => cut_short,
                _ => false,
            };
            if cut_off {
                parts.push("Your last turn was cut off before it finished.".to_owned());
            }
            if !text.is_empty() {
                parts.push(format!("You had written this much of it:\n\n{text}"));
            }
        }
        if !leftovers.leftovers.is_empty() {
            let mut part =
                "Commands you had started still run and may still change files. Look before you edit:"
                    .to_owned();
            for process in &leftovers.leftovers {
                part += &format!("\n- {} (PID {})", process.name, process.pid);
            }
            if leftovers.leftovers_may_be_incomplete {
                part += "\nThere may be others.";
            }
            parts.push(part);
        } else if leftovers.leftovers_may_be_incomplete && !parts.is_empty() {
            parts.push("Commands you had started may still run.".to_owned());
        }
        let text = format!("[Meridian] {}", parts.join("\n\n"));
        Ok((!parts.is_empty()).then_some(text))
    }

    pub fn assignment(&self, id: &str) -> io::Result<&Assignment> {
        let mut assignments = self.state.assignments.iter();
        let found = assignments.find(|it| it.id == id);
        found.ok_or_else(|| {
            let problem = match self.state.is_chat() {
                true => format!(
                    "{} is a person's chat, which reports to nobody",
                    self.handle
                ),
                false => format!("{} has no assignment {id}", self.handle),
            };
            error(io::ErrorKind::NotFound, problem)
        })
    }

    /// With the latest assignment, which a chat lacks and a spawn that was over when it got here. Of a spawn on another machine that is what that one said,
    /// but whether it is over or being cancelled is known here first.
    pub fn status(&self, latest: Option<&Assignment>) -> Status {
        let own = match latest {
            Some(assignment) => self.state.status(assignment),
            None => self.state.status_of_process().0,
        };
        let is_known = |it: Status| it.is_over() || it == Status::Cancelling;
        let said = self.said.as_ref().map(|it| it.state.status);
        said.filter(|it| !is_known(own) && !it.is_over())
            .unwrap_or(own)
    }

    /// What it asks for now, on whichever machine it runs. Nobody is to answer one that is being cancelled.
    pub fn permissions(&self) -> &[Permission] {
        let process = &self.state.process;
        match &self.said {
            _ if process.cancelling => &[],
            Some(said) => &said.state.permissions,
            None => &process.permissions,
        }
    }

    pub fn cursor(&self) -> Cursor {
        Cursor {
            proc_num: self.state.process.proc_num,
            line: self.state.process.read.line,
        }
    }

    /// One assignment, by default the latest. `holds` are the reports that keep it open.
    pub fn describe(
        &self,
        assignment: Option<&str>,
        holds: &[Debt],
        rest: Rest,
    ) -> io::Result<ThreadState> {
        let state = &self.state;
        let found = match assignment {
            Some(id) => Some(self.assignment(id)?),
            None => state.assignments.last(),
        };
        if state.process.runs.is_none() && state.process.ended.is_none() {
            return Err(error(io::ErrorKind::NotFound, "it never started"));
        }
        let (ended, exit) = (state.process.ended.as_ref(), state.process.exit.as_ref());
        let settled = found.is_some_and(|it| it.outcome.is_some());
        let mut room = Room::new(Room::REPLY, rest);
        let reason = match found {
            Some(found) => found.outcome.as_ref().and_then(|(_, it)| it.clone()),
            None => state.status_of_process().1,
        };
        let reason = reason.map(|reason| room.fit(&reason, &self.journal_path()));
        let report = match found {
            Some(found) if settled => self.report(found, &mut room)?,
            _ => String::new(),
        };
        let unfinished_text = match found {
            Some(found) => self.unfinished_text(found, &mut room)?,
            None => String::new(),
        };
        let mut permissions = match settled {
            true => Vec::new(),
            false => self.permissions().to_vec(),
        };
        for permission in &mut permissions {
            room.fit_value(&mut permission.detail, &self.log_path());
            let shown = permission.summary.take();
            permission.summary = shown.map(|it| room.fit(&it, &self.log_path()));
        }
        let mut refusals = found.map_or(Vec::new(), |it| it.refusals.clone());
        for refusal in &mut refusals {
            room.fit_value(&mut refusal.detail, &self.log_path());
            refusal.why = (refusal.why.take()).map(|why| room.fit(&why, &self.journal_path()));
        }
        // Of what another machine was given, only that one can say this.
        let mut undelivered = match state.process.remote() {
            Some(_) => Vec::new(),
            None => found.map_or(Vec::new(), State::undelivered),
        };
        for message in &mut undelivered {
            message.text = room.fit(&message.text, &self.journal_path());
        }
        // They are no part of an earlier assignment.
        let is_last = found.map(|it| &it.id) == state.assignments.last().map(|it| &it.id);
        let on_their_way = state.held.in_offers(&state.offers);
        let held = state.held.listed().chain(on_their_way);
        let held = held.filter(|_| is_last);
        let mut held: Vec<_> = held.map(HeldMessage::state).collect();
        for message in &mut held {
            message.text = room.fit(&message.text, &self.journal_path());
        }
        Ok(ThreadState {
            handle: self.handle.clone(),
            machine: None,
            parent: state.parent.clone(),
            harness: self.harness(),
            model: state.model.clone(),
            native_id: state.conversation().cloned(),
            native_store: state.native_store.clone(),
            cannot_continue: match (ended, state.process.remote()) {
                (Some(_), None) => state.recipe_to_go_on().err().map(|it| it.to_string()),
                _ => None,
            },
            assignment: found.map_or(String::new(), |it| it.id.clone()),
            status: self.status(found),
            reason,
            report,
            unfinished_text,
            ended: ended.is_some(),
            exit_code: exit.and_then(|it| it.code),
            exit_signal: exit.and_then(|it| it.signal),
            permissions,
            refusals,
            waiting_for: if settled {
                Vec::new()
            } else {
                Debt::spawns(holds)
            },
            kept_open: found
                .filter(|it| it.outcome.is_none())
                .and_then(|it| it.rearm.as_ref())
                .map(|it| KeptOpen {
                    reason: it.reason.clone(),
                    asked_after_seconds: it.idle_seconds,
                }),
            last_message: found
                .and_then(|it| it.messages.iter().rfind(|it| it.is_from_someone()))
                .map(|it| LastMessage {
                    from: it.from.clone(),
                    at: utc(it.taken_ms),
                }),
            undelivered,
            held,
            may_not_have_arrived: false,
            uncertain_reports: state.receipts.uncertain().map(Awaited::from).collect(),
            chat_reports: None,
            leftovers: ended.map_or(Vec::new(), |it| it.leftovers.clone()),
            leftovers_may_be_incomplete: ended.is_some_and(|it| it.leftovers_may_be_incomplete),
            cursor: self.cursor(),
            sequence: None,
            moved_to: None,
            conflicted_with: Vec::new(),
            forked_from: state.forked_from.clone(),
            from_threads: state.from_threads.clone(),
            moved_from: state.moved_from.clone(),
            agent: state.agent.clone(),
            // `Daemon::describe` puts its name there.
            work: state.work_dir_name.clone(),
            description: state.description.clone(),
            project: self.project.clone(),
            project_shared: state.project_shared,
            project_root: state.project_root.clone(),
            task_dir: state.task_dir.clone(),
            cwd: state.cwd.clone(),
            runs_on: None,
            may_spawn: None,
            subagents: None,
        })
    }
}

/// In `answers/`.
fn left_behind_in(assignment: &Assignment) -> String {
    format!("{}-over.json", assignment.proc_num)
}

/// What a person knows the terminal by. A plain one has no name.
fn terminal_label(terminal: &TerminalInfo) -> Option<&str> {
    match terminal {
        TerminalInfo::Plain => None,
        TerminalInfo::Herdr { id, name } => Some(name.as_ref().unwrap_or(id)),
    }
}

enum SeenEvent {
    Visit(Visit),
    Other(HarnessEvent),
}

/// Of an event that tells where a process is, or what a conversation there goes by.
fn visit_of(event: HarnessEvent) -> SeenEvent {
    let (native_id, told_by, shown, goes_by, begins) = match event {
        HarnessEvent::ConversationHeld {
            native_id,
            told_by,
            begins,
        } => (native_id, told_by, false, GoesBy::Unsaid, begins),
        HarnessEvent::ConversationShown {
            native_id,
            told_by,
            begins,
        } => (native_id, told_by, true, GoesBy::Unsaid, begins),
        HarnessEvent::InstructionsHeld {
            native_id,
            name,
            told_by,
        } => (native_id, told_by, false, GoesBy::Told(name), false),
        other => return SeenEvent::Other(other),
    };
    SeenEvent::Visit(Visit {
        native_id,
        told_by,
        shown,
        goes_by,
        begins,
    })
}

/// Whether the journal keeps it. The others only show how an execution goes, and a restarted daemon reads
/// those of the running one again.
fn is_kept(event: &HarnessEvent) -> bool {
    !matches!(
        event,
        HarnessEvent::Phase { .. }
            | HarnessEvent::Stream { .. }
            | HarnessEvent::ToolStart { .. }
            | HarnessEvent::ToolEnd { .. }
            | HarnessEvent::ResponseCompleted { .. }
            | HarnessEvent::UnknownMessage { .. }
            | HarnessEvent::Unknown
    )
}

fn log_for_state(line: &[u8]) -> serde_json::Result<LogLine> {
    use serde::de::{
        DeserializeSeed, IgnoredAny, IntoDeserializer, MapAccess, Visitor,
        value::MapAccessDeserializer,
    };
    use serde::{Deserialize, Deserializer};

    #[derive(Deserialize)]
    struct StateLine {
        line: u64,
        ts_ms: u64,
        #[serde(deserialize_with = "event")]
        event: LogEvent,
    }

    // Skip feed-only fields before the internally tagged enum buffers the map. This works
    // even when the log puts a payload before its type, without a second pass or a second enum.
    struct WithoutToolPayload<M>(M);
    impl<'de, M: MapAccess<'de>> MapAccess<'de> for WithoutToolPayload<M> {
        type Error = M::Error;

        fn next_key_seed<K: DeserializeSeed<'de>>(
            &mut self,
            key: K,
        ) -> Result<Option<K::Value>, M::Error> {
            while let Some(name) = self.0.next_key::<std::borrow::Cow<'de, str>>()? {
                if matches!(name.as_ref(), "input" | "result") {
                    self.0.next_value::<IgnoredAny>()?;
                } else {
                    return key.deserialize(name.into_deserializer()).map(Some);
                }
            }
            Ok(None)
        }

        fn next_value_seed<V: DeserializeSeed<'de>>(
            &mut self,
            value: V,
        ) -> Result<V::Value, M::Error> {
            self.0.next_value_seed(value)
        }
    }

    fn event<'de, D: Deserializer<'de>>(reader: D) -> Result<LogEvent, D::Error> {
        struct StateEvent;
        impl<'de> Visitor<'de> for StateEvent {
            type Value = LogEvent;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an event object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<LogEvent, M::Error> {
                LogEvent::deserialize(MapAccessDeserializer::new(WithoutToolPayload(map)))
            }
        }
        reader.deserialize_map(StateEvent)
    }

    let StateLine { line, ts_ms, event } = serde_json::from_slice(line)?;
    Ok(LogLine { line, ts_ms, event })
}

/// The whole lines of a log, from a byte on. The last may be half written, and is then left alone.
pub struct LogReader {
    log: BufReader<File>,
    line: Vec<u8>,
    pub offset: u64,
}

impl LogReader {
    pub fn open(path: &Path, offset: u64) -> io::Result<Self> {
        let mut log = File::open(path)?;
        log.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            log: BufReader::new(log),
            line: Vec::new(),
            offset,
        })
    }

    pub fn next(&mut self) -> io::Result<Option<&[u8]>> {
        if self.line.ends_with(b"\n") {
            self.line.clear();
        }
        self.log.read_until(b'\n', &mut self.line)?;
        if !self.line.ends_with(b"\n") {
            return Ok(None);
        }
        self.offset += self.line.len() as u64;
        Ok(Some(&self.line))
    }
}

/// `length` is that of the lines before it. Anything after them is what a failed write left, which the
/// next line replaces and a restarted daemon cuts off. Returns the new length.
fn append_line(path: &Path, length: u64, value: &impl serde::Serialize) -> io::Result<u64> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    let mut file = OpenOptions::new().write(true).open(path)?;
    if file.seek(SeekFrom::End(0))? > length {
        file.set_len(length)?;
        file.seek(SeekFrom::Start(length))?;
    }
    file.write_all(&line)?;
    Ok(length + line.len() as u64)
}
