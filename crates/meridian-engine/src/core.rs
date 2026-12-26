//! One CLI process's conversation: its messages, its turn, Stop. No I/O, and nothing of any one CLI.

use crate::adapter::{AdapterStep, StdioAdapter};
use crate::events::HarnessEvent;
use std::collections::{BTreeSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    /// It has exited, or never started.
    None,
    Starting,
    Open,
    Closing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageState {
    Waiting,
    /// Given to the CLI, and no turn carries it yet. At most one message is.
    Sending,
    Started,
    Ended,
    Failed,
    Unknown,
    Withdrawn,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageEntry {
    pub id: String,
    /// Empty once the message can't be sent again.
    pub text: String,
    /// Whether a turn that is already running may take it.
    pub may_join: bool,
    pub state: MessageState,
    /// The Stop that came while it was being sent. A turn that starts with it is stopped.
    stopped_by: Option<String>,
    /// The running turn wouldn't take it, so it waits for that turn's end.
    turned_away: bool,
}

/// What the CLI has said in a turn so far.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnText {
    pub text: String,
    /// A tool call or a new response came since, so what follows is a new paragraph.
    paragraph_ended: bool,
}

impl TurnText {
    pub fn take_in(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::Stream {
                text,
                reasoning: false,
            } => {
                if std::mem::take(&mut self.paragraph_ended) && !self.text.is_empty() {
                    self.text.push_str("\n\n");
                }
                self.text.push_str(text);
            }
            HarnessEvent::ToolStart { .. } | HarnessEvent::ResponseCompleted { .. } => {
                self.paragraph_ended = true;
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Turn {
    pub message_ids: Vec<String>,
    /// The CLI started it itself, though a message may have joined it since.
    pub began_alone: bool,
    pub said: TurnText,
    pub stopping: bool,
    pub stop_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// The CLI runs and can be written to.
    Opened,
    /// An ID given before is ignored.
    Message {
        id: String,
        text: String,
        may_join: bool,
    },
    Stop {
        stop_id: String,
        /// Absent for a turn the CLI started itself and, as far as is known, no message has joined.
        target_message_id: Option<String>,
    },
    Answer {
        id: String,
        allow: bool,
        message: Option<String>,
    },
    Close,
    /// What happened at one moment. Nothing is sent before all of it is taken in.
    Events(Vec<HarnessEvent>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send {
        id: String,
        text: String,
        join_active: bool,
    },
    Stop,
    Answer {
        id: String,
        allow: bool,
        message: Option<String>,
    },
    CloseStdin,
}

#[derive(Debug, Default, PartialEq)]
pub struct CoreStep {
    /// To record before any action is carried out.
    pub events: Vec<HarnessEvent>,
    pub actions: Vec<Action>,
}

#[derive(Debug)]
pub struct EngineCore {
    pub process: ProcessState,
    pub messages: Vec<MessageEntry>,
    pub turn: Option<Turn>,
    pub native_work_running: bool,
    /// The open ones.
    pub permissions: BTreeSet<String>,
    pub cache_lifetime_secs: Option<u64>,
    can_join_mid_turn: bool,
}

impl EngineCore {
    pub fn new(can_join_mid_turn: bool, cache_lifetime_secs: Option<u64>) -> Self {
        Self {
            process: ProcessState::Starting,
            messages: Vec::new(),
            turn: None,
            native_work_running: false,
            permissions: BTreeSet::new(),
            cache_lifetime_secs,
            can_join_mid_turn,
        }
    }

    pub fn message(&self, id: &str) -> Option<&MessageEntry> {
        self.messages.iter().find(|message| message.id == id)
    }

    /// Nothing is running or about to, so the last turn's text is final.
    pub fn is_idle(&self) -> bool {
        let pending = [MessageState::Waiting, MessageState::Sending];
        self.turn.is_none()
            && !self.native_work_running
            && !self.messages.iter().any(|it| pending.contains(&it.state))
    }

    pub fn step(&mut self, input: Input) -> CoreStep {
        let mut out = CoreStep::default();
        match input {
            Input::Opened => self.process = ProcessState::Open,
            Input::Message { id, text, may_join } if self.message(&id).is_none() => {
                self.messages.push(MessageEntry {
                    id,
                    text,
                    may_join,
                    state: MessageState::Waiting,
                    stopped_by: None,
                    turned_away: false,
                });
            }
            Input::Message { .. } => {}
            Input::Stop {
                stop_id,
                target_message_id,
            } => self.stop(stop_id, target_message_id, &mut out),
            Input::Answer { id, allow, message } if self.permissions.contains(&id) => {
                out.actions.push(Action::Answer { id, allow, message });
            }
            Input::Answer { .. } => {}
            Input::Close => {
                self.process = ProcessState::Closing;
                out.actions.push(Action::CloseStdin);
            }
            Input::Events(events) => {
                for event in events {
                    self.take(event, &mut out);
                }
            }
        }
        self.send_next(&mut out);
        out
    }

    fn stop(&mut self, stop_id: String, target: Option<String>, out: &mut CoreStep) {
        let Some(id) = target else {
            // Whoever asked may not have known yet of a message that joined it.
            if self.turn.as_ref().is_some_and(|it| it.began_alone) {
                self.stop_turn(stop_id, out);
            }
            return;
        };
        let Some(message) = self.messages.iter_mut().find(|it| it.id == id) else {
            return;
        };
        match message.state {
            MessageState::Waiting => self.emit(HarnessEvent::MessageWithdrawn { id }, out),
            MessageState::Sending => {
                message.stopped_by.get_or_insert(stop_id);
            }
            MessageState::Started => self.stop_turn(stop_id, out),
            _ => {}
        }
    }

    fn stop_turn(&mut self, stop_id: String, out: &mut CoreStep) {
        if let Some(turn) = self.turn.as_mut().filter(|turn| !turn.stopping) {
            turn.stopping = true;
            turn.stop_id = Some(stop_id);
            out.actions.push(Action::Stop);
        }
    }

    /// Take in an adapter's event, with what follows from it.
    fn take(&mut self, mut event: HarnessEvent, out: &mut CoreStep) {
        match &mut event {
            HarnessEvent::TurnCancelled { stop_id, text } => {
                if let Some(turn) = &mut self.turn {
                    *stop_id = turn.stop_id.take();
                    *text = std::mem::take(&mut turn.said.text);
                }
            }
            // Without any that arrived, what the adapter has stays.
            HarnessEvent::TurnError { text, .. } => {
                if let Some(turn) = &mut self.turn
                    && !turn.said.text.is_empty()
                {
                    *text = std::mem::take(&mut turn.said.text);
                }
            }
            HarnessEvent::HarnessExited { .. } => self.settle_all(out),
            _ => {}
        }
        self.emit(event.clone(), out);
        match event {
            HarnessEvent::TurnStarted { message_ids }
            | HarnessEvent::TurnJoined { message_ids } => {
                let stopped = message_ids
                    .iter()
                    .find_map(|id| self.message(id)?.stopped_by.clone());
                if let Some(stop_id) = stopped {
                    self.stop_turn(stop_id, out);
                }
            }
            HarnessEvent::MessageRefused { id }
                if self.message(&id).is_some_and(|it| it.stopped_by.is_some()) =>
            {
                self.emit(HarnessEvent::MessageWithdrawn { id }, out);
            }
            _ => {}
        }
    }

    /// The CLI is gone, so nothing may stay open.
    fn settle_all(&mut self, out: &mut CoreStep) {
        self.process = ProcessState::None;
        for id in self.permissions.clone() {
            let decision = "withdrawn".into();
            self.emit(HarnessEvent::PermissionClosed { id, decision }, out);
        }
        let unsettled: Vec<_> = self
            .messages
            .iter()
            .filter_map(|message| match message.state {
                MessageState::Sending => Some(HarnessEvent::MessageUnknown {
                    id: message.id.clone(),
                }),
                MessageState::Waiting => Some(HarnessEvent::MessageWithdrawn {
                    id: message.id.clone(),
                }),
                _ => None,
            })
            .collect();
        for event in unsettled {
            self.emit(event, out);
        }
        if self.turn.is_some() {
            let interrupted = HarnessEvent::TurnError {
                reason: "interrupted".into(),
                detail: None,
                text: String::new(),
            };
            self.take(interrupted, out);
        }
    }

    fn emit(&mut self, event: HarnessEvent, out: &mut CoreStep) {
        self.apply(&event);
        out.events.push(event);
    }

    /// The state after an event, as replaying a log does it. Decides nothing.
    pub fn apply(&mut self, event: &HarnessEvent) {
        if let Some(turn) = &mut self.turn {
            turn.said.take_in(event);
        }
        match event {
            HarnessEvent::TurnStarted { message_ids } => {
                self.turn = Some(Turn {
                    began_alone: message_ids.is_empty(),
                    ..Turn::default()
                });
                self.carry(message_ids);
            }
            HarnessEvent::TurnJoined { message_ids } => self.carry(message_ids),
            HarnessEvent::MessageSending { id } => self.set(id, MessageState::Sending),
            HarnessEvent::MessageRefused { id } => {
                self.set(id, MessageState::Waiting);
                let turned_away = self.turn.is_some();
                if let Some(message) = self.messages.iter_mut().find(|it| it.id == *id) {
                    message.turned_away = turned_away;
                }
            }
            HarnessEvent::MessageFailed { id, .. } => self.set(id, MessageState::Failed),
            HarnessEvent::MessageUnknown { id } => self.set(id, MessageState::Unknown),
            HarnessEvent::MessageWithdrawn { id } => self.set(id, MessageState::Withdrawn),
            HarnessEvent::PermissionOpened { id, .. } => {
                self.permissions.insert(id.clone());
            }
            HarnessEvent::PermissionClosed { id, .. } => {
                self.permissions.remove(id);
            }
            HarnessEvent::NativeWorkChanged { running } => self.native_work_running = *running,
            HarnessEvent::TurnCompleted { .. }
            | HarnessEvent::TurnCancelled { .. }
            | HarnessEvent::TurnError { .. } => {
                for id in self.turn.take().unwrap_or_default().message_ids {
                    self.set(&id, MessageState::Ended);
                }
                for message in &mut self.messages {
                    message.turned_away = false;
                }
            }
            HarnessEvent::HarnessExited { .. } => {
                self.process = ProcessState::None;
                self.native_work_running = false;
            }
            _ => {}
        }
    }

    fn carry(&mut self, message_ids: &[String]) {
        for id in message_ids {
            self.set(id, MessageState::Started);
        }
        if let Some(turn) = &mut self.turn {
            turn.message_ids.extend_from_slice(message_ids);
        }
    }

    fn set(&mut self, id: &str, state: MessageState) {
        if let Some(message) = self.messages.iter_mut().find(|it| it.id == id) {
            message.state = state;
            if !matches!(state, MessageState::Waiting | MessageState::Sending) {
                message.text = String::new();
            }
        }
    }

    /// The CLI holds at most one message no turn carries, so the rest can still be withdrawn.
    fn send_next(&mut self, out: &mut CoreStep) {
        let stopping = self.turn.as_ref().is_some_and(|turn| turn.stopping);
        let sending = |it: &MessageEntry| it.state == MessageState::Sending;
        if self.process != ProcessState::Open || stopping || self.messages.iter().any(sending) {
            return;
        }
        let join_active = self.turn.is_some();
        let next = self.messages.iter().find(|it| {
            it.state == MessageState::Waiting
                && (!join_active || (self.can_join_mid_turn && it.may_join && !it.turned_away))
        });
        if let Some((id, text)) = next.map(|it| (it.id.clone(), it.text.clone())) {
            self.emit(HarnessEvent::MessageSending { id: id.clone() }, out);
            out.actions.push(Action::Send {
                id,
                text,
                join_active,
            });
        }
    }
}

/// What a host does for one input, in this order: record the events, write the lines, then the rest.
#[derive(Debug, Default, PartialEq)]
pub struct EngineStep {
    pub events: Vec<HarnessEvent>,
    pub lines_to_write: Vec<String>,
    pub request_signal_stop: bool,
    pub close_stdin: bool,
}

/// The core and one CLI's adapter, each fed what the other decides.
pub struct Engine {
    pub core: EngineCore,
    adapter: Box<dyn StdioAdapter>,
}

impl Engine {
    pub fn new(adapter: Box<dyn StdioAdapter>, cache_lifetime_secs: Option<u64>) -> Self {
        let can_join = adapter.capabilities().can_join_mid_turn;
        Self {
            core: EngineCore::new(can_join, cache_lifetime_secs),
            adapter,
        }
    }

    pub fn input(&mut self, input: Input) -> EngineStep {
        let mut out = EngineStep::default();
        let mut inputs = VecDeque::from([input]);
        while let Some(input) = inputs.pop_front() {
            let decided = self.core.step(input);
            out.events.extend(decided.events);
            for action in decided.actions {
                let done = match action {
                    Action::Send {
                        id,
                        text,
                        join_active,
                    } => self.adapter.on_send_message(&id, &text, join_active),
                    Action::Stop => self.adapter.on_stop(),
                    Action::Answer { id, allow, message } => {
                        self.adapter
                            .on_answer_permission(&id, allow, message.as_deref())
                    }
                    Action::CloseStdin => {
                        out.close_stdin = true;
                        continue;
                    }
                };
                inputs.extend(out.absorb(done));
            }
        }
        out
    }

    pub fn stdout_line(&mut self, line: &str) -> EngineStep {
        let step = self.adapter.on_stdout_line(line);
        self.adapted(step)
    }

    pub fn tick(&mut self, now_ms: u64) -> EngineStep {
        let step = self.adapter.on_tick(now_ms);
        self.adapted(step)
    }

    /// The CLI ended, or never started. All its output has been read.
    pub fn exited(
        &mut self,
        code: Option<i32>,
        signal: Option<i32>,
        killed: usize,
        error: Option<String>,
    ) -> EngineStep {
        let mut step = self.adapter.on_process_exit(code, signal);
        step.events.push(HarnessEvent::HarnessExited {
            code,
            signal,
            killed,
            error,
        });
        self.adapted(step)
    }

    fn adapted(&mut self, step: AdapterStep) -> EngineStep {
        let mut out = EngineStep::default();
        if let Some(input) = out.absorb(step) {
            let next = self.input(input);
            out.events = next.events;
            out.lines_to_write.extend(next.lines_to_write);
            out.request_signal_stop |= next.request_signal_stop;
            out.close_stdin = next.close_stdin;
        }
        out
    }
}

impl EngineStep {
    fn absorb(&mut self, step: AdapterStep) -> Option<Input> {
        self.lines_to_write.extend(step.lines_to_write);
        self.request_signal_stop |= step.request_signal_stop;
        (!step.events.is_empty()).then_some(Input::Events(step.events))
    }
}
