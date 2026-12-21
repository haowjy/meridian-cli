use std::collections::{BTreeMap, BTreeSet};

use super::wire::{self, Block, Content, InLine, OutLine, Parsed, StreamDelta, StreamEventBody};
use crate::{
    Ask, AskClosed, AskId, Control, Exit, HarnessEvent, HolderAction, Input, Intent, IntentId,
    IntentRef, IntentState, LogRecord, Output, Phase, StdioMachine, StreamKind, Totals,
    TurnOutcome, Usage,
};

/// The Claude adapter's whole state. Everything in it is rebuilt by replaying the holder's
/// log from the start, except intents whose lines never reached the log.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Machine {
    process: Process,
    native_id: Option<String>,
    turn: Option<Turn>,
    awaiting_result: BTreeSet<IntentId>,
    asks: BTreeMap<AskId, Ask>,
    intents: BTreeMap<IntentRef, Progress>,
    totals: Totals,
    ignored: Ignored,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Process {
    #[default]
    Running,
    StdinClosed,
    Exited,
}

#[derive(Debug, Clone, PartialEq)]
struct Turn {
    intents: Vec<IntentId>,
    phase: Phase,
    compacting: bool,
    /// The model call whose lines are arriving; Claude writes one line per content block.
    response: Option<Response>,
}

#[derive(Debug, Clone, PartialEq)]
struct Response {
    id: String,
    usage: Usage,
    streamed_text: bool,
    streamed_reasoning: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    /// Its line was handed to the holder and is not yet in the log.
    Requested,
    Reported(IntentState),
}

/// Lines read and not understood. Neither kind stops the machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ignored {
    pub unknown: u64,
    pub malformed: u64,
}

impl StdioMachine for Machine {
    fn step(mut self, input: Input) -> (Self, Vec<Output>) {
        let mut out = Vec::new();
        match input {
            Input::Log(record) => self.on_record(record, &mut out),
            Input::Intent(intent) => self.on_intent(intent, &mut out),
            Input::Restarted { pending } => self.on_restarted(pending, &mut out),
        }
        (self, out)
    }
}

impl Machine {
    pub fn native_id(&self) -> Option<&str> {
        self.native_id.as_deref()
    }

    pub fn turn_active(&self) -> bool {
        self.turn.is_some()
    }

    pub fn open_asks(&self) -> impl Iterator<Item = &Ask> {
        self.asks.values()
    }

    /// `None` while the intent's line is not yet in the log, or for an intent never seen.
    pub fn intent_state(&self, intent: &IntentRef) -> Option<IntentState> {
        match self.intents.get(intent)? {
            Progress::Requested => None,
            Progress::Reported(state) => Some(*state),
        }
    }

    pub fn totals(&self) -> Totals {
        self.totals
    }

    pub fn ignored(&self) -> Ignored {
        self.ignored
    }

    pub fn exited(&self) -> bool {
        self.process == Process::Exited
    }

    fn on_intent(&mut self, intent: Intent, out: &mut Vec<Output>) {
        let writable = self.process == Process::Running;
        match intent {
            Intent::SendTurn { id, text } => {
                let line = wire::user_line(&id.0, &text);
                self.request(IntentRef::Turn(id), writable, line, out);
            }
            Intent::Interrupt { id } => {
                let line = wire::interrupt_line(&id.0);
                self.request(IntentRef::Interrupt(id), writable, line, out);
            }
            Intent::Answer { ask, decision } => {
                let key = IntentRef::Answer(ask.clone());
                match self.asks.get(&ask) {
                    Some(open) => {
                        let line = wire::answer_line(&ask.0, &decision, &open.input);
                        self.request(key, writable, line, out);
                    }
                    None => report(out, key, IntentState::NotSent),
                }
            }
            Intent::End => {
                if writable {
                    out.push(Output::Holder(HolderAction::Control(Control::CloseStdin)));
                }
            }
        }
    }

    /// An intent is written at most once; asking again reports where it stands. For an
    /// answer this means one per ask, which is also all Claude takes.
    fn request(&mut self, key: IntentRef, writable: bool, line: String, out: &mut Vec<Output>) {
        match self.intents.get(&key) {
            Some(Progress::Reported(state)) => report(out, key, *state),
            Some(Progress::Requested) => {}
            None if writable => {
                self.intents.insert(key, Progress::Requested);
                out.push(Output::Holder(HolderAction::WriteLine(line)));
            }
            None => self.settle(key, IntentState::NotSent, out),
        }
    }

    fn on_restarted(&mut self, pending: Vec<IntentRef>, out: &mut Vec<Output>) {
        for key in pending {
            match self.intents.get(&key) {
                None | Some(Progress::Requested) if matches!(key, IntentRef::Answer(_)) => {
                    // No answer occupied this Claude request ID. A new daemon intent may use it.
                    self.intents.remove(&key);
                    report(out, key, IntentState::NotSent);
                }
                None | Some(Progress::Requested) => self.settle(key, IntentState::NotSent, out),
                Some(Progress::Reported(state)) => report(out, key, *state),
            }
        }
    }

    fn on_record(&mut self, record: LogRecord, out: &mut Vec<Output>) {
        match record {
            LogRecord::Stdout(line) => self.on_stdout(&line, out),
            LogRecord::Input(line) => self.on_input(&line, out),
            LogRecord::TruncatedStdout { original_bytes } => {
                self.finish_response(out);
                self.turn = None;
                let intents = std::mem::take(&mut self.awaiting_result);
                if !intents.is_empty() {
                    event(
                        out,
                        HarnessEvent::TurnEnded {
                            outcome: TurnOutcome::Error,
                            intents: intents.into_iter().collect(),
                            usage: Usage::default(),
                            cost_usd: None,
                            final_text: None,
                            reason: Some(format!(
                                "Claude stdout line truncated by holder (1 MiB cap; {original_bytes} bytes)"
                            )),
                        },
                    );
                }
            }
            LogRecord::Stderr(_) => {}
            LogRecord::Control(Control::CloseStdin) => {
                if self.process == Process::Running {
                    self.process = Process::StdinClosed;
                }
            }
            LogRecord::Control(Control::Signal { .. } | Control::Stop) => {}
            LogRecord::Exit(exit) => self.on_exit(exit, out),
        }
    }

    fn on_input(&mut self, line: &str, out: &mut Vec<Output>) {
        let line = match wire::parse::<InLine>(line) {
            Parsed::Line(line) => line,
            Parsed::Unknown => return self.ignored.unknown += 1,
            Parsed::Malformed => return self.ignored.malformed += 1,
        };
        let key = match line {
            InLine::User { uuid: Some(uuid) } => IntentRef::Turn(IntentId(uuid)),
            InLine::ControlRequest(request) if request.request.subtype == "interrupt" => {
                IntentRef::Interrupt(IntentId(request.request_id))
            }
            InLine::ControlResponse(response) => {
                IntentRef::Answer(AskId(response.response.request_id))
            }
            _ => return,
        };
        if matches!(self.intents.get(&key), None | Some(Progress::Requested)) {
            if let IntentRef::Turn(id) = &key {
                self.awaiting_result.insert(id.clone());
            }
            let state = if matches!(&key, IntentRef::Answer(ask) if !self.asks.contains_key(ask)) {
                IntentState::Unknown
            } else {
                IntentState::Sent
            };
            self.settle(key, state, out);
        }
    }

    fn on_stdout(&mut self, line: &str, out: &mut Vec<Output>) {
        let line = match wire::parse::<OutLine>(line) {
            Parsed::Line(line) => line,
            Parsed::Unknown => return self.ignored.unknown += 1,
            Parsed::Malformed => return self.ignored.malformed += 1,
        };
        match line {
            OutLine::System(system) => {
                self.bind(system.session_id, out);
                if system.subtype.as_deref() == Some("status")
                    && let Some(turn) = &mut self.turn
                {
                    turn.compacting = system.status.as_deref() == Some("compacting");
                }
            }
            OutLine::CommandLifecycle(lifecycle) => {
                let id = IntentId(lifecycle.command_uuid);
                match lifecycle.state.as_str() {
                    "queued" => {
                        let key = IntentRef::Turn(id);
                        if self.intents.get(&key) == Some(&Progress::Reported(IntentState::Sent)) {
                            self.settle(key, IntentState::Accepted, out);
                        }
                    }
                    "started" => match &mut self.turn {
                        Some(turn) => turn.intents.push(id),
                        None => {
                            self.turn = Some(Turn {
                                intents: vec![id.clone()],
                                phase: Phase::Generating,
                                compacting: false,
                                response: None,
                            });
                            event(out, HarnessEvent::TurnStarted { intent: Some(id) });
                            let phase = Phase::Generating;
                            event(out, HarnessEvent::Phase { phase });
                        }
                    },
                    _ => {}
                }
            }
            OutLine::StreamEvent(stream) => {
                if stream.parent_tool_use_id.is_some() {
                    return;
                }
                match stream.event {
                    StreamEventBody::MessageStart {
                        message: Some(message),
                    } => {
                        if let Some(id) = message.id {
                            self.update_response(id, Usage::from(message.usage), out);
                        }
                    }
                    StreamEventBody::ContentBlockDelta { delta } => match delta {
                        StreamDelta::TextDelta { text } if !text.is_empty() => {
                            if let Some(response) =
                                self.turn.as_mut().and_then(|turn| turn.response.as_mut())
                            {
                                response.streamed_text = true;
                            }
                            event(
                                out,
                                HarnessEvent::Stream {
                                    kind: StreamKind::Text,
                                    text,
                                },
                            );
                        }
                        StreamDelta::ThinkingDelta { thinking } if !thinking.is_empty() => {
                            if let Some(response) =
                                self.turn.as_mut().and_then(|turn| turn.response.as_mut())
                            {
                                response.streamed_reasoning = true;
                            }
                            event(
                                out,
                                HarnessEvent::Stream {
                                    kind: StreamKind::Reasoning,
                                    text: thinking,
                                },
                            );
                        }
                        StreamDelta::TextDelta { .. }
                        | StreamDelta::ThinkingDelta { .. }
                        | StreamDelta::InputJsonDelta
                        | StreamDelta::SignatureDelta
                        | StreamDelta::Other => {}
                    },
                    StreamEventBody::MessageDelta { usage: Some(usage) } => {
                        if let Some(response) =
                            self.turn.as_mut().and_then(|turn| turn.response.as_mut())
                        {
                            response.usage = Usage::from(usage);
                        }
                    }
                    StreamEventBody::MessageStart { message: None }
                    | StreamEventBody::ContentBlockStart
                    | StreamEventBody::ContentBlockStop
                    | StreamEventBody::MessageDelta { usage: None }
                    | StreamEventBody::MessageStop
                    | StreamEventBody::Other => {}
                }
            }
            OutLine::Assistant(assistant) => {
                let message = assistant.message;
                if let Some(id) = message.id.clone() {
                    self.update_response(id, Usage::from(message.usage), out);
                }
                if assistant.parent_tool_use_id.is_none() {
                    let (skip_text, skip_reasoning) = match (&self.turn, &message.id) {
                        (
                            Some(Turn {
                                response: Some(response),
                                ..
                            }),
                            Some(id),
                        ) if response.id == *id => {
                            (response.streamed_text, response.streamed_reasoning)
                        }
                        _ => (false, false),
                    };
                    for block in message.content {
                        assistant_block(block, skip_text, skip_reasoning, out);
                    }
                }
            }
            OutLine::User(user) => {
                let Some(Content::Blocks(blocks)) = user.message.content else {
                    return;
                };
                for block in blocks {
                    if let Block::ToolResult {
                        tool_use_id,
                        is_error,
                    } = block
                    {
                        self.finish_response(out);
                        self.close_ask_for_tool(&tool_use_id, out);
                        if user.parent_tool_use_id.is_none() {
                            let is_error = is_error.unwrap_or(false);
                            event(
                                out,
                                HarnessEvent::ToolEnd {
                                    tool_use_id,
                                    is_error,
                                },
                            );
                        }
                    }
                }
            }
            OutLine::ControlRequest(request) => {
                if request.request.subtype != "can_use_tool" {
                    return self.ignored.unknown += 1;
                }
                let body = request.request;
                let ask = Ask {
                    id: AskId(request.request_id),
                    tool_use_id: body.tool_use_id,
                    tool_name: body.tool_name.unwrap_or_default(),
                    input: body.input,
                    description: body.description,
                };
                self.asks.insert(ask.id.clone(), ask.clone());
                event(out, HarnessEvent::AskOpened { ask });
            }
            OutLine::ControlCancelRequest(cancel) => {
                self.close_ask(&AskId(cancel.request_id), AskClosed::Withdrawn, out);
            }
            OutLine::ControlResponse(response) => {
                let key = IntentRef::Interrupt(IntentId(response.response.request_id));
                if self.intents.get(&key) == Some(&Progress::Reported(IntentState::Sent)) {
                    self.settle(key, IntentState::Accepted, out);
                }
            }
            OutLine::Result(result) => {
                self.bind(result.session_id, out);
                self.finish_response(out);
                let outcome = if result
                    .terminal_reason
                    .as_deref()
                    .is_some_and(|reason| reason.starts_with("aborted"))
                {
                    TurnOutcome::Interrupted
                } else if result.is_error || result.subtype.as_deref() != Some("success") {
                    TurnOutcome::Error
                } else {
                    TurnOutcome::Ok
                };
                let started = self.turn.take().map(|turn| turn.intents);
                let intents = if result.user_message_uuids.is_empty() {
                    started.unwrap_or_default()
                } else {
                    result
                        .user_message_uuids
                        .into_iter()
                        .map(IntentId)
                        .collect()
                };
                for id in &intents {
                    self.awaiting_result.remove(id);
                }
                let usage = Usage::from(result.usage);
                let cost_usd = result
                    .model_usage_since_last_result
                    .map(|models| models.values().map(|model| model.cost_usd).sum());
                self.totals.turns += 1;
                self.totals.usage += usage;
                match cost_usd {
                    Some(cost) => self.totals.cost_usd += cost,
                    None => self.totals.unpriced_turns += 1,
                }
                event(
                    out,
                    HarnessEvent::TurnEnded {
                        outcome,
                        intents,
                        usage,
                        cost_usd,
                        final_text: result.result,
                        reason: None,
                    },
                );
            }
            OutLine::RateLimitEvent => {}
            OutLine::Other => self.ignored.unknown += 1,
        }
        self.update_phase(out);
    }

    fn on_exit(&mut self, exit: Exit, out: &mut Vec<Output>) {
        if let Some(turn) = self.turn.take() {
            event(
                out,
                HarnessEvent::TurnEnded {
                    outcome: TurnOutcome::Error,
                    intents: turn.intents,
                    usage: Usage::default(),
                    cost_usd: None,
                    final_text: None,
                    reason: Some("harness exited before reporting a result".into()),
                },
            );
        }
        let asks: Vec<AskId> = self.asks.keys().cloned().collect();
        for ask in asks {
            self.close_ask(&ask, AskClosed::HarnessExited, out);
        }
        let pending: Vec<(IntentRef, Progress)> = self
            .intents
            .iter()
            .filter(|(_, progress)| {
                matches!(
                    progress,
                    Progress::Requested | Progress::Reported(IntentState::Sent)
                )
            })
            .map(|(key, progress)| (key.clone(), *progress))
            .collect();
        for (key, progress) in pending {
            // The exit record is the log's last: a line not in it was never written.
            let state = match progress {
                Progress::Requested => IntentState::NotSent,
                _ => IntentState::Unknown,
            };
            self.settle(key, state, out);
        }
        self.process = Process::Exited;
        event(out, HarnessEvent::HarnessExited { exit });
    }

    fn bind(&mut self, session_id: Option<String>, out: &mut Vec<Output>) {
        if let Some(id) = session_id.filter(|id| !id.is_empty())
            && self.native_id.as_ref() != Some(&id)
        {
            self.native_id = Some(id.clone());
            event(out, HarnessEvent::NativeBound { native_id: id });
        }
    }

    fn update_response(&mut self, id: String, usage: Usage, out: &mut Vec<Output>) {
        if let Some(turn) = &mut self.turn {
            match &mut turn.response {
                Some(current) if current.id == id => current.usage = usage,
                _ => {
                    let next = Response {
                        id,
                        usage,
                        streamed_text: false,
                        streamed_reasoning: false,
                    };
                    if let Some(previous) = turn.response.replace(next) {
                        event(
                            out,
                            HarnessEvent::ResponseCompleted {
                                usage: previous.usage,
                            },
                        );
                    }
                }
            }
        }
    }

    fn finish_response(&mut self, out: &mut Vec<Output>) {
        if let Some(response) = self.turn.as_mut().and_then(|turn| turn.response.take()) {
            event(
                out,
                HarnessEvent::ResponseCompleted {
                    usage: response.usage,
                },
            );
        }
    }

    fn close_ask_for_tool(&mut self, tool_use_id: &str, out: &mut Vec<Output>) {
        let ask = self
            .asks
            .values()
            .find(|ask| ask.tool_use_id.as_deref() == Some(tool_use_id))
            .map(|ask| ask.id.clone());
        if let Some(ask) = ask {
            self.close_ask(&ask, AskClosed::Answered, out);
        }
    }

    fn close_ask(&mut self, ask: &AskId, reason: AskClosed, out: &mut Vec<Output>) {
        if self.asks.remove(ask).is_none() {
            return;
        }
        let key = IntentRef::Answer(ask.clone());
        if self.intents.get(&key) == Some(&Progress::Reported(IntentState::Sent)) {
            let state = match reason {
                AskClosed::Answered => IntentState::Accepted,
                AskClosed::Withdrawn | AskClosed::HarnessExited => IntentState::Unknown,
            };
            self.settle(key, state, out);
        }
        event(
            out,
            HarnessEvent::AskClosed {
                ask_id: ask.clone(),
                reason,
            },
        );
    }

    fn update_phase(&mut self, out: &mut Vec<Output>) {
        let waiting = !self.asks.is_empty();
        if let Some(turn) = &mut self.turn {
            let phase = if turn.compacting {
                Phase::Compacting
            } else if waiting {
                Phase::Waiting
            } else {
                Phase::Generating
            };
            if phase != turn.phase {
                turn.phase = phase;
                event(out, HarnessEvent::Phase { phase });
            }
        }
    }

    fn settle(&mut self, key: IntentRef, state: IntentState, out: &mut Vec<Output>) {
        self.intents.insert(key.clone(), Progress::Reported(state));
        report(out, key, state);
    }
}

fn assistant_block(block: Block, skip_text: bool, skip_reasoning: bool, out: &mut Vec<Output>) {
    match block {
        Block::Text { text } if !skip_text && !text.is_empty() => event(
            out,
            HarnessEvent::Stream {
                kind: StreamKind::Text,
                text,
            },
        ),
        Block::Thinking { thinking } if !skip_reasoning && !thinking.is_empty() => event(
            out,
            HarnessEvent::Stream {
                kind: StreamKind::Reasoning,
                text: thinking,
            },
        ),
        Block::ToolUse { id, name, input } => event(
            out,
            HarnessEvent::ToolStart {
                tool_use_id: id,
                name,
                input,
            },
        ),
        _ => {}
    }
}

fn event(out: &mut Vec<Output>, event: HarnessEvent) {
    out.push(Output::Event(event));
}

fn report(out: &mut Vec<Output>, intent: IntentRef, state: IntentState) {
    out.push(Output::Intent { intent, state });
}
