//! What a thread's journal adds up to, and what follows from it. No I/O: entries in, answers out, so
//! a restarted daemon that reads the same journal and log decides the same.

use crate::limits::Limits;
use crate::wire::{CommandKind, LeftoverProcess, Permission, Status, Undelivered, WorkerCommand};
use meridian_engine::adapter::HarnessKind;
use meridian_engine::core::TurnText;
use meridian_engine::events::HarnessEvent;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// How far into a process's log something goes: past this line, which ends at this byte.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub line: u64,
    pub offset: u64,
    /// The last command the worker had taken by then. It takes them in order.
    pub taken: u64,
}

/// One line of the journal. All of it takes effect or none of it does.
#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub ts_ms: u64,
    /// For what was learned from the log: up to where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<Position>,
    /// The client's request that this is the effect of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestRecord>,
    pub facts: Vec<Fact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestRecord {
    pub caller: String,
    pub key: String,
    pub input_hash: String,
    /// What the client was answered.
    pub answer: serde_json::Value,
}

/// How a process was started. No environment, and nothing secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recipe {
    pub harness: HarnessKind,
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub model: Option<String>,
    pub cwd: PathBuf,
    pub limits: Limits,
    /// The name of a file in `inputs/`, which is the hash of what it holds.
    pub system_prompt: Option<String>,
    pub resume: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Fact {
    #[serde(rename = "thread.created")]
    ThreadCreated {
        handle: String,
        project: String,
        parent: Option<String>,
        /// The most it is ever given.
        limits: Limits,
    },
    /// Continued by another thread, whose spawn it is from here on.
    #[serde(rename = "thread.adopted")]
    ThreadAdopted { parent: Option<String> },
    #[serde(rename = "process.started")]
    ProcessStarted {
        proc_num: u32,
        attempt_id: String,
        recipe: Recipe,
    },
    /// From here on a CLI may be running.
    #[serde(rename = "cli.authorized")]
    CliAuthorized {
        build: String,
        /// What its worker understands.
        commands: Vec<String>,
    },
    /// The next command. It joins the open prompt or opens one.
    #[serde(rename = "message.accepted")]
    Message(Message),
    /// The next command, when it isn't a message.
    #[serde(rename = "command")]
    Command { command: CommandKind },
    /// Copied from the log. Of a turn's text it keeps none: that is in the answer.
    #[serde(rename = "log")]
    Log { event: HarnessEvent },
    #[serde(rename = "answer.saved")]
    Answer(Answer),
    /// Stopped between turns.
    #[serde(rename = "prompt.stopped")]
    PromptStopped,
    /// `spawn done`: nothing but its own messages keeps the prompt open.
    #[serde(rename = "prompt.waived")]
    PromptWaived,
    #[serde(rename = "prompt.ended")]
    PromptEnded {
        outcome: Outcome,
        reason: Option<String>,
        /// Spawns it had started that still ran.
        running: Vec<String>,
    },
    #[serde(rename = "process.ended")]
    ProcessEnded(ProcessEnd),
    /// Covers these processes, this thread's and those below it.
    #[serde(rename = "cancel.requested")]
    CancelRequested { covers: Vec<(String, u32)> },
    /// Every CLI it covers is proved gone.
    #[serde(rename = "cancel.completed")]
    CancelCompleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessEnd {
    /// Why it never got as far as starting its CLI.
    pub error: Option<String>,
    pub cancelled: bool,
    /// Its log has more, for a newer Meridian to read.
    pub unread: bool,
    pub leftovers: Vec<LeftoverProcess>,
    pub leftovers_may_be_incomplete: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub from: String,
    /// The sender is a thread that gets the report.
    pub owed: bool,
    pub text: String,
    /// What Meridian tells the agent before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    pub may_join: bool,
    #[serde(skip)]
    pub state: MessageState,
    #[serde(skip)]
    stop_asked: bool,
}

impl Message {
    pub fn new(
        id: String,
        from: String,
        owed: bool,
        text: String,
        notice: Option<String>,
        may_join: bool,
    ) -> Self {
        Self {
            id,
            from,
            owed,
            text,
            notice,
            may_join,
            state: MessageState::Waiting,
            stop_asked: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum MessageState {
    #[default]
    Waiting,
    /// It is being given to the CLI, or was, and no turn is known to carry it.
    Sending,
    InTurn,
    Answered,
    Stopped,
    Failed(String),
    Unknown,
    NotSent,
}

impl MessageState {
    fn is_settled(&self) -> bool {
        !matches!(self, Self::Waiting | Self::Sending | Self::InTurn)
    }
}

/// The saved text of one turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    /// In the thread's `answers/`.
    pub file: String,
    /// What it answers. None in a turn the CLI started by itself.
    pub message_ids: Vec<String>,
    pub unfinished: bool,
    /// The agent did something since its last answer, beyond writing this one.
    pub worked: bool,
}

#[derive(Debug)]
pub struct Prompt {
    /// The message that opened it.
    pub id: String,
    pub messages: Vec<Message>,
    pub answers: Vec<Answer>,
    pub waived: bool,
    stopped: bool,
    /// A turn the CLI started by itself failed.
    failure: Option<String>,
    /// Permission requests that were declined.
    pub declined: Vec<String>,
    pub outcome: Option<(Outcome, Option<String>)>,
    pub running: Vec<String>,
}

#[derive(Debug)]
pub struct Turn {
    /// The text is always read again from here: a line in its middle, such as a permission request,
    /// moves the journal's position past text that isn't saved yet.
    pub started: Position,
    pub said: TurnText,
}

#[derive(Debug)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    error: Option<String>,
}

#[derive(Debug, Default)]
pub struct State {
    pub project: String,
    pub parent: Option<String>,
    pub granted: Option<Limits>,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub native_id: Option<String>,
    pub prompts: Vec<Prompt>,
    /// The processes of a cancel made here that isn't complete.
    pub cancel: Option<Vec<(String, u32)>>,

    // Of the last process.
    pub proc_num: u32,
    pub attempt_id: String,
    pub recipe: Option<Recipe>,
    /// What its worker understands, once its CLI may run.
    pub authorized: Option<Vec<String>>,
    /// Covered by an unfinished cancel, which may be in the journal of a thread above.
    pub cancelling: bool,
    pub ended: Option<ProcessEnd>,
    pub exit: Option<Exit>,
    /// How far its log was read.
    pub read: Position,
    pub unreadable: bool,
    pub turn: Option<Turn>,
    pub turns: u32,
    pub worked: bool,
    /// Until the turn that answers it has ended.
    pub native_work: bool,
    pub permissions: Vec<Permission>,
    commands: BTreeMap<u64, CommandKind>,
    last_seq: u64,
}

const START: u64 = 1;

/// The ID of the message that a process is started with.
pub fn first_message_id(attempt_id: &str) -> String {
    format!("{attempt_id}.{}", START + 1)
}

impl State {
    pub fn apply(&mut self, entry: Entry) {
        self.updated_ms = entry.ts_ms;
        if let Some(position) = entry.log {
            self.advance(position);
        }
        for fact in entry.facts {
            self.apply_fact(fact, entry.ts_ms);
        }
    }

    pub fn advance(&mut self, position: Position) {
        if position.taken > self.read.taken {
            self.commands = self.commands.split_off(&(position.taken + 1));
        }
        self.read = position;
    }

    fn apply_fact(&mut self, fact: Fact, ts_ms: u64) {
        match fact {
            Fact::ThreadCreated {
                project,
                parent,
                limits,
                ..
            } => {
                self.project = project;
                self.parent = parent;
                self.granted = Some(limits);
                self.created_ms = ts_ms;
            }
            Fact::ThreadAdopted { parent } => self.parent = parent,
            Fact::ProcessStarted {
                proc_num,
                attempt_id,
                recipe,
            } => {
                *self = Self {
                    project: std::mem::take(&mut self.project),
                    parent: self.parent.take(),
                    granted: self.granted.take(),
                    created_ms: self.created_ms,
                    updated_ms: self.updated_ms,
                    native_id: self.native_id.take(),
                    prompts: std::mem::take(&mut self.prompts),
                    cancel: self.cancel.take(),
                    proc_num,
                    attempt_id,
                    recipe: Some(recipe),
                    last_seq: START,
                    ..Self::default()
                };
            }
            Fact::CliAuthorized { commands, .. } => self.authorized = Some(commands),
            Fact::Message(message) => {
                self.last_seq += 1;
                let text = match &message.notice {
                    Some(notice) => format!("{notice}\n\n{}", message.text),
                    None => message.text.clone(),
                };
                let may_join = message.may_join;
                let command = CommandKind::Message { text, may_join };
                self.commands.insert(self.last_seq, command);
                match self.prompts.last_mut() {
                    Some(prompt) if prompt.outcome.is_none() => prompt.messages.push(message),
                    _ => self.prompts.push(Prompt {
                        id: message.id.clone(),
                        messages: vec![message],
                        answers: Vec::new(),
                        waived: false,
                        stopped: false,
                        failure: None,
                        declined: Vec::new(),
                        outcome: None,
                        running: Vec::new(),
                    }),
                }
            }
            Fact::Command { command } => {
                self.last_seq += 1;
                match &command {
                    CommandKind::Stop {
                        target_message_id: Some(id),
                    } => {
                        if let Some(message) = self.message(id) {
                            message.stop_asked = true;
                        }
                    }
                    CommandKind::Answer {
                        request_id,
                        allow,
                        message,
                    } => self.answer_permission(request_id, *allow, message.as_deref()),
                    _ => {}
                }
                self.commands.insert(self.last_seq, command);
            }
            Fact::Log { event } => self.see(event, ts_ms),
            Fact::Answer(answer) => {
                self.worked = false;
                if let Some(prompt) = self.prompts.last_mut() {
                    prompt.answers.push(answer);
                }
            }
            Fact::PromptStopped => self.on_open_prompt(|prompt| prompt.stopped = true),
            Fact::PromptWaived => self.on_open_prompt(|prompt| prompt.waived = true),
            Fact::PromptEnded {
                outcome,
                reason,
                running,
            } => self.on_open_prompt(|prompt| {
                prompt.outcome = Some((outcome, reason));
                prompt.running = running;
            }),
            Fact::ProcessEnded(end) => {
                if !end.unread {
                    self.settle();
                }
                self.unreadable = end.unread;
                self.cancelling = false;
                self.permissions.clear();
                self.ended = Some(end);
            }
            Fact::CancelRequested { covers } => self.cancel = Some(covers),
            Fact::CancelCompleted => self.cancel = None,
        }
    }

    /// Take in an event of the log.
    pub fn see(&mut self, event: HarnessEvent, ts_ms: u64) {
        if let Some(turn) = &mut self.turn {
            turn.said.take_in(&event);
        }
        match event {
            HarnessEvent::NativeBound { native_id } => self.native_id = Some(native_id),
            HarnessEvent::TurnStarted { message_ids } => {
                self.turns += 1;
                self.turn = Some(Turn {
                    started: self.read,
                    said: TurnText::default(),
                });
                self.set(&message_ids, &MessageState::InTurn);
            }
            HarnessEvent::TurnJoined { message_ids } => {
                self.set(&message_ids, &MessageState::InTurn)
            }
            HarnessEvent::MessageSending { id } => self.set(&[id], &MessageState::Sending),
            HarnessEvent::MessageRefused { id } => self.set(&[id], &MessageState::Waiting),
            HarnessEvent::MessageFailed { id, reason } => {
                self.set(&[id], &MessageState::Failed(reason));
            }
            HarnessEvent::MessageUnknown { id } => self.set(&[id], &MessageState::Unknown),
            HarnessEvent::MessageWithdrawn { id } => {
                if let Some(message) = self.message(&id) {
                    message.state = match message.stop_asked {
                        true => MessageState::Stopped,
                        false => MessageState::NotSent,
                    };
                }
            }
            HarnessEvent::ToolStart { .. } => self.worked = true,
            HarnessEvent::NativeWorkChanged { running } => self.native_work = running,
            HarnessEvent::PermissionOpened { id, tool, detail } => {
                self.permissions.push(Permission {
                    id,
                    tool,
                    detail,
                    opened_ms: ts_ms,
                })
            }
            HarnessEvent::PermissionClosed { id, .. } => self.permissions.retain(|it| it.id != id),
            HarnessEvent::TurnCompleted { .. } => self.end_turn(&MessageState::Answered),
            HarnessEvent::TurnCancelled { .. } => self.end_turn(&MessageState::Stopped),
            HarnessEvent::TurnError { reason, detail, .. } => {
                let reason = match detail {
                    Some(detail) => format!("{reason}: {detail}"),
                    None => reason,
                };
                if self.turn.is_some() && self.carried().is_empty() {
                    self.on_open_prompt(|prompt| prompt.failure = Some(reason.clone()));
                }
                self.end_turn(&MessageState::Failed(reason));
            }
            HarnessEvent::HarnessExited {
                code,
                signal,
                error,
                ..
            } => {
                self.exit = Some(Exit {
                    code,
                    signal,
                    error,
                });
            }
            HarnessEvent::Phase { .. }
            | HarnessEvent::Stream { .. }
            | HarnessEvent::ToolEnd { .. }
            | HarnessEvent::ResponseCompleted { .. }
            | HarnessEvent::UnknownMessage { .. } => {}
        }
    }

    fn end_turn(&mut self, state: &MessageState) {
        let carried = self.carried();
        self.set(&carried, state);
        self.turn = None;
        self.permissions.clear();
    }

    /// The process is gone, so what hasn't settled never will.
    fn settle(&mut self) {
        self.end_turn(&MessageState::Failed("interrupted".to_owned()));
        self.on_open_prompt(|prompt| {
            for message in &mut prompt.messages {
                message.state = match message.state {
                    MessageState::Sending => MessageState::Unknown,
                    MessageState::Waiting => MessageState::NotSent,
                    _ => continue,
                };
            }
        });
    }

    fn answer_permission(&mut self, id: &str, allow: bool, message: Option<&str>) {
        let Some(at) = self.permissions.iter().position(|it| it.id == id) else {
            return;
        };
        let permission = self.permissions.remove(at);
        if !allow {
            let why = message.map_or(String::new(), |message| format!(" ({message})"));
            let declined = format!("{}{why}", permission.tool);
            self.on_open_prompt(|prompt| prompt.declined.push(declined));
        }
    }

    pub fn open_prompt(&self) -> Option<&Prompt> {
        self.prompts.last().filter(|it| it.outcome.is_none())
    }

    fn on_open_prompt(&mut self, change: impl FnOnce(&mut Prompt)) {
        let last = self.prompts.last_mut();
        last.filter(|it| it.outcome.is_none()).map(change);
    }

    fn message(&mut self, id: &str) -> Option<&mut Message> {
        let messages = &mut self.prompts.last_mut()?.messages;
        messages.iter_mut().find(|message| message.id == id)
    }

    fn set(&mut self, ids: &[String], state: &MessageState) {
        for id in ids {
            if let Some(message) = self.message(id) {
                message.state = state.clone();
            }
        }
    }

    /// The messages in the running turn.
    pub fn carried(&self) -> Vec<String> {
        let messages = self
            .open_prompt()
            .map_or(&[][..], |prompt| &prompt.messages);
        let carried = messages
            .iter()
            .filter(|it| it.state == MessageState::InTurn);
        carried.map(|message| message.id.clone()).collect()
    }

    /// What a Stop ends: the running turn, or else the next message. `None` between turns.
    pub fn stop_target(&self) -> Option<CommandKind> {
        let messages = &self.open_prompt()?.messages;
        let target = match &self.turn {
            Some(_) => self.carried().into_iter().next(),
            None => {
                let next = messages.iter().find(|it| !it.state.is_settled());
                Some(next?.id.clone())
            }
        };
        Some(CommandKind::Stop {
            target_message_id: target,
        })
    }

    /// Whether its CLI is to end: it has nothing left to do, or was cancelled.
    pub fn is_closing(&self) -> bool {
        self.cancelling || self.open_prompt().is_none()
    }

    /// Whether anything about it may still change by itself.
    pub fn is_open(&self) -> bool {
        self.ended.is_none() || self.open_prompt().is_some() || self.cancel.is_some()
    }

    fn command_id(&self, seq: u64) -> String {
        format!("{}.{seq}", self.attempt_id)
    }

    /// The ID of the next message to be journaled.
    pub fn next_id(&self) -> String {
        self.command_id(self.last_seq + 1)
    }

    /// Whether its worker understands a command. Not before the worker has said so.
    pub fn takes(&self, command: &str) -> bool {
        let commands = self.authorized.as_ref();
        commands.is_some_and(|commands| commands.iter().any(|it| it == command))
    }

    /// The threads the prompt's report goes to.
    pub fn owed_to(prompt: &Prompt) -> impl Iterator<Item = &str> {
        let owed = prompt.messages.iter().filter(|message| message.owed);
        owed.map(|message| message.from.as_str())
    }

    /// The first command after `sent` that the log doesn't show as taken. Closing covers all others.
    pub fn next_command(&self, sent: u64) -> Option<WorkerCommand> {
        let sent = sent.max(self.read.taken);
        let (seq, kind) = if self.is_closing() {
            (self.last_seq + 1, CommandKind::Close)
        } else if sent < START {
            (START, CommandKind::Start)
        } else {
            let (seq, kind) = self.commands.range(sent + 1..).next()?;
            (*seq, kind.clone())
        };
        let id = self.command_id(seq);
        (seq > sent).then_some(WorkerCommand { id, seq, kind })
    }

    /// The Stop or close that the worker should be quick to take.
    pub fn urgent(&self) -> Option<u64> {
        if self.is_closing() {
            let close = self.last_seq + 1;
            return (self.read.taken < close).then_some(close);
        }
        let is_stop = |kind: &CommandKind| matches!(kind, CommandKind::Stop { .. });
        let mut commands = self.commands.iter();
        commands
            .find(|(_, kind)| is_stop(kind))
            .map(|(seq, _)| *seq)
    }

    /// How the open prompt ends now, if it does. `holding` are the spawns whose reports it waits for.
    pub fn ending(&self, holding: &[String]) -> Option<(Outcome, Option<String>)> {
        let prompt = self.open_prompt()?;
        // What a cancelled CLI still finished belongs in the report, so its log is read out first.
        // One that exited has a cause of death, known once it is cleaned up after.
        let ending = self.cancelling || self.exit.is_some();
        if self.unreadable || (ending && self.ended.is_none()) {
            return None;
        }
        let is = |wanted: fn(&Message) -> bool| prompt.messages.iter().any(wanted);
        let answered = is(|it| it.state == MessageState::Answered);
        let stopped = prompt.stopped || is(|it| it.state == MessageState::Stopped);
        let stop_counts = prompt.stopped
            || is(|it| it.state == MessageState::Stopped && it.owed)
            || (stopped && !answered);
        let mut problems: Vec<String> = prompt.failure.iter().cloned().collect();
        for message in &prompt.messages {
            let problem = match &message.state {
                MessageState::Failed(reason) => reason.clone(),
                MessageState::Unknown => format!("nobody can tell if {} was read", message.id),
                MessageState::NotSent => format!("{} was not sent", message.id),
                _ => continue,
            };
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
        let held = !prompt.waived && (self.native_work || !holding.is_empty());
        if let Some(end) = &self.ended {
            if end.cancelled {
                return Some((Outcome::Cancelled, Some("cancelled".to_owned())));
            }
            if held && problems.is_empty() && !stopped {
                let mut waited: Vec<&str> = holding.iter().map(String::as_str).collect();
                if self.native_work {
                    waited.push("a command of its own");
                }
                problems.push(format!("it was waiting for {}", waited.join(", ")));
            }
            if !problems.is_empty() {
                // Said by the cause already.
                problems.retain(|problem| problem != "interrupted");
                problems.insert(0, self.cause_of_death());
            }
        } else {
            let settled = prompt.messages.iter().all(|it| it.state.is_settled());
            let ends_early = !problems.is_empty() || stopped;
            if self.turn.is_some() || !settled || (held && !ends_early) {
                return None;
            }
        }
        if stop_counts {
            problems.insert(0, "stopped".to_owned());
            return Some((Outcome::Cancelled, Some(problems.join("; "))));
        }
        if problems.is_empty() {
            return Some((Outcome::Ok, None));
        }
        Some((Outcome::Failed, Some(problems.join("; "))))
    }

    fn cause_of_death(&self) -> String {
        let end = self.ended.as_ref().and_then(|end| end.error.clone());
        let exit = self.exit.as_ref();
        if let Some(error) = exit.and_then(|exit| exit.error.clone()).or(end) {
            return error;
        }
        match exit.map_or((None, None), |exit| (exit.signal, exit.code)) {
            (Some(9), _) => "interrupted: the CLI was killed (signal 9). When nobody did that, the machine often ran out of memory".to_owned(),
            (Some(signal), _) => format!("interrupted: signal {signal} ended the CLI"),
            (None, Some(code)) => format!("interrupted: the CLI exited with code {code}"),
            (None, None) => "interrupted".to_owned(),
        }
    }

    pub fn status(&self, prompt: &Prompt) -> Status {
        match prompt.outcome {
            // Its own CLI may be gone, and one below it not yet.
            _ if self.cancel.is_some() => Status::Cancelling,
            Some((Outcome::Ok, _)) => Status::Ok,
            Some((Outcome::Failed, _)) => Status::Failed,
            Some((Outcome::Cancelled, _)) => Status::Cancelled,
            None if self.cancelling => Status::Cancelling,
            None if self.unreadable => Status::NeedsUpgrade,
            None if self.turn.is_some() => Status::Running,
            None if prompt.messages.iter().all(|it| it.state.is_settled()) => Status::Waiting,
            None => Status::Starting,
        }
    }

    pub fn undelivered(prompt: &Prompt) -> Vec<Undelivered> {
        let mut undelivered = Vec::new();
        for message in &prompt.messages {
            if matches!(message.state, MessageState::Unknown | MessageState::NotSent) {
                undelivered.push(Undelivered {
                    message: message.id.clone(),
                    text: message.text.clone(),
                    unknown: message.state == MessageState::Unknown,
                });
            }
        }
        undelivered
    }
}
