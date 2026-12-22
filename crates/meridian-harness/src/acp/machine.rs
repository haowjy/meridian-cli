use std::collections::BTreeSet;

use super::AcpSessionConfig;
use super::wire::{
    self, ConfigOption, IncomingMessage, Parsed, PermissionRequest, RpcResponse, SessionUpdate,
    is_mcp_tool_allowed,
};
use crate::{
    Control, Exit, HarnessEvent, HolderAction, Input, Intent, IntentId, IntentRef, IntentState,
    LogRecord, Output, Phase, StdioMachine, StreamKind, Totals, TurnOutcome, Usage,
};

/// Strict generic ACP v1 stdio state machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    config: AcpSessionConfig,
    process: Process,
    next_rpc_id: u64,
    handshake: Handshake,
    load_session_supported: bool,
    pending_initial_prompt: bool,
    pending_config_rpcs: BTreeSet<u64>,
    queued_turn: Option<QueuedTurn>,
    active_turn: Option<ActiveTurn>,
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Handshake {
    #[default]
    Idle,
    Initializing {
        rpc_id: u64,
    },
    Initialized,
    CreatingSession {
        rpc_id: u64,
        is_load: bool,
    },
    Configuring {
        session_id: String,
    },
    Ready {
        session_id: String,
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
    rpc_id: u64,
    accumulated_text: String,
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
        Self::new(AcpSessionConfig::default())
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
    pub fn new(config: AcpSessionConfig) -> Self {
        Self {
            config,
            process: Process::Running,
            next_rpc_id: 1,
            handshake: Handshake::Idle,
            load_session_supported: false,
            pending_initial_prompt: false,
            pending_config_rpcs: BTreeSet::new(),
            queued_turn: None,
            active_turn: None,
            totals: Totals::default(),
            ignored: Ignored::default(),
        }
    }

    pub fn native_id(&self) -> Option<&str> {
        match &self.handshake {
            Handshake::Configuring { session_id } | Handshake::Ready { session_id } => {
                Some(session_id.as_str())
            }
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
                        self.send_session_new(out);
                    }
                    Handshake::Initializing { .. }
                    | Handshake::CreatingSession { .. }
                    | Handshake::Configuring { .. } => {
                        self.queued_turn = Some(QueuedTurn { id, text });
                    }
                    Handshake::Ready { session_id } => {
                        let session_id = session_id.clone();
                        self.dispatch_prompt(&session_id, id, text, out);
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
                } else if let Handshake::Ready { session_id } = &self.handshake {
                    write_line(out, wire::session_cancel_notification(session_id));
                    report(out, IntentRef::Interrupt(id), IntentState::Sent);
                } else {
                    report(out, IntentRef::Interrupt(id), IntentState::NotSent);
                }
            }
            Intent::Answer { ask, .. } => {
                // ACP permissions are answered synchronously by the strict runner policy.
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
                    "ACP stdout line truncated by holder (1 MiB cap; {original_bytes} bytes)"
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
            IncomingMessage::PermissionRequest(req) => self.on_permission_request(req, out),
            IncomingMessage::MalformedPermissionRequest { id } => {
                self.ignored.unknown += 1;
                if self.process == Process::Running {
                    write_line(out, wire::permission_cancelled_response(&id));
                }
            }
            IncomingMessage::SessionUpdate(update) => self.on_session_update(update, out),
            IncomingMessage::OtherRequest { id, .. } => {
                self.ignored.unknown += 1;
                if self.process == Process::Running {
                    write_line(out, wire::method_not_found_response(&id));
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

        if self.pending_config_rpcs.remove(&resp_id) {
            if self.pending_config_rpcs.is_empty()
                && let Handshake::Configuring { session_id } = self.handshake.clone()
            {
                self.handshake = Handshake::Ready {
                    session_id: session_id.clone(),
                };
                if let Some(queued) = self.queued_turn.take() {
                    self.dispatch_prompt(&session_id, queued.id, queued.text, out);
                }
            }
            return;
        }

        match self.handshake.clone() {
            Handshake::Initializing { rpc_id } if rpc_id == resp_id => {
                if let Some(err) = resp.error {
                    self.handshake = Handshake::Idle;
                    self.fail_inflight_turn(
                        format!("ACP initialize failed ({}): {}", err.code, err.message),
                        out,
                    );
                    return;
                }
                let result = resp.result.unwrap_or_default();
                let init = wire::parse_initialize_result(&result);
                self.load_session_supported = init.load_session;
                write_line(out, wire::initialized_notification());

                if let Some(resume_id) = self
                    .config
                    .resume_session_id
                    .clone()
                    .filter(|id| !id.is_empty())
                    && self.load_session_supported
                {
                    let next_id = self.alloc_rpc_id();
                    self.handshake = Handshake::CreatingSession {
                        rpc_id: next_id,
                        is_load: true,
                    };
                    write_line(
                        out,
                        wire::session_load_request(
                            next_id,
                            &resume_id,
                            &self.config.cwd,
                            &self.config.mcp_servers,
                        ),
                    );
                } else {
                    self.send_session_new(out);
                }
                return;
            }
            Handshake::CreatingSession { rpc_id, is_load } if rpc_id == resp_id => {
                if let Some(err) = resp.error {
                    if is_load {
                        // Fall back automatically from session/load to session/new.
                        self.send_session_new(out);
                    } else {
                        self.handshake = Handshake::Initialized;
                        self.fail_inflight_turn(
                            format!("ACP session/new failed ({}): {}", err.code, err.message),
                            out,
                        );
                    }
                    return;
                }

                let result = resp.result.unwrap_or_default();
                let created = wire::parse_session_created_result(&result);
                let session_id = created.session_id.or_else(|| {
                    if is_load {
                        self.config.resume_session_id.clone()
                    } else {
                        None
                    }
                });
                let Some(session_id) = session_id else {
                    self.handshake = Handshake::Initialized;
                    self.fail_inflight_turn(
                        "ACP session creation returned no sessionId".into(),
                        out,
                    );
                    return;
                };

                self.pending_initial_prompt = !is_load
                    && self
                        .config
                        .initial_system_prompt
                        .as_deref()
                        .is_some_and(|s| !s.is_empty());

                event(
                    out,
                    HarnessEvent::NativeBound {
                        native_id: session_id.clone(),
                    },
                );

                if !created.models.is_empty() {
                    event(
                        out,
                        HarnessEvent::ModelsDiscovered {
                            models: created.models,
                            model_names: created.model_names,
                        },
                    );
                }

                self.apply_config_options(&session_id, &created.config_options, out);

                if self.pending_config_rpcs.is_empty() {
                    self.handshake = Handshake::Ready {
                        session_id: session_id.clone(),
                    };
                    if let Some(queued) = self.queued_turn.take() {
                        self.dispatch_prompt(&session_id, queued.id, queued.text, out);
                    }
                } else {
                    self.handshake = Handshake::Configuring { session_id };
                }
                return;
            }
            _ => {}
        }

        if let Some(turn) = self.active_turn.as_ref()
            && turn.rpc_id == resp_id
        {
            let turn = self.active_turn.take().expect("checked above");
            if let Some(err) = resp.error {
                let usage = turn.last_usage.unwrap_or_default();
                self.finish_active_turn(
                    turn,
                    TurnOutcome::Error,
                    usage,
                    false,
                    Some(format!(
                        "ACP session/prompt failed ({}): {}",
                        err.code, err.message
                    )),
                    out,
                );
                return;
            }

            let prompt_res = wire::parse_prompt_result(&resp.result.unwrap_or_default());
            let usage = prompt_res.usage.or(turn.last_usage).unwrap_or_default();
            let outcome = match prompt_res.stop_reason.as_deref() {
                Some("cancelled") => TurnOutcome::Interrupted,
                _ => TurnOutcome::Ok,
            };
            self.finish_active_turn(turn, outcome, usage, true, None, out);
            return;
        }

        self.ignored.unknown += 1;
    }

    fn send_session_new(&mut self, out: &mut Vec<Output>) {
        let next_id = self.alloc_rpc_id();
        self.handshake = Handshake::CreatingSession {
            rpc_id: next_id,
            is_load: false,
        };
        write_line(
            out,
            wire::session_new_request(
                next_id,
                &self.config.cwd,
                &self.config.mcp_servers,
                self.config.session_meta.as_ref(),
            ),
        );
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

    fn apply_config_options(
        &mut self,
        session_id: &str,
        config_options: &[ConfigOption],
        out: &mut Vec<Output>,
    ) {
        if let Some(model) = self.config.model.clone() {
            let matching = config_options
                .iter()
                .find(|opt| opt.id == "model" || opt.category.as_deref() == Some("model"));
            let should_send = match matching {
                Some(opt) => opt.options.is_empty() || opt.options.iter().any(|v| v == &model),
                None => config_options.is_empty(),
            };
            if should_send {
                let config_id = matching.map(|opt| opt.id.as_str()).unwrap_or("model");
                let rpc_id = self.alloc_rpc_id();
                self.pending_config_rpcs.insert(rpc_id);
                write_line(
                    out,
                    wire::session_set_config_option_request(rpc_id, session_id, config_id, &model),
                );
            }
        }

        if let Some(effort) = self.config.effort.clone() {
            let matching = config_options.iter().find(|opt| {
                matches!(opt.id.as_str(), "thought_level" | "effort")
                    || matches!(opt.category.as_deref(), Some("thought_level" | "effort"))
            });
            if let Some(opt) = matching
                && (opt.options.is_empty() || opt.options.iter().any(|v| v == &effort))
            {
                let rpc_id = self.alloc_rpc_id();
                self.pending_config_rpcs.insert(rpc_id);
                write_line(
                    out,
                    wire::session_set_config_option_request(rpc_id, session_id, &opt.id, &effort),
                );
            }
        }
    }

    fn dispatch_prompt(
        &mut self,
        session_id: &str,
        intent_id: IntentId,
        text: String,
        out: &mut Vec<Output>,
    ) {
        let rpc_id = self.alloc_rpc_id();
        self.active_turn = Some(ActiveTurn {
            intent_id: intent_id.clone(),
            rpc_id,
            accumulated_text: String::new(),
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
        let prompt_text = if std::mem::take(&mut self.pending_initial_prompt) {
            match self
                .config
                .initial_system_prompt
                .as_deref()
                .filter(|p| !p.is_empty())
            {
                Some(prompt) => format!("{prompt}\n\n{}\n\n{text}", super::INSTRUCTIONS_END),
                None => text,
            }
        } else {
            text
        };
        write_line(
            out,
            wire::session_prompt_request(rpc_id, session_id, &prompt_text),
        );
    }

    fn on_permission_request(&mut self, req: PermissionRequest, out: &mut Vec<Output>) {
        if self.process != Process::Running {
            return;
        }
        let allowed = is_mcp_tool_allowed(&req.tool_call, &self.config.allowed_mcp_servers);
        // Prefer the one-shot kind: an `*_always` choice can persist a rule in the agent's
        // own settings, outliving this session and this policy.
        let kinds = if allowed {
            ["allow_once", "allow_always"]
        } else {
            ["reject_once", "reject_always"]
        };
        let chosen = kinds
            .iter()
            .find_map(|kind| req.options.iter().find(|o| o.kind == *kind));
        let reply = match chosen {
            Some(opt) => wire::permission_selected_response(&req.id, &opt.option_id),
            None => wire::permission_cancelled_response(&req.id),
        };
        write_line(out, reply);
    }

    fn on_session_update(&mut self, update: SessionUpdate, out: &mut Vec<Output>) {
        // `session/load` replays the whole earlier conversation as updates before it
        // responds; only updates inside a `session/prompt` belong to the current turn.
        if self.active_turn.is_none() {
            return;
        }
        match update {
            SessionUpdate::AgentMessageChunk { text } if !text.is_empty() => {
                if let Some(turn) = &mut self.active_turn {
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
            SessionUpdate::AgentThoughtChunk { text } if !text.is_empty() => {
                event(
                    out,
                    HarnessEvent::Stream {
                        kind: StreamKind::Reasoning,
                        text,
                    },
                );
            }
            SessionUpdate::ToolCall {
                tool_call_id,
                name,
                input,
            } => {
                event(
                    out,
                    HarnessEvent::ToolStart {
                        tool_use_id: tool_call_id,
                        name,
                        input,
                    },
                );
            }
            SessionUpdate::ToolCallUpdate {
                tool_call_id,
                status,
            } if matches!(status.as_str(), "completed" | "failed") => {
                event(
                    out,
                    HarnessEvent::ToolEnd {
                        tool_use_id: tool_call_id,
                        is_error: status == "failed",
                    },
                );
            }
            SessionUpdate::UsageUpdate { usage: Some(usage) } => {
                if let Some(turn) = &mut self.active_turn {
                    turn.last_usage = Some(usage);
                }
            }
            SessionUpdate::AgentMessageChunk { .. }
            | SessionUpdate::AgentThoughtChunk { .. }
            | SessionUpdate::ToolCallUpdate { .. }
            | SessionUpdate::UsageUpdate { usage: None }
            | SessionUpdate::Ignored => {}
        }
    }

    fn on_exit(&mut self, exit: Exit, out: &mut Vec<Output>) {
        self.fail_inflight_turn("ACP harness exited before reporting a result".into(), out);
        self.process = Process::Exited;
        event(out, HarnessEvent::HarnessExited { exit });
    }

    fn fail_inflight_turn(&mut self, reason: String, out: &mut Vec<Output>) {
        let mut intents = Vec::new();
        let mut final_text = None;
        if let Some(turn) = self.active_turn.take() {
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

fn event(out: &mut Vec<Output>, event: HarnessEvent) {
    out.push(Output::Event(event));
}

fn write_line(out: &mut Vec<Output>, line: String) {
    out.push(Output::Holder(HolderAction::WriteLine(line)));
}

fn report(out: &mut Vec<Output>, intent: IntentRef, state: IntentState) {
    out.push(Output::Intent { intent, state });
}
