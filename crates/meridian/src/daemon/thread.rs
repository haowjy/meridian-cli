//! One thread on disk: its journal, which is its record, its answers, and its process's log.

use super::index::{Index, Summary};
use super::state::{
    Answer, Entry, Fact, MessageState, Outcome, Position, ProcessEnd, Prompt, RequestRecord, State,
};
use crate::platform::create_private;
use crate::transport::error;
use crate::wire::{Cursor, LogEvent, LogLine, Status, ThreadState, now_ms};
use meridian_engine::events::HarnessEvent;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tokio::sync::Notify;

pub struct Thread {
    pub number: u64,
    pub handle: String,
    directory: PathBuf,
    project: String,
    index: Rc<Index>,
    marked_open: bool,
    journal_length: u64,
    pub state: State,

    /// No worker is let in any more.
    pub given_up: bool,
    /// Wakes the task that serves the worker's connection. A new connection replaces it.
    pub connection: Option<Rc<Notify>>,
    pub changed: Rc<Notify>,
}

impl Thread {
    /// Not on disk until its first entry is.
    pub fn new(project_directory: &Path, project: &str, number: u64, index: Rc<Index>) -> Self {
        let handle = format!("p{number}");
        Self {
            number,
            directory: project_directory.join("threads").join(&handle),
            handle,
            project: project.to_owned(),
            index,
            marked_open: false,
            journal_length: 0,
            state: State::default(),
            given_up: false,
            connection: None,
            changed: Rc::default(),
        }
    }

    /// Read its journal, and index what it gained since `indexed`. `None` when the daemon was killed
    /// before it had accepted the spawn.
    pub fn load(mut self, indexed: u64) -> io::Result<Option<Self>> {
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
            let entry: Entry = serde_json::from_slice(line)?;
            if self.journal_length >= indexed {
                requests.extend(entry.request.clone());
            }
            self.journal_length += line.len() as u64;
            self.state.apply(entry);
        }
        self.summarize(&requests)?;
        Ok((whole > 0).then_some(self))
    }

    /// Read on where the last daemon stopped, with a running turn's text from its start.
    pub fn catch_up(&mut self) -> io::Result<()> {
        if let Some(turn) = &self.state.turn {
            let from = turn.started;
            let mut log = LogReader::open(&self.log_path(), from.offset)?;
            while log.offset < self.state.read.offset
                && let Some(line) = log.next()?
            {
                if let Ok(line) = serde_json::from_slice::<LogLine>(line)
                    && let LogEvent::Harness(event) = line.event
                    && matches!(
                        event,
                        HarnessEvent::Stream { .. }
                            | HarnessEvent::ToolStart { .. }
                            | HarnessEvent::ResponseCompleted { .. }
                    )
                {
                    self.state.see(event, line.ts_ms);
                }
            }
        }
        // Perhaps this daemon knows what stopped the last one.
        self.state.unreadable = false;
        self.read_log()
    }

    fn journal_path(&self) -> PathBuf {
        self.directory.join("journal.jsonl")
    }

    pub fn log_path(&self) -> PathBuf {
        self.process_file(self.state.proc_num, "log")
    }

    pub fn record_path(&self) -> PathBuf {
        self.process_file(self.state.proc_num, "pid")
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
        let mut numbers = self.state.proc_num + 1..;
        numbers.find(|it| !used(it)).expect("there is a next one")
    }

    pub fn is_connected_by(&self, connection: &Rc<Notify>) -> bool {
        let current = self.connection.as_ref();
        current.is_some_and(|current| Rc::ptr_eq(current, connection))
    }

    /// On disk first, then in effect.
    pub fn record(&mut self, facts: Vec<Fact>) -> io::Result<()> {
        self.append(None, None, facts)
    }

    /// The effect of a client's request, which its answer is kept with.
    pub fn record_request(
        &mut self,
        facts: Vec<Fact>,
        request: Option<RequestRecord>,
    ) -> io::Result<()> {
        self.append(None, request, facts)
    }

    fn append(
        &mut self,
        log: Option<Position>,
        request: Option<RequestRecord>,
        facts: Vec<Fact>,
    ) -> io::Result<()> {
        if !self.marked_open {
            self.index.mark_open(self.number, &self.project)?;
            self.marked_open = true;
        }
        if self.journal_length == 0 {
            fs::create_dir_all(self.directory.join("procs"))?;
            match create_private(&self.journal_path()) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                _ => {}
            }
        }
        let entry = Entry {
            ts_ms: now_ms(),
            log,
            request,
            facts,
        };
        self.journal_length = append_line(&self.journal_path(), &entry)?;
        let requests: Vec<_> = entry.request.clone().into_iter().collect();
        self.state.apply(entry);
        if let Err(error) = self.summarize(&requests) {
            // It stays marked as open there, so the next start reads it again.
            eprintln!("can't index {}: {error}", self.handle);
        }
        self.wake();
        Ok(())
    }

    /// Whoever waits for it, watches it or serves its worker looks at it again.
    pub fn wake(&self) {
        self.changed.notify_waiters();
        if let Some(connection) = &self.connection {
            connection.notify_one();
        }
    }

    fn summarize(&mut self, requests: &[RequestRecord]) -> io::Result<()> {
        let state = &self.state;
        let prompt = state.prompts.last();
        let status = prompt.map_or(Status::Failed, |prompt| state.status(prompt));
        let status = serde_json::json!(status);
        let (recipe, exit) = (state.recipe.as_ref(), state.exit.as_ref());
        let open = self.journal_length > 0 && state.is_open();
        self.index.update(
            &Summary {
                number: self.number,
                project: &self.project,
                parent: state.parent.as_deref(),
                status: status.as_str().unwrap_or_default(),
                harness: recipe.map(|it| it.harness.name()),
                model: recipe.and_then(|it| it.model.as_deref()),
                open,
                journal_offset: self.journal_length,
                created_ms: state.created_ms,
                updated_ms: state.updated_ms,
                exit_code: exit.and_then(|it| it.code),
                exit_signal: exit.and_then(|it| it.signal),
            },
            requests,
        )?;
        self.marked_open = open;
        Ok(())
    }

    /// Take in the whole lines the log has gained, and copy to the journal what it should keep.
    pub fn read_log(&mut self) -> io::Result<()> {
        if self.state.unreadable {
            return Ok(());
        }
        let mut log = match LogReader::open(&self.log_path(), self.state.read.offset) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            log => log?,
        };
        let before = self.state.read;
        while let Some(line) = log.next()? {
            let parsed = serde_json::from_slice::<LogLine>(line);
            let known = parsed.ok().filter(|line| {
                let unknown = matches!(line.event, LogEvent::Unknown(_));
                !(unknown && line.required)
            });
            let Some(line) = known else {
                self.state.unreadable = true;
                break;
            };
            let mut position = Position {
                line: line.line,
                offset: log.offset,
                taken: self.state.read.taken,
            };
            let mut event = match line.event {
                LogEvent::Harness(event) => event,
                event => {
                    if let LogEvent::CommandTaken { seq, .. } = event {
                        position.taken = position.taken.max(seq);
                    }
                    self.state.advance(position);
                    continue;
                }
            };
            if !line.required {
                self.state.advance(position);
                self.state.see(event, line.ts_ms);
                continue;
            }
            // The text goes to its own file, and the journal only names it.
            let ended = match &mut event {
                HarnessEvent::TurnCompleted { text } => Some((text, false)),
                HarnessEvent::TurnCancelled { text, .. } | HarnessEvent::TurnError { text, .. } => {
                    Some((text, true))
                }
                _ => None,
            };
            let mut facts = Vec::new();
            if let Some((text, unfinished)) = ended {
                let answer = self.save_answer(std::mem::take(text), unfinished)?;
                facts.extend(answer.map(Fact::Answer));
            }
            facts.push(Fact::Log { event });
            self.append(Some(position), None, facts)?;
        }
        // Whoever looks because of this looks at the log again, so not when nothing was new.
        if self.state.read != before || self.state.unreadable {
            self.changed.notify_waiters();
        }
        Ok(())
    }

    /// Whole on disk before the journal names it. After a crash in between it is written again.
    fn save_answer(&mut self, text: String, unfinished: bool) -> io::Result<Option<Answer>> {
        let Some(turn) = &self.state.turn else {
            return Ok(None);
        };
        let text = if text.is_empty() {
            &turn.said.text
        } else {
            &text
        };
        if text.is_empty() {
            return Ok(None);
        }
        let file = format!("{}-{}.md", self.state.proc_num, self.state.turns);
        write_whole(&self.directory.join("answers"), &file, text.as_bytes())?;
        Ok(Some(Answer {
            file,
            message_ids: self.state.carried(),
            unfinished,
            worked: self.state.worked || self.state.native_work,
        }))
    }

    /// Its CLI is proved gone and its log was read to the end.
    pub fn end_process(&mut self, end: ProcessEnd) -> io::Result<()> {
        let mut facts = Vec::new();
        if !end.unread {
            facts.extend(self.save_answer(String::new(), true)?.map(Fact::Answer));
        }
        facts.push(Fact::ProcessEnded(end));
        self.record(facts)
    }

    fn read_answer(&self, answer: &Answer) -> io::Result<String> {
        fs::read_to_string(self.directory.join("answers").join(&answer.file))
    }

    /// The answer to the latest request, then each later one that followed work, whole. Every other
    /// reply gets a line that says where it is.
    fn report(&self, prompt: &Prompt) -> io::Result<String> {
        let finished = prompt.answers.iter().filter(|answer| !answer.unfinished);
        let finished: Vec<_> = finished.collect();
        let main = finished.iter().rposition(|it| !it.message_ids.is_empty());
        let mut whole = Vec::new();
        let mut others = Vec::new();
        for (at, answer) in finished.into_iter().enumerate() {
            if main.is_none_or(|main| at == main || (at > main && answer.worked)) {
                whole.push(self.read_answer(answer)?);
            } else {
                let path = self.directory.join("answers").join(&answer.file);
                others.push(format!("(Another reply: {})", path.display()));
            }
        }
        let declined = prompt.declined.iter();
        others.extend(declined.map(|what| format!("(Permission declined: {what})")));
        let running = prompt.running.iter();
        others.extend(running.map(|spawn| format!("(Still running: {spawn})")));
        if !others.is_empty() {
            whole.push(others.join("\n"));
        }
        Ok(whole.join("\n\n"))
    }

    /// The text of a turn that hasn't finished, or never did.
    fn unfinished_text(&self, prompt: &Prompt) -> io::Result<String> {
        match (&self.state.turn, prompt.answers.last()) {
            (Some(turn), _) if prompt.outcome.is_none() => Ok(turn.said.text.clone()),
            (_, Some(answer)) if answer.unfinished => self.read_answer(answer),
            _ => Ok(String::new()),
        }
    }

    /// What to tell an agent whose last turn was cut off, before anything else.
    pub fn notice(&self, leftovers: &ProcessEnd) -> io::Result<Option<String>> {
        let mut parts = Vec::new();
        if let Some(prompt) = self.state.prompts.last() {
            let text = self.unfinished_text(prompt)?;
            let interrupted = prompt.messages.iter().any(|message| {
                matches!(
                    message.state,
                    MessageState::Failed(_) | MessageState::Unknown
                )
            });
            let cut_off = match prompt.outcome {
                Some((Outcome::Cancelled, _)) => true,
                Some((Outcome::Failed, _)) => interrupted,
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

    /// One prompt, the latest unless it is named, and `holding` the spawns it waits for.
    pub fn describe(&self, prompt: Option<&str>, holding: Vec<String>) -> io::Result<ThreadState> {
        let state = &self.state;
        let mut prompts = state.prompts.iter().rev();
        let found = prompts.find(|it| prompt.is_none_or(|id| it.id == id));
        let found = found.ok_or_else(|| {
            let problem = format!("{} has no prompt {}", self.handle, prompt.unwrap_or("yet"));
            error(io::ErrorKind::NotFound, problem)
        })?;
        let recipe = state.recipe.as_ref();
        let recipe = recipe.ok_or_else(|| error(io::ErrorKind::NotFound, "it never started"))?;
        let (ended, exit) = (state.ended.as_ref(), state.exit.as_ref());
        let settled = found.outcome.is_some();
        Ok(ThreadState {
            handle: self.handle.clone(),
            parent: state.parent.clone(),
            harness: recipe.harness,
            model: recipe.model.clone(),
            native_id: state.native_id.clone(),
            prompt: found.id.clone(),
            status: state.status(found),
            reason: found
                .outcome
                .as_ref()
                .and_then(|(_, reason)| reason.clone()),
            report: match settled {
                true => self.report(found)?,
                false => String::new(),
            },
            unfinished_text: self.unfinished_text(found)?,
            ended: ended.is_some(),
            exit_code: exit.and_then(|it| it.code),
            exit_signal: exit.and_then(|it| it.signal),
            permissions: state.permissions.clone(),
            waiting_for: if settled { Vec::new() } else { holding },
            undelivered: State::undelivered(found),
            leftovers: ended.map_or(Vec::new(), |it| it.leftovers.clone()),
            leftovers_may_be_incomplete: ended.is_some_and(|it| it.leftovers_may_be_incomplete),
            cursor: Cursor {
                proc_num: state.proc_num,
                line: state.read.line,
            },
        })
    }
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

/// Create the file whole, or leave an equal one.
pub fn write_whole(directory: &Path, name: &str, contents: &[u8]) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let temporary = directory.join(format!("{name}.tmp"));
    // One may be left from a daemon killed right here.
    let _ = fs::remove_file(&temporary);
    create_private(&temporary)?.write_all(contents)?;
    fs::rename(&temporary, directory.join(name))
}

/// Whole or not at all: half a line on a full disk is cut off again. Returns the file's new length.
fn append_line(path: &Path, value: &impl serde::Serialize) -> io::Result<u64> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    let mut file = OpenOptions::new().write(true).open(path)?;
    let end = file.seek(SeekFrom::End(0))?;
    file.write_all(&line).inspect_err(|_| {
        let _ = file.set_len(end);
    })?;
    Ok(end + line.len() as u64)
}
