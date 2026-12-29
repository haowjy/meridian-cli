//! One CLI process's conversation: its messages, its execution, interrupts. No I/O, and nothing of any
//! one CLI.

use crate::adapter::{adapter, harness};
use crate::contract::{AdapterStep, CliAdapter, HarnessKind, LaunchRequest, Readiness, withdrawn};
use crate::events::HarnessEvent;
use crate::sandbox::Approvals;
use crate::tui::attach_to_tui;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    /// It has exited, or never started.
    None,
    Starting,
    Open,
    /// It is to end, or has ended by itself and its last output is still read. Nothing is sent any more.
    Closing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageState {
    /// It isn't written, so it can be withdrawn.
    Waiting,
    /// Given to the CLI, and no execution carries it yet. At most one message is.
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
    /// Whether an execution that is already running may take it.
    pub may_join: bool,
    pub state: MessageState,
    /// The CLI has it for good. One that an execution failed with before that may never have been read.
    pub is_saved: bool,
    /// The interrupt that came while it was being sent. An execution that starts with it is interrupted.
    interrupted_by: Option<String>,
    /// The running execution wouldn't take it, so it waits for that execution's end.
    turned_away: bool,
}

/// What the CLI has said in an execution so far.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExecutionText {
    pub text: String,
    /// A tool call or a new response came since, so what follows is a new paragraph.
    paragraph_ended: bool,
}

impl ExecutionText {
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
pub struct Execution {
    pub message_ids: Vec<String>,
    /// The CLI started it itself, or a person did where the conversation is shared. A message may have joined it
    /// since.
    pub began_alone: bool,
    pub said: ExecutionText,
    /// It is to be interrupted, or was.
    pub interrupting: bool,
    pub interrupt_id: Option<String>,
    /// The CLI was told of the interrupt, and nothing was missed since.
    interrupt_sent: bool,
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
    Interrupt {
        interrupt_id: String,
        /// Absent for an execution the CLI started itself and, as far as is known, no message has joined.
        target_message_id: Option<String>,
    },
    Answer {
        id: String,
        allow: bool,
        message: Option<String>,
    },
    /// The CLI is to end. The host ends it once a step says [`EngineStep::close_stdin`].
    Close,
    /// The CLI ended by itself, or closed its output, and the host is about to end what is left of it. Without this the engine
    /// would go on sending until [`Engine::exited`].
    Ended,
    /// What happened at one moment. Nothing is sent before all of it is taken in.
    Events(Vec<HarnessEvent>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// This message would be sent, if the adapter were ready.
    Prepare {
        id: String,
    },
    Send {
        id: String,
        text: String,
        join_active: bool,
    },
    Interrupt,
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
    pub execution: Option<Execution>,
    pub background_running: bool,
    /// The open ones.
    pub permissions: BTreeSet<String>,
    /// By the ID of an open one, whether it is allowed and what is said to it. They wait until the adapter is level.
    answers: BTreeMap<String, (bool, Option<String>)>,
    pub cache_lifetime_secs: Option<u64>,
    can_join_mid_execution: bool,
    /// A person works in this conversation too. Set by `Engine`, and unknown to the Quint model so far.
    pub is_shared: bool,
}

impl EngineCore {
    pub fn new(can_join_mid_execution: bool, cache_lifetime_secs: Option<u64>) -> Self {
        Self {
            process: ProcessState::Starting,
            messages: Vec::new(),
            execution: None,
            background_running: false,
            permissions: BTreeSet::new(),
            answers: BTreeMap::new(),
            cache_lifetime_secs,
            can_join_mid_execution,
            is_shared: false,
        }
    }

    pub fn message(&self, id: &str) -> Option<&MessageEntry> {
        self.messages.iter().find(|message| message.id == id)
    }

    /// Nothing is running or about to, so the last execution's text is final.
    pub fn is_idle(&self) -> bool {
        let pending = [MessageState::Waiting, MessageState::Sending];
        self.execution.is_none()
            && !self.background_running
            && !self.messages.iter().any(|it| pending.contains(&it.state))
    }

    fn is_alive(&self) -> bool {
        matches!(self.process, ProcessState::Starting | ProcessState::Open)
    }

    /// `adapter` is how it stands with this input behind it.
    pub fn step(&mut self, input: Input, adapter: &Readiness) -> CoreStep {
        let mut out = CoreStep::default();
        match input {
            Input::Opened if self.process != ProcessState::Closing => {
                self.process = ProcessState::Open;
            }
            Input::Opened => {}
            Input::Message { id, text, may_join } if self.message(&id).is_none() => {
                self.messages.push(MessageEntry {
                    id,
                    text,
                    may_join,
                    state: MessageState::Waiting,
                    is_saved: false,
                    interrupted_by: None,
                    turned_away: false,
                });
            }
            Input::Message { .. } => {}
            Input::Interrupt {
                interrupt_id,
                target_message_id,
            } => self.interrupt(interrupt_id, target_message_id, &mut out),
            Input::Answer { id, allow, message } if self.permissions.contains(&id) => {
                self.answers.entry(id).or_insert((allow, message));
            }
            Input::Answer { .. } => {}
            Input::Close if self.is_alive() => {
                self.process = ProcessState::Closing;
                out.actions.push(Action::CloseStdin);
            }
            Input::Ended if self.is_alive() => self.process = ProcessState::Closing,
            Input::Close | Input::Ended => {}
            Input::Events(events) => {
                for event in events {
                    self.take(event, adapter, &mut out);
                }
            }
        }
        self.address_what_runs(adapter, &mut out);
        self.send_next(adapter, &mut out);
        out
    }

    /// Interrupt the execution, and answer its requests. While the adapter is behind, the execution may be over and
    /// another run in its place, so both wait, and what they were meant for may be gone by then. An interrupt sent before
    /// may have been lost, so the adapter is asked for it again.
    fn address_what_runs(&mut self, adapter: &Readiness, out: &mut CoreStep) {
        self.answers.retain(|id, _| self.permissions.contains(id));
        let is_behind = *adapter == Readiness::Behind;
        if !is_behind {
            let answers = std::mem::take(&mut self.answers).into_iter();
            out.actions
                .extend(answers.map(|(id, (allow, message))| Action::Answer {
                    id,
                    allow,
                    message,
                }));
        }
        if let Some(execution) = self.execution.as_mut().filter(|it| it.interrupting)
            && !std::mem::replace(&mut execution.interrupt_sent, !is_behind)
            && !is_behind
        {
            out.actions.push(Action::Interrupt);
        }
    }

    fn interrupt(&mut self, interrupt_id: String, target: Option<String>, out: &mut CoreStep) {
        let Some(id) = target else {
            // Whoever asked may not have known yet of a message that joined it.
            if self.execution.as_ref().is_some_and(|it| it.began_alone) {
                self.interrupt_execution(interrupt_id);
            }
            return;
        };
        let Some(message) = self.messages.iter_mut().find(|it| it.id == id) else {
            return;
        };
        match message.state {
            MessageState::Waiting => self.emit(HarnessEvent::MessageWithdrawn { id }, out),
            MessageState::Sending => {
                message.interrupted_by.get_or_insert(interrupt_id);
            }
            MessageState::Started => self.interrupt_execution(interrupt_id),
            _ => {}
        }
    }

    /// What runs is the person's, even once a message of ours joined it: an interrupt would stop their work and
    /// drop what they typed since, and they answer its requests in their TUI.
    fn is_the_persons(&self) -> bool {
        self.is_shared && self.execution.as_ref().is_none_or(|it| it.began_alone)
    }

    /// Only intends it. More of the same moment may follow, and the execution be over by then.
    fn interrupt_execution(&mut self, interrupt_id: String) {
        if self.is_the_persons() {
            return;
        }
        if let Some(execution) = self.execution.as_mut().filter(|it| !it.interrupting) {
            execution.interrupting = true;
            execution.interrupt_id = Some(interrupt_id);
        }
    }

    /// Take in an adapter's event, with what follows from it.
    fn take(&mut self, mut event: HarnessEvent, adapter: &Readiness, out: &mut CoreStep) {
        match &mut event {
            HarnessEvent::PermissionOpened { .. } if self.is_the_persons() => return,
            HarnessEvent::PermissionClosed { id, .. } if !self.permissions.contains(id) => return,
            HarnessEvent::ExecutionCancelled { interrupt_id, text } => {
                if let Some(execution) = &mut self.execution {
                    *interrupt_id = execution.interrupt_id.take();
                    *text = std::mem::take(&mut execution.said.text);
                }
            }
            // Without any that arrived, what the adapter has stays.
            HarnessEvent::ExecutionError { text, .. } => {
                if let Some(execution) = &mut self.execution
                    && !execution.said.text.is_empty()
                {
                    *text = std::mem::take(&mut execution.said.text);
                }
            }
            HarnessEvent::HarnessExited { .. } => self.settle_all(adapter, out),
            _ => {}
        }
        self.emit(event.clone(), out);
        match event {
            HarnessEvent::ExecutionStarted { message_ids }
            | HarnessEvent::ExecutionJoined { message_ids } => {
                let interrupted = message_ids
                    .iter()
                    .find_map(|id| self.message(id)?.interrupted_by.clone());
                if let Some(interrupt_id) = interrupted {
                    self.interrupt_execution(interrupt_id);
                }
            }
            HarnessEvent::MessageRefused { id }
                if self
                    .message(&id)
                    .is_some_and(|it| it.interrupted_by.is_some()) =>
            {
                self.emit(HarnessEvent::MessageWithdrawn { id }, out);
            }
            _ => {}
        }
    }

    /// The CLI is gone, so nothing may stay open.
    fn settle_all(&mut self, adapter: &Readiness, out: &mut CoreStep) {
        self.process = ProcessState::None;
        for id in self.permissions.clone() {
            self.emit(withdrawn(&id), out);
        }
        let unsettled: Vec<_> = self
            .messages
            .iter()
            .filter_map(|message| {
                let id = message.id.clone();
                match (message.state, adapter) {
                    (MessageState::Sending, _) => Some(HarnessEvent::MessageUnknown { id }),
                    (MessageState::Waiting, Readiness::Never(reason)) => {
                        let reason = reason.clone();
                        Some(HarnessEvent::MessageFailed { id, reason })
                    }
                    (MessageState::Waiting, _) => Some(HarnessEvent::MessageWithdrawn { id }),
                    _ => None,
                }
            })
            .collect();
        for event in unsettled {
            self.emit(event, out);
        }
        if self.execution.is_some() {
            let exited = HarnessEvent::ExecutionError {
                reason: "process_exited".into(),
                detail: None,
                text: String::new(),
            };
            self.take(exited, adapter, out);
        }
    }

    fn emit(&mut self, event: HarnessEvent, out: &mut CoreStep) {
        self.apply(&event);
        out.events.push(event);
    }

    /// The state after an event, as replaying a log does it. Decides nothing.
    pub fn apply(&mut self, event: &HarnessEvent) {
        if let Some(execution) = &mut self.execution {
            execution.said.take_in(event);
        }
        match event {
            HarnessEvent::ExecutionStarted { message_ids } => {
                self.execution = Some(Execution {
                    began_alone: message_ids.is_empty(),
                    ..Execution::default()
                });
                self.carry(message_ids);
            }
            HarnessEvent::ExecutionJoined { message_ids } => self.carry(message_ids),
            HarnessEvent::MessageSending { id } => self.set(id, MessageState::Sending),
            HarnessEvent::MessageRefused { id } => {
                self.set(id, MessageState::Waiting);
                let turned_away = self.execution.is_some();
                if let Some(message) = self.messages.iter_mut().find(|it| it.id == *id) {
                    message.turned_away = turned_away;
                }
            }
            HarnessEvent::MessageFailed { id, .. } => self.set(id, MessageState::Failed),
            HarnessEvent::MessageUnknown { id } => self.set(id, MessageState::Unknown),
            HarnessEvent::MessageWithdrawn { id } => self.set(id, MessageState::Withdrawn),
            HarnessEvent::MessageSaved { ids } => {
                for message in &mut self.messages {
                    message.is_saved |= ids.contains(&message.id);
                }
            }
            HarnessEvent::PermissionOpened { id, .. } => {
                self.permissions.insert(id.clone());
            }
            HarnessEvent::PermissionClosed { id, .. } => {
                self.permissions.remove(id);
            }
            HarnessEvent::BackgroundChanged { running } => self.background_running = *running,
            HarnessEvent::ExecutionCompleted { .. }
            | HarnessEvent::ExecutionCancelled { .. }
            | HarnessEvent::ExecutionError { .. } => {
                let failed = matches!(event, HarnessEvent::ExecutionError { .. });
                for id in self.execution.take().unwrap_or_default().message_ids {
                    let mut messages = self.messages.iter_mut();
                    let Some(message) = messages.find(|it| it.id == id) else {
                        continue;
                    };
                    message.is_saved |= !failed;
                    let state = match message.is_saved {
                        true => MessageState::Ended,
                        false => MessageState::Unknown,
                    };
                    self.set(&id, state);
                }
                for message in &mut self.messages {
                    message.turned_away = false;
                }
            }
            HarnessEvent::HarnessExited { .. } => {
                self.process = ProcessState::None;
                self.background_running = false;
            }
            _ => {}
        }
    }

    fn carry(&mut self, message_ids: &[String]) {
        for id in message_ids {
            self.set(id, MessageState::Started);
        }
        if let Some(execution) = &mut self.execution {
            execution.message_ids.extend_from_slice(message_ids);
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

    /// The CLI holds at most one message no execution carries, so the rest can still be withdrawn.
    fn send_next(&mut self, adapter: &Readiness, out: &mut CoreStep) {
        let interrupting = self
            .execution
            .as_ref()
            .is_some_and(|execution| execution.interrupting);
        let sending = |it: &MessageEntry| it.state == MessageState::Sending;
        if self.process != ProcessState::Open || interrupting || self.messages.iter().any(sending) {
            return;
        }
        let join_active = self.execution.is_some();
        let next = self.messages.iter().find(|it| {
            it.state == MessageState::Waiting
                && (!join_active || (self.can_join_mid_execution && it.may_join && !it.turned_away))
        });
        if let Some((id, text)) = next.map(|it| (it.id.clone(), it.text.clone())) {
            match adapter {
                Readiness::Ready => {}
                Readiness::NotYet | Readiness::Behind => {
                    return out.actions.push(Action::Prepare { id });
                }
                Readiness::Never(reason) => {
                    let reason = reason.clone();
                    self.emit(HarnessEvent::MessageFailed { id, reason }, out);
                    return self.send_next(adapter, out);
                }
            }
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
    pub request_signal_interrupt: bool,
    /// End the CLI now. It may come a moment after [`Input::Close`], and again.
    pub close_stdin: bool,
}

/// The core and one CLI's adapter, each fed what the other decides.
pub struct Engine {
    pub core: EngineCore,
    adapter: Box<dyn CliAdapter>,
    /// Under a policy that asks nobody. A CLI may ask all the same, as Claude does for a subagent of the user's that has a
    /// permission mode of its own. The answer is no then, and the host never hears of it.
    denies_requests: bool,
}

impl Engine {
    /// For the process that the host starts for this request, with what [`LaunchPlan::cache_lifetime_secs`] says.
    ///
    /// [`LaunchPlan::cache_lifetime_secs`]: crate::adapter::LaunchPlan::cache_lifetime_secs
    pub fn new(request: &LaunchRequest, cache_lifetime_secs: Option<u64>) -> Self {
        // A process that only makes a fork has nobody to ask, whatever the policy says of the one that goes on with it.
        let maker = harness(request.kind).fork_launch(request);
        let sandbox = maker.as_ref().unwrap_or(request).sandbox.as_ref();
        Self {
            denies_requests: sandbox.is_some_and(|it| it.policy.approvals == Approvals::Deny),
            ..Self::with(adapter(request), cache_lifetime_secs)
        }
    }

    /// Drives a conversation that a person has open in a TUI, over a connection of its own to the TUI's server. `None`
    /// for a CLI whose TUI has no server.
    ///
    /// Nothing can be asked of it but that conversation, as every setting is the person's. The host connects, and
    /// again whenever the connection is lost. It tells the engine of each with [`StreamState::line`], in order with
    /// the server's messages, and gives those as lines. `harness.exited` then says that the adapter gave up, or, from
    /// [`Engine::exited`], that the host did: the host closes its connection, and the TUI goes on.
    ///
    /// An execution that began without a message of the engine's is the person's (`Execution::began_alone`). An
    /// interrupt of it does nothing, also where it names a message that joined, and what it asks for is left to the
    /// person. One that began with a message of ours can be interrupted, also once the person has typed into it: the
    /// CLI then drops what it hasn't taken of theirs. Whoever offers an interrupt here has to say so, or not offer it.
    ///
    /// [`StreamState::line`]: crate::contract::StreamState::line
    pub fn attached(kind: HarnessKind, native_id: &str) -> Option<Self> {
        Some(Self::with(attach_to_tui(kind, native_id)?, None))
    }

    fn with(adapter: Box<dyn CliAdapter>, cache_lifetime_secs: Option<u64>) -> Self {
        let can_join = adapter.capabilities().can_join_mid_execution;
        let mut core = EngineCore::new(can_join, cache_lifetime_secs);
        core.is_shared = adapter.is_shared();
        Self {
            core,
            adapter,
            denies_requests: false,
        }
    }

    /// How it stands with the adapter now.
    pub fn readiness(&self) -> Readiness {
        self.adapter.readiness()
    }

    /// Opens the conversation, which otherwise waits for a first message: a process that only makes a fork
    /// ([`HarnessCapabilities::forks_apart`]) gets none.
    ///
    /// [`HarnessCapabilities::forks_apart`]: crate::adapter::HarnessCapabilities::forks_apart
    pub fn open_conversation(&mut self) -> EngineStep {
        let step = self.adapter.on_message_waiting("");
        self.adapted(step)
    }

    /// The process of this request carries the conversation from here, as if the engine were a new one with what waits.
    /// Only before another was given anything.
    pub fn go_on_with(&mut self, request: &LaunchRequest, cache_lifetime_secs: Option<u64>) {
        let mut next = Self::new(request, cache_lifetime_secs);
        next.core.messages = std::mem::take(&mut self.core.messages);
        *self = next;
    }

    pub fn input(&mut self, input: Input) -> EngineStep {
        let mut out = EngineStep::default();
        self.decide([input].into(), &mut out);
        out
    }

    fn decide(&mut self, mut inputs: VecDeque<Input>, out: &mut EngineStep) {
        while let Some(input) = inputs.pop_front() {
            let mut decided = self.core.step(input, &self.adapter.readiness());
            let mut follows = VecDeque::new();
            if self.denies_requests {
                decided.events.retain(|event| match event {
                    HarnessEvent::PermissionOpened { id, .. } => {
                        follows.push_back(Input::Answer {
                            id: id.clone(),
                            allow: false,
                            message: Some(
                                "This session may not do that, and nobody is asked.".into(),
                            ),
                        });
                        false
                    }
                    HarnessEvent::PermissionClosed { .. } => false,
                    _ => true,
                });
            }
            let events = decided.events.into_iter();
            out.events.extend(events.map(HarnessEvent::scrubbed));
            for action in decided.actions {
                let done = match action {
                    Action::Prepare { id } => self.adapter.on_message_waiting(&id),
                    Action::Send {
                        id,
                        text,
                        join_active,
                    } => self.adapter.on_send_message(&id, &text, join_active),
                    Action::Interrupt => self.adapter.on_interrupt(),
                    Action::Answer { id, allow, message } => {
                        self.adapter
                            .on_answer_permission(&id, allow, message.as_deref())
                    }
                    Action::CloseStdin => self.adapter.on_close(),
                };
                // Each step of the adapter's is a moment of its own, and a silent one tells the core nothing.
                let silent = Input::Events(Vec::new());
                follows.extend(out.absorb(done).filter(|it| *it != silent));
            }
            follows.append(&mut inputs);
            inputs = follows;
        }
        out.close_stdin = self.core.process == ProcessState::Closing && !self.adapter.holds_open();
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

    /// The core looks again even when nothing happened that it could tell of: the adapter may be ready now.
    fn adapted(&mut self, step: AdapterStep) -> EngineStep {
        let mut out = EngineStep::default();
        let inputs = out.absorb(step).collect();
        self.decide(inputs, &mut out);
        out
    }
}

impl EngineStep {
    /// What is left of it for the core. A refused answer is followed by a denial, as if the host had given it.
    fn absorb(&mut self, step: AdapterStep) -> impl Iterator<Item = Input> {
        self.lines_to_write.extend(step.lines_to_write);
        self.request_signal_interrupt |= step.request_signal_interrupt;
        let denials = step.refused_answers.into_iter().map(|id| Input::Answer {
            id,
            allow: false,
            message: None,
        });
        std::iter::once(Input::Events(step.events)).chain(denials)
    }
}
