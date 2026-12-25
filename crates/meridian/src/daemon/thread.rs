//! One thread: its journal, which is its record, and what its process's log says beyond that.

use crate::platform::create_private;
use crate::wire::{CommandKind, LogEvent, LogLine, Status, ThreadState, WorkerCommand, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tokio::sync::Notify;

/// What the daemon itself decides, as opposed to what it learns from a log.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Fact {
    #[serde(rename = "thread.created")]
    ThreadCreated { handle: String },
    #[serde(rename = "attempt.started")]
    AttemptStarted {
        proc_num: u32,
        attempt_id: String,
        prompt: String,
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
    },
    /// From here on a CLI may be running.
    #[serde(rename = "cli.authorized")]
    CliAuthorized,
    #[serde(rename = "attempt.ended")]
    AttemptEnded {
        error: Option<String>,
        /// Its log has more, for a newer Meridian to read.
        unread: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum JournalEvent {
    Decided(Fact),
    /// Copied from this line of the process's log.
    Logged {
        line: u64,
        event: LogEvent,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct JournalLine {
    ts_ms: u64,
    #[serde(flatten)]
    event: JournalEvent,
}

/// What the process's log says, as far as it was read.
#[derive(Debug, Default)]
pub struct LogView {
    pub begun: bool,
    pub unreadable: bool,
    taken: HashSet<u64>,
    native_id: Option<String>,
    /// The turn that runs, and whether it is the prompt's: a CLI may start one by itself.
    turn: Option<bool>,
    text: String,
    outcome: Option<(Status, Option<String>)>,
    exit_code: Option<i32>,
}

#[derive(Default)]
pub struct Thread {
    directory: PathBuf,
    pub handle: String,
    pub proc_num: u32,
    pub attempt_id: String,
    prompt: String,
    pub authorized: bool,
    pub ended: bool,
    ending_error: Option<String>,
    pub log: LogView,
    /// How far into the log `log` goes, and the last line of it the journal has.
    log_offset: u64,
    journaled_line: u64,

    /// No worker is let in any more.
    pub given_up: bool,
    /// Wakes the task that serves the worker's connection. A new connection replaces it.
    pub connection: Option<Rc<Notify>>,
    pub disconnected: Rc<Notify>,
    pub changed: Rc<Notify>,
}

const START: u64 = 1;
const PROMPT: u64 = 2;
const CLOSE: u64 = 3;

impl Thread {
    pub fn create(directory: PathBuf, handle: String, attempt: Fact) -> io::Result<Self> {
        fs::create_dir_all(directory.join("procs"))?;
        create_private(&directory.join("journal.jsonl"))?;
        let mut thread = Self {
            directory,
            handle: handle.clone(),
            ..Self::default()
        };
        thread.record(Fact::ThreadCreated { handle })?;
        thread.record(attempt)?;
        Ok(thread)
    }

    /// `None` when the daemon was killed before it had accepted the spawn.
    pub fn load(directory: PathBuf, handle: String) -> io::Result<Option<Self>> {
        let path = directory.join("journal.jsonl");
        let mut journal = match fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            journal => journal?,
        };
        let newline = journal.iter().rposition(|byte| *byte == b'\n');
        let whole = newline.map_or(0, |at| at + 1);
        if whole < journal.len() {
            // A daemon was killed while it wrote this line, so before it acted on it.
            OpenOptions::new()
                .write(true)
                .open(&path)?
                .set_len(whole as u64)?;
            journal.truncate(whole);
        }
        let mut thread = Self {
            directory,
            handle,
            ..Self::default()
        };
        let mut unread = false;
        for line in journal.split_inclusive(|byte| *byte == b'\n') {
            let line: JournalLine = serde_json::from_slice(line)?;
            unread |= matches!(
                line.event,
                JournalEvent::Decided(Fact::AttemptEnded { unread: true, .. })
            );
            thread.apply(line.event);
        }
        if !thread.ended || unread || thread.log.turn.is_some() {
            // The journal lacks the commands taken and the text of a turn that has no end.
            thread.log = LogView::default();
            thread.read_log()?;
        }
        Ok((thread.proc_num > 0).then_some(thread))
    }

    pub fn log_path(&self) -> PathBuf {
        self.process_file("log")
    }

    pub fn record_path(&self) -> PathBuf {
        self.process_file("pid")
    }

    fn process_file(&self, extension: &str) -> PathBuf {
        let name = format!("{}.{extension}", self.proc_num);
        self.directory.join("procs").join(name)
    }

    pub fn is_connected_by(&self, connection: &Rc<Notify>) -> bool {
        let current = self.connection.as_ref();
        current.is_some_and(|current| Rc::ptr_eq(current, connection))
    }

    /// On disk first, then in effect.
    pub fn record(&mut self, fact: Fact) -> io::Result<()> {
        self.journal(JournalEvent::Decided(fact))
    }

    fn journal(&mut self, event: JournalEvent) -> io::Result<()> {
        let line = JournalLine {
            ts_ms: now_ms(),
            event,
        };
        append_line(&self.directory.join("journal.jsonl"), &line)?;
        self.apply(line.event);
        self.changed.notify_waiters();
        Ok(())
    }

    fn apply(&mut self, event: JournalEvent) {
        match event {
            JournalEvent::Decided(Fact::ThreadCreated { .. }) => {}
            JournalEvent::Decided(Fact::AttemptStarted {
                proc_num,
                attempt_id,
                prompt,
                ..
            }) => {
                self.proc_num = proc_num;
                self.attempt_id = attempt_id;
                self.prompt = prompt;
            }
            JournalEvent::Decided(Fact::CliAuthorized) => self.authorized = true,
            JournalEvent::Decided(Fact::AttemptEnded { error, unread }) => {
                self.ended = true;
                self.ending_error = error;
                self.log.unreadable = unread;
            }
            JournalEvent::Logged { line, event } => {
                self.journaled_line = line;
                self.see(event);
            }
        }
    }

    /// Take in the whole lines the log has gained, and copy to the journal what it should keep.
    pub fn read_log(&mut self) -> io::Result<()> {
        let mut log = match File::open(self.log_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            log => log?,
        };
        log.seek(SeekFrom::Start(self.log_offset))?;
        let mut log = BufReader::new(log);
        let mut bytes = Vec::new();
        while !self.log.unreadable && log.read_until(b'\n', &mut bytes)? > 0 {
            if !bytes.ends_with(b"\n") {
                break;
            }
            match serde_json::from_slice::<LogLine>(&bytes) {
                Ok(LogLine {
                    required: false,
                    event: LogEvent::Unknown,
                    ..
                }) => {}
                Err(_)
                | Ok(LogLine {
                    event: LogEvent::Unknown,
                    ..
                }) => {
                    self.log.unreadable = true;
                    break;
                }
                Ok(LogLine { line, event, .. }) => {
                    let keep = matches!(
                        event,
                        LogEvent::NativeBound { .. }
                            | LogEvent::TurnStarted { .. }
                            | LogEvent::TurnCompleted { .. }
                            | LogEvent::TurnCancelled
                            | LogEvent::TurnError { .. }
                            | LogEvent::HarnessExited { .. }
                    );
                    if keep && line > self.journaled_line {
                        self.journal(JournalEvent::Logged { line, event })?;
                    } else {
                        self.see(event);
                    }
                }
            }
            self.log_offset += bytes.len() as u64;
            bytes.clear();
        }
        self.changed.notify_waiters();
        Ok(())
    }

    fn see(&mut self, event: LogEvent) {
        let prompt = self.command_id(PROMPT);
        let log = &mut self.log;
        // A CLI that didn't start fails its prompt without a turn.
        let mut end_turn = |status, error| {
            if log.turn.take().unwrap_or(log.outcome.is_none()) {
                log.outcome = Some((status, error));
            }
        };
        match event {
            LogEvent::WorkerStarted { .. } => log.begun = true,
            LogEvent::CommandTaken { seq, .. } => drop(log.taken.insert(seq)),
            LogEvent::NativeBound { native_id } => log.native_id = Some(native_id),
            LogEvent::TurnStarted { message_ids } => {
                log.turn = Some(message_ids.contains(&prompt));
                log.text.clear();
            }
            LogEvent::Stream { text } => log.text += &text,
            LogEvent::TurnCompleted { text } => {
                end_turn(Status::Ok, None);
                log.text = text;
            }
            LogEvent::TurnCancelled => end_turn(Status::Cancelled, None),
            LogEvent::TurnError { reason } => end_turn(Status::Failed, Some(reason)),
            LogEvent::HarnessExited { code, .. } => log.exit_code = code,
            LogEvent::Unknown => {}
        }
    }

    fn command_id(&self, seq: u64) -> String {
        format!("{}.{seq}", self.attempt_id)
    }

    /// The first command after `sent` that the log doesn't show as taken. They follow from the
    /// journal and the log alone, so a restarted daemon sends the same ones.
    pub fn next_command(&self, sent: u64) -> Option<WorkerCommand> {
        let last = if self.log.outcome.is_some() {
            CLOSE
        } else {
            PROMPT
        };
        let seq = (sent + 1..=last).find(|seq| !self.log.taken.contains(seq))?;
        let kind = match seq {
            START => CommandKind::Start,
            PROMPT => CommandKind::Message {
                text: self.prompt.clone(),
                may_join: true,
            },
            _ => CommandKind::Close,
        };
        let id = self.command_id(seq);
        Some(WorkerCommand { id, seq, kind })
    }

    pub fn state(&self) -> ThreadState {
        let log = &self.log;
        let (status, error) = match &log.outcome {
            _ if log.unreadable => (Status::NeedsUpgrade, None),
            Some(outcome) => outcome.clone(),
            None if self.ended => {
                let error = self.ending_error.clone();
                let error = error.unwrap_or_else(|| "interrupted".to_owned());
                (Status::Failed, Some(error))
            }
            None if log.turn.is_some() => (Status::Running, None),
            None => (Status::Starting, None),
        };
        ThreadState {
            handle: self.handle.clone(),
            status,
            ended: self.ended,
            proc_num: self.proc_num,
            native_id: log.native_id.clone(),
            last_text: log.text.clone(),
            exit_code: log.exit_code,
            error,
        }
    }
}

/// Whole or not at all: half a line on a full disk is cut off again.
fn append_line(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    let mut file = OpenOptions::new().write(true).open(path)?;
    let end = file.seek(SeekFrom::End(0))?;
    file.write_all(&line).inspect_err(|_| {
        let _ = file.set_len(end);
    })
}
