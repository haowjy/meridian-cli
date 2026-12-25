use std::collections::BTreeSet;

use super::CodexSessionConfig;
use super::wire::{self, IncomingMessage, ItemInfo, Notification, Parsed, RpcResponse};
use crate::{
    Control, Exit, HarnessEvent, HolderAction, Input, Intent, IntentId, IntentRef, IntentState,
    LogRecord, Output, Phase, StdioMachine, StreamKind, Totals, TurnOutcome, Usage,
};

/// `codex app-server --stdio` NDJSON JSON-RPC state machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    config: CodexSessionConfig,
    process: Process,
    next_rpc_id: u64,
    handshake: Handshake,
    pending_interrupt_rpcs: BTreeSet<u64>,
    queued_turn: Option<QueuedTurn>,
    active_turn: Option<ActiveTurn>,
    thread_usage_total: Usage,
    totals: Totals,
    ignored: Ignored,
    /// Under lockdown, the configured MCP servers outside `config.mcp_servers`.
    disabled_mcp_servers: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Process {
    #[default]
    Running,
    StdinClosed,
    Exited,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Handshake {
    #[default]
    Idle,
    Initializing {
        rpc_id: u64,
    },
    Initialized,
    ReadingConfig {
        rpc_id: u64,
    },
    StartingThread {
        rpc_id: u64,
        is_resume: bool,
    },
    Ready {
        thread_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct QueuedTurn {
    id: IntentId,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveTurn {
    intent_id: IntentId,
    start_rpc_id: u64,
    turn_id: Option<String>,
    interrupt_pending: Option<IntentId>,
    accumulated_text: String,
    streamed_item_ids: BTreeSet<String>,
    start_thread_usage: Usage,
    last_usage: Option<Usage>,
}

/// Lines read and not understood. Neither kind stops the machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ignored {
    pub unknown: u64,
    pub malformed: u64,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new(CodexSessionConfig::default())
    }
}

impl StdioMachine for Machine {
    fn step(mut self, input: Input) -> (Self, Vec<Output>) {
        let mut out = Vec::new();
        match input {
            Input::Log(record) => self.on_record(record, &mut out),
            Input::Intent(intent) => self.on_intent(intent, &mut out),
            Input::Restarted { pending } => {
                for intent in pending {
                    report(&mut out, intent, IntentState::Unknown);
                }
            }
        }
        (self, out)
    }
}

impl Machine {
    pub fn new(config: CodexSessionConfig) -> Self {
        Self {
            config,
            process: Process::Running,
            next_rpc_id: 1,
            handshake: Handshake::Idle,
            pending_interrupt_rpcs: BTreeSet::new(),
            queued_turn: None,
            active_turn: None,
            thread_usage_total: Usage::default(),
            totals: Totals::default(),
            ignored: Ignored::default(),
            disabled_mcp_servers: Vec::new(),
        }
    }

    pub fn native_id(&self) -> Option<&str> {
        match &self.handshake {
            Handshake::Ready { thread_id } => Some(thread_id.as_str()),
            _ => None,
        }
    }

    pub fn turn_active(&self) -> bool {
        self.active_turn.is_some() || self.queued_turn.is_some()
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

    fn alloc_rpc_id(&mut self) -> u64 {
        let id = self.next_rpc_id;
        self.next_rpc_id = self.next_rpc_id.saturating_add(1);
        id
    }

    fn on_intent(&mut self, intent: Intent, out: &mut Vec<Output>) {
        let writable = self.process == Process::Running;
        match intent {
            Intent::SendTurn { id, text } => {
                if !writable || self.queued_turn.is_some() || self.active_turn.is_some() {
                    report(out, IntentRef::Turn(id), IntentState::NotSent);
                    return;
                }
                match &self.handshake {
                    Handshake::Idle => {
                        self.queued_turn = Some(QueuedTurn { id, text });
                        let rpc_id = self.alloc_rpc_id();
                        self.handshake = Handshake::Initializing { rpc_id };
                        write_line(
                            out,
                            wire::initialize_request(
                                rpc_id,
                                &self.config.client_name,
                                &self.config.client_version,
                            ),
                        );
                    }
                    Handshake::Initialized => {
                        self.queued_turn = Some(QueuedTurn { id, text });
                        self.open_thread(out);
                    }
                    Handshake::Initializing { .. }
                    | Handshake::ReadingConfig { .. }
                    | Handshake::StartingThread { .. } => {
                        self.queued_turn = Some(QueuedTurn { id, text });
                    }
                    Handshake::Ready { thread_id } => {
                        let thread_id = thread_id.clone();
                        self.dispatch_turn(&thread_id, id, text, out);
                    }
                }
            }
            Intent::Interrupt { id } => {
                if !writable {
                    report(out, IntentRef::Interrupt(id), IntentState::NotSent);
                    return;
                }
                if let Some(queued) = self.queued_turn.take() {
                    report(out, IntentRef::Interrupt(id), IntentState::Accepted);
                    event(
                        out,
                        HarnessEvent::TurnEnded {
                            outcome: TurnOutcome::Interrupted,
                            intents: vec![queued.id],
                            usage: Usage::default(),
                            cost_usd: None,
                            final_text: None,
                            reason: None,
                        },
                    );
                } else if let Handshake::Ready { thread_id } = self.handshake.clone() {
                    if let Some(turn) = self.active_turn.as_mut() {
                        if let Some(turn_id) = turn.turn_id.clone() {
                            let rpc_id = self.alloc_rpc_id();
                            self.pending_interrupt_rpcs.insert(rpc_id);
                            write_line(
                                out,
                                wire::turn_interrupt_request(rpc_id, &thread_id, &turn_id),
                            );
                            report(out, IntentRef::Interrupt(id), IntentState::Sent);
                        } else {
                            // Wait for `turn/start` response or `turn/started` to supply `turnId`.
                            if let Some(prev_id) = turn.interrupt_pending.replace(id) {
                                report(out, IntentRef::Interrupt(prev_id), IntentState::NotSent);
                            }
                        }
                    } else {
                        report(out, IntentRef::Interrupt(id), IntentState::NotSent);
                    }
                } else {
                    report(out, IntentRef::Interrupt(id), IntentState::NotSent);
                }
            }
            Intent::Answer { ask, .. } => {
                // Codex approvals and elicitations are answered synchronously by policy.
                report(out, IntentRef::Answer(ask), IntentState::NotSent);
            }
            Intent::End => {
                if writable {
                    out.push(Output::Holder(HolderAction::Control(Control::CloseStdin)));
                }
            }
        }
    }

    fn on_record(&mut self, record: LogRecord, out: &mut Vec<Output>) {
        match record {
            LogRecord::Stdout(line) => self.on_stdout(&line, out),
            LogRecord::TruncatedStdout { original_bytes } => {
                let reason = format!(
                    "Codex stdout line truncated by holder (1 MiB cap; {original_bytes} bytes)"
                );
                self.fail_inflight_turn(reason, out);
            }
            LogRecord::Stderr(_) | LogRecord::Input(_) => {}
            LogRecord::Control(Control::CloseStdin) => {
                if self.process == Process::Running {
                    self.process = Process::StdinClosed;
                }
            }
            LogRecord::Control(Control::Signal { .. } | Control::Stop) => {}
            LogRecord::Exit(exit) => self.on_exit(exit, out),
        }
    }

    fn on_stdout(&mut self, line: &str, out: &mut Vec<Output>) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let msg = match wire::parse_incoming(trimmed) {
            Parsed::Line(msg) => msg,
            Parsed::Unknown => {
                self.ignored.unknown += 1;
                return;
            }
            Parsed::Malformed => {
                self.ignored.malformed += 1;
                return;
            }
        };

        match msg {
            IncomingMessage::Response(resp) => self.on_response(resp, out),
            IncomingMessage::McpElicitationRequest { id, server_name } => {
                if self.process == Process::Running {
                    if self.own_mcp_server(&server_name) {
                        write_line(out, wire::elicitation_accept_response(&id));
                    } else {
                        write_line(out, wire::elicitation_decline_response(&id));
                    }
                }
            }
            IncomingMessage::ApprovalRequest { id, .. } => {
                if self.process == Process::Running {
                    write_line(out, wire::approval_decline_response(&id));
                }
            }
            IncomingMessage::OtherRequest { id, .. } => {
                self.ignored.unknown += 1;
                if self.process == Process::Running {
                    write_line(out, wire::method_not_found_response(&id));
                }
            }
            IncomingMessage::Notification { thread_id, notif } => {
                if thread_id.is_none_or(|id| self.owns_thread(&id)) {
                    self.on_notification(notif, out);
                }
            }
            IncomingMessage::OtherNotification => {
                self.ignored.unknown += 1;
            }
        }
    }

    fn on_response(&mut self, resp: RpcResponse, out: &mut Vec<Output>) {
        let Some(resp_id) = resp.id.as_u64() else {
            self.ignored.unknown += 1;
            return;
        };

        if self.pending_interrupt_rpcs.remove(&resp_id) {
            return;
        }

        match self.handshake.clone() {
            Handshake::Initializing { rpc_id } if rpc_id == resp_id => {
                if let Some(err) = resp.error {
                    self.handshake = Handshake::Idle;
                    self.fail_inflight_turn(
                        format!("Codex initialize failed ({}): {}", err.code, err.message),
                        out,
                    );
                    return;
                }
                write_line(out, wire::initialized_notification());
                self.open_thread(out);
                return;
            }
            Handshake::ReadingConfig { rpc_id } if rpc_id == resp_id => {
                let configured = match (resp.result, resp.error) {
                    (_, Some(err)) => Err(format!("({}): {}", err.code, err.message)),
                    (result, None) => result
                        .as_ref()
                        .and_then(wire::parse_configured_mcp_servers)
                        .ok_or_else(|| ": no settings in the reply".to_owned()),
                };
                match configured {
                    Ok(mut servers) => {
                        servers.retain(|name| !self.own_mcp_server(name));
                        self.disabled_mcp_servers = servers;
                        self.send_thread_open(out);
                    }
                    Err(why) => {
                        self.handshake = Handshake::Initialized;
                        self.fail_inflight_turn(format!("Codex config/read failed {why}"), out);
                    }
                }
                return;
            }
            Handshake::StartingThread { rpc_id, is_resume } if rpc_id == resp_id => {
                if let Some(err) = resp.error {
                    if is_resume {
                        // Fall back automatically from thread/resume to thread/start.
                        self.send_thread_start(out);
                    } else {
                        self.handshake = Handshake::Initialized;
                        self.fail_inflight_turn(
                            format!("Codex thread/start failed ({}): {}", err.code, err.message),
                            out,
                        );
                    }
                    return;
                }

                let result = resp.result.unwrap_or_default();
                let thread_id = wire::parse_thread_id(&result).or_else(|| {
                    if is_resume {
                        self.config.resume_thread_id.clone()
                    } else {
                        None
                    }
                });
                let Some(thread_id) = thread_id else {
                    self.handshake = Handshake::Initialized;
                    self.fail_inflight_turn(
                        "Codex thread creation returned no thread.id".into(),
                        out,
                    );
                    return;
                };

                event(
                    out,
                    HarnessEvent::NativeBound {
                        native_id: thread_id.clone(),
                    },
                );
                self.handshake = Handshake::Ready {
                    thread_id: thread_id.clone(),
                };
                if let Some(queued) = self.queued_turn.take() {
                    self.dispatch_turn(&thread_id, queued.id, queued.text, out);
                }
                return;
            }
            _ => {}
        }

        if let Some(turn) = self.active_turn.as_ref()
            && turn.start_rpc_id == resp_id
        {
            if let Some(err) = resp.error {
                let turn = self.active_turn.take().expect("checked above");
                let usage = turn.last_usage.unwrap_or_default();
                self.finish_active_turn(
                    turn,
                    TurnOutcome::Error,
                    usage,
                    false,
                    Some(format!(
                        "Codex turn/start failed ({}): {}",
                        err.code, err.message
                    )),
                    out,
                );
                return;
            }

            if let Some(turn_id) = resp.result.as_ref().and_then(wire::parse_turn_id) {
                self.bind_active_turn_id(turn_id, out);
            }
            return;
        }

        self.ignored.unknown += 1;
    }

    fn bind_active_turn_id(&mut self, turn_id: String, out: &mut Vec<Output>) {
        let pending_interrupt = if let Some(turn) = self.active_turn.as_mut() {
            if turn.turn_id.is_none() {
                turn.turn_id = Some(turn_id.clone());
            }
            turn.interrupt_pending.take()
        } else {
            None
        };

        if let Some(int_id) = pending_interrupt {
            if self.process == Process::Running
                && let Handshake::Ready { thread_id } = self.handshake.clone()
            {
                let rpc_id = self.alloc_rpc_id();
                self.pending_interrupt_rpcs.insert(rpc_id);
                write_line(
                    out,
                    wire::turn_interrupt_request(rpc_id, &thread_id, &turn_id),
                );
                report(out, IntentRef::Interrupt(int_id), IntentState::Sent);
            } else {
                report(out, IntentRef::Interrupt(int_id), IntentState::NotSent);
            }
        }
    }

    fn send_thread_start(&mut self, out: &mut Vec<Output>) {
        let next_id = self.alloc_rpc_id();
        self.handshake = Handshake::StartingThread {
            rpc_id: next_id,
            is_resume: false,
        };
        write_line(
            out,
            wire::thread_start_request(next_id, self.thread_settings()),
        );
    }

    fn own_mcp_server(&self, name: &str) -> bool {
        self.config.mcp_servers.iter().any(|s| s.name == name)
    }

    /// Resumes or starts the thread, first learning which MCP servers a lockdown has to
    /// switch off: Codex merges configuration, so no launch flag can replace the user's list.
    fn open_thread(&mut self, out: &mut Vec<Output>) {
        if self.config.lockdown {
            let rpc_id = self.alloc_rpc_id();
            self.handshake = Handshake::ReadingConfig { rpc_id };
            write_line(out, wire::config_read_request(rpc_id, &self.config.cwd));
        } else {
            self.send_thread_open(out);
        }
    }

    fn send_thread_open(&mut self, out: &mut Vec<Output>) {
        let resume_id = self.config.resume_thread_id.clone();
        let Some(resume_id) = resume_id.filter(|id| !id.is_empty()) else {
            self.send_thread_start(out);
            return;
        };
        let rpc_id = self.alloc_rpc_id();
        self.handshake = Handshake::StartingThread {
            rpc_id,
            is_resume: true,
        };
        write_line(
            out,
            wire::thread_resume_request(rpc_id, &resume_id, self.thread_settings()),
        );
    }

    fn thread_settings(&self) -> wire::ThreadSettings<'_> {
        wire::ThreadSettings {
            cwd: &self.config.cwd,
            model: self.config.model.as_deref(),
            base_instructions: self.config.base_instructions.as_deref(),
            mcp_servers: &self.config.mcp_servers,
            disabled_mcp_servers: &self.disabled_mcp_servers,
            lockdown: self.config.lockdown,
        }
    }

    fn dispatch_turn(
        &mut self,
        thread_id: &str,
        intent_id: IntentId,
        text: String,
        out: &mut Vec<Output>,
    ) {
        let rpc_id = self.alloc_rpc_id();
        self.active_turn = Some(ActiveTurn {
            intent_id: intent_id.clone(),
            start_rpc_id: rpc_id,
            turn_id: None,
            interrupt_pending: None,
            accumulated_text: String::new(),
            streamed_item_ids: BTreeSet::new(),
            start_thread_usage: self.thread_usage_total,
            last_usage: None,
        });
        event(
            out,
            HarnessEvent::TurnStarted {
                intent: Some(intent_id.clone()),
            },
        );
        event(
            out,
            HarnessEvent::Phase {
                phase: Phase::Generating,
            },
        );
        report(out, IntentRef::Turn(intent_id), IntentState::Sent);
        write_line(
            out,
            wire::turn_start_request(
                rpc_id,
                thread_id,
                &text,
                self.config.model.as_deref(),
                self.config.effort.as_deref(),
                self.config.lockdown,
            ),
        );
    }

    /// Whether `thread_id` is this session's thread: the bound thread once ready, or the
    /// thread being resumed while `thread/resume` replays it. Subagent threads the model
    /// spawns report on the same connection and must not touch this turn or its usage.
    fn owns_thread(&self, thread_id: &str) -> bool {
        match &self.handshake {
            Handshake::Ready { thread_id: own } => own == thread_id,
            Handshake::StartingThread {
                is_resume: true, ..
            } => self.config.resume_thread_id.as_deref() == Some(thread_id),
            _ => false,
        }
    }

    fn on_notification(&mut self, notif: Notification, out: &mut Vec<Output>) {
        // Track cumulative thread usage even outside an active turn (e.g. during
        // `thread/resume` replay) so the next turn's delta starts from the resumed total.
        if let Notification::TokenUsageUpdated {
            total: Some(total), ..
        } = &notif
        {
            self.thread_usage_total = *total;
        }
        // Drop updates outside an active turn so `thread/resume` history replay never leaks.
        if self.active_turn.is_none() {
            return;
        }
        match notif {
            Notification::TurnStarted { turn_id } => {
                if let Some(tid) = turn_id {
                    self.bind_active_turn_id(tid, out);
                }
            }
            Notification::AgentMessageDelta { item_id, delta } if !delta.is_empty() => {
                if let Some(turn) = self.active_turn.as_mut() {
                    if let Some(id) = item_id {
                        turn.streamed_item_ids.insert(id);
                    }
                    turn.accumulated_text.push_str(&delta);
                }
                event(
                    out,
                    HarnessEvent::Stream {
                        kind: StreamKind::Text,
                        text: delta,
                    },
                );
            }
            Notification::ReasoningDelta { delta } if !delta.is_empty() => {
                event(
                    out,
                    HarnessEvent::Stream {
                        kind: StreamKind::Reasoning,
                        text: delta,
                    },
                );
            }
            Notification::ItemStarted(ItemInfo::Tool {
                id, name, input, ..
            }) => {
                event(
                    out,
                    HarnessEvent::ToolStart {
                        tool_use_id: id,
                        name,
                        input,
                    },
                );
            }
            Notification::ItemCompleted(ItemInfo::Tool { id, is_error, .. }) => {
                event(
                    out,
                    HarnessEvent::ToolEnd {
                        tool_use_id: id,
                        is_error,
                    },
                );
            }
            Notification::ItemCompleted(ItemInfo::AgentMessage { id, text })
                if !text.is_empty() =>
            {
                let already_streamed = self
                    .active_turn
                    .as_ref()
                    .is_some_and(|t| !id.is_empty() && t.streamed_item_ids.contains(&id));
                if !already_streamed {
                    if let Some(turn) = self.active_turn.as_mut() {
                        turn.accumulated_text.push_str(&text);
                    }
                    event(
                        out,
                        HarnessEvent::Stream {
                            kind: StreamKind::Text,
                            text,
                        },
                    );
                }
            }
            Notification::TokenUsageUpdated { total, last } => {
                if let Some(total) = total {
                    if let Some(turn) = self.active_turn.as_mut() {
                        let delta = usage_delta(total, turn.start_thread_usage);
                        turn.last_usage = Some(delta);
                    }
                    self.thread_usage_total = total;
                } else if let Some(last) = last
                    && let Some(turn) = self.active_turn.as_mut()
                {
                    turn.last_usage = Some(last);
                }
            }
            Notification::TurnCompleted {
                turn_id,
                status,
                error_message,
                usage,
            } => {
                let other_turn = self.active_turn.as_ref().is_some_and(
                    |turn| matches!((&turn.turn_id, &turn_id), (Some(own), Some(id)) if own != id),
                );
                if other_turn {
                    return;
                }
                let Some(turn) = self.active_turn.take() else {
                    return;
                };
                let (outcome, reason) = match status.as_str() {
                    "completed" => (TurnOutcome::Ok, None),
                    "interrupted" => (TurnOutcome::Interrupted, None),
                    "failed" => (
                        TurnOutcome::Error,
                        Some(error_message.unwrap_or_else(|| "Codex turn failed".into())),
                    ),
                    other => (
                        TurnOutcome::Error,
                        Some(
                            error_message
                                .unwrap_or_else(|| format!("Codex turn ended with status {other}")),
                        ),
                    ),
                };
                let usage = turn.last_usage.or(usage).unwrap_or_default();
                let emit_response_completed = outcome != TurnOutcome::Error;
                self.finish_active_turn(turn, outcome, usage, emit_response_completed, reason, out);
            }
            Notification::AgentMessageDelta { .. }
            | Notification::ReasoningDelta { .. }
            | Notification::ItemStarted(_)
            | Notification::ItemCompleted(_)
            | Notification::Ignored => {}
        }
    }

    fn finish_active_turn(
        &mut self,
        turn: ActiveTurn,
        outcome: TurnOutcome,
        usage: Usage,
        emit_response_completed: bool,
        reason: Option<String>,
        out: &mut Vec<Output>,
    ) {
        if let Some(int_id) = turn.interrupt_pending {
            report(out, IntentRef::Interrupt(int_id), IntentState::NotSent);
        }
        let final_text = if turn.accumulated_text.is_empty() {
            None
        } else {
            Some(turn.accumulated_text)
        };
        self.totals.turns += 1;
        self.totals.usage += usage;
        self.totals.unpriced_turns += 1;
        if emit_response_completed {
            event(out, HarnessEvent::ResponseCompleted { usage });
        }
        event(
            out,
            HarnessEvent::TurnEnded {
                outcome,
                intents: vec![turn.intent_id],
                usage,
                cost_usd: None,
                final_text,
                reason,
            },
        );
    }

    fn on_exit(&mut self, exit: Exit, out: &mut Vec<Output>) {
        self.fail_inflight_turn("Codex harness exited before reporting a result".into(), out);
        self.process = Process::Exited;
        event(out, HarnessEvent::HarnessExited { exit });
    }

    fn fail_inflight_turn(&mut self, reason: String, out: &mut Vec<Output>) {
        let mut intents = Vec::new();
        let mut final_text = None;
        if let Some(turn) = self.active_turn.take() {
            if let Some(int_id) = turn.interrupt_pending {
                report(out, IntentRef::Interrupt(int_id), IntentState::NotSent);
            }
            intents.push(turn.intent_id);
            if !turn.accumulated_text.is_empty() {
                final_text = Some(turn.accumulated_text);
            }
        }
        if let Some(queued) = self.queued_turn.take() {
            intents.push(queued.id);
        }
        if !intents.is_empty() {
            event(
                out,
                HarnessEvent::TurnEnded {
                    outcome: TurnOutcome::Error,
                    intents,
                    usage: Usage::default(),
                    cost_usd: None,
                    final_text,
                    reason: Some(reason),
                },
            );
        }
    }
}

fn usage_delta(current: Usage, baseline: Usage) -> Usage {
    Usage {
        input_tokens: current.input_tokens.saturating_sub(baseline.input_tokens),
        output_tokens: current.output_tokens.saturating_sub(baseline.output_tokens),
        cache_read_input_tokens: current
            .cache_read_input_tokens
            .saturating_sub(baseline.cache_read_input_tokens),
        cache_creation_input_tokens: current
            .cache_creation_input_tokens
            .saturating_sub(baseline.cache_creation_input_tokens),
    }
}

fn event(out: &mut Vec<Output>, event: HarnessEvent) {
    out.push(Output::Event(event));
}

fn write_line(out: &mut Vec<Output>, line: String) {
    out.push(Output::Holder(HolderAction::WriteLine(line)));
}

fn report(out: &mut Vec<Output>, intent: IntentRef, state: IntentState) {
    out.push(Output::Intent { intent, state });
}
