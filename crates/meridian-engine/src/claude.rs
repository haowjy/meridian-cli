//! Claude Code, as `claude -p` with stream-json both ways.

use crate::adapter::{
    AdapterStep, HarnessCapabilities, LaunchRequest, Phase, SessionMode, StdioAdapter, Timer,
    Usage, failed, text,
};
use crate::events::HarnessEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;

pub(crate) const CACHE_VARIABLE: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";

/// How long after its background work Claude may start the turn that answers it. Seen: 1.7 s.
const QUIET_MS: u64 = 5_000;
const STOP_LIMIT_MS: u64 = 30_000;

const USAGE: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];

/// Known, and nothing the engine reports. A `system` line is named by its subtype.
const IGNORED: &str = "rate_limit_event control_response tool_progress tool_use_summary \
    auth_status prompt_suggestion keep_alive system/hook_started system/hook_progress \
    system/hook_response system/task_started system/task_progress system/task_updated \
    system/task_notification system/thinking_tokens system/compact_boundary \
    system/commands_changed system/files_persisted system/informational \
    system/local_command_output system/model_refusal_fallback system/plugin_install \
    system/permission_denied system/session_state_changed system/control_request_progress";

/// In the message of a spend limit set on an API organization, which has no field of its own.
const API_SPEND_LIMIT: &str = "reached your specified API usage limits";

pub(crate) fn capabilities() -> HarnessCapabilities {
    HarnessCapabilities {
        can_resume: true,
        can_fork: false,
        can_join_mid_turn: true,
        can_interrupt: true,
        supports_permissions: true,
        closing_check: false,
        // An hour on some accounts. The shorter one is never wrong about a warm cache.
        default_cache_lifetime_secs: Some(300),
        min_version: "2.1.345",
    }
}

pub(crate) fn args(request: &LaunchRequest) -> Vec<OsString> {
    let mut args: Vec<OsString> = "-p --input-format stream-json --output-format stream-json \
        --verbose --include-partial-messages --permission-prompt-tool stdio"
        .split_whitespace()
        .map(OsString::from)
        .collect();
    let mut flag = |name: &str, value: OsString| args.extend([name.into(), value]);
    if let SessionMode::Resume(id) = &request.mode {
        flag("--resume", id.into());
    }
    if let Some(model) = &request.model {
        flag("--model", model.into());
    }
    if let Some(effort) = &request.effort {
        flag("--effort", effort.into());
    }
    match (&request.system_prompt_file, &request.system_prompt) {
        (Some(file), _) => flag("--append-system-prompt-file", file.into()),
        (None, Some(prompt)) => flag("--append-system-prompt", prompt.into()),
        (None, None) => {}
    }
    if request.lockdown {
        // The user's and the project's settings hold the allow rules and the hooks that approve.
        flag("--permission-mode", "manual".into());
        flag("--setting-sources", "".into());
        args.push("--strict-mcp-config".into());
    }
    args
}

pub struct ClaudeAdapter {
    resume: Option<String>,
    native_id: Option<String>,
    /// Written, and no turn carries it yet.
    sending: Option<String>,
    turn: Option<Turn>,
    /// Open requests, with the tool's input: allowing one sends it back.
    permissions: BTreeMap<String, Value>,
    /// Running tool calls' names.
    tools: BTreeMap<String, String>,
    phase: Phase,
    work: NativeWork,
    stop_timer: Timer,
    stops: u32,
    /// The limit of a plan that is used up, as last reported.
    spent: Option<Value>,
    /// Why this process can't be used any more.
    broken: Option<String>,
}

#[derive(Default)]
struct Turn {
    /// It started after background work ended, so it is the one that answers it.
    follows_work: bool,
    stopping: bool,
    /// The model call being streamed.
    response: Option<Usage>,
    any_response: bool,
    /// The model call whose text came in pieces. Its whole text comes again.
    streamed: Option<String>,
    /// Reason and detail of the API error that the last assistant message was.
    api_error: Option<(String, String)>,
}

/// Work the CLI does between turns, such as a background command.
enum NativeWork {
    None,
    Running,
    /// It ended, and Claude may be about to start a turn over it.
    Settling(Timer),
}

impl ClaudeAdapter {
    pub fn new(request: &LaunchRequest) -> Self {
        Self {
            resume: match &request.mode {
                SessionMode::Resume(id) => Some(id.clone()),
                SessionMode::Fresh => None,
            },
            native_id: None,
            sending: None,
            turn: None,
            permissions: BTreeMap::new(),
            tools: BTreeMap::new(),
            phase: Phase::default(),
            work: NativeWork::None,
            stop_timer: Timer::Off,
            stops: 0,
            spent: None,
            broken: None,
        }
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        let kind = text(line, "/type").unwrap_or("untyped");
        // A subagent's own messages. Its result reaches the turn as a tool's.
        let nested = text(line, "/parent_tool_use_id").is_some();
        match kind {
            "system" => self.on_system(line, out),
            "command_lifecycle" => self.on_lifecycle(line, out),
            "stream_event" | "assistant" | "user" if nested => {}
            "stream_event" => self.on_stream(&line["event"], out),
            "assistant" => self.on_assistant(line, out),
            "user" => self.on_user(line, out),
            "control_request" => self.on_request(line, out),
            "control_cancel_request" => {
                let id = text(line, "/request_id").unwrap_or_default();
                self.close_permission(id, "withdrawn", out);
            }
            "result" => self.on_result(line, out),
            "rate_limit_event" => {
                let info = &line["rate_limit_info"];
                // A short-term limit is rejected too, without naming a window.
                let spent = info["status"] == "rejected" && info["rateLimitType"].is_string();
                self.spent = spent.then(|| info.clone());
            }
            _ => out.report_unless(IGNORED, kind, line),
        }
    }

    fn on_system(&mut self, line: &Value, out: &mut AdapterStep) {
        match text(line, "/subtype").unwrap_or("untyped") {
            // Claude's first line of every turn, but after `started` for a turn of ours.
            "init" => {
                if self.turn.is_none() {
                    self.enter(None, out);
                }
                let Some(id) = text(line, "/session_id") else {
                    return self.give_up("protocol_changed", "init without session_id", out);
                };
                if self.resume.as_deref().is_some_and(|wanted| wanted != id) {
                    return self.give_up("resume_failed", "Claude opened another session", out);
                }
                if self.native_id.as_deref() != Some(id) {
                    self.native_id = Some(id.into());
                    let native_id = id.into();
                    out.events.push(HarnessEvent::NativeBound { native_id });
                }
            }
            "status" => self.phase.compacting = line["status"] == "compacting",
            "background_tasks_changed" => {
                let tasks = line["tasks"].as_array().map_or(&[][..], Vec::as_slice);
                // Ambient ones are Claude's own, and never end in an answer.
                let running = tasks.iter().any(|task| task["ambient"] != true);
                match (&self.work, running) {
                    (NativeWork::None, true) => {
                        self.work = NativeWork::Running;
                        out.events.push(HarnessEvent::NativeWorkChanged { running });
                    }
                    (NativeWork::Settling(_), true) => self.work = NativeWork::Running,
                    (NativeWork::Running, false) => {
                        let timer = match self.turn {
                            Some(_) => Timer::Off,
                            None => Timer::Armed(QUIET_MS),
                        };
                        self.work = NativeWork::Settling(timer);
                    }
                    _ => {}
                }
            }
            subtype => out.report_unless(IGNORED, &format!("system/{subtype}"), line),
        }
    }

    fn on_lifecycle(&mut self, line: &Value, out: &mut AdapterStep) {
        let (Some(id), Some(state)) = (text(line, "/command_uuid"), text(line, "/state")) else {
            return self.give_up("protocol_changed", "command_lifecycle without its ID", out);
        };
        let ours = self.sending.as_deref() == Some(id);
        match state {
            "queued" => {}
            "started" if ours => {
                let message = self.sending.take();
                self.enter(message, out);
            }
            "started" if self.turn.is_none() => self.enter(None, out),
            // One that ends without having started was dropped.
            _ if ours => {
                self.sending = None;
                out.events.push(HarnessEvent::MessageFailed {
                    id: id.into(),
                    reason: format!("Claude: {state}"),
                });
            }
            _ => {}
        }
    }

    /// A turn starts, or the running one takes the message.
    fn enter(&mut self, message: Option<String>, out: &mut AdapterStep) {
        let message_ids: Vec<_> = message.into_iter().collect();
        if self.turn.is_some() {
            out.events.push(HarnessEvent::TurnJoined { message_ids });
            return;
        }
        let mut turn = Turn::default();
        if let NativeWork::Settling(timer) = &mut self.work {
            *timer = Timer::Off;
            turn.follows_work = true;
        }
        self.turn = Some(turn);
        out.events.push(HarnessEvent::TurnStarted { message_ids });
    }

    fn on_stream(&mut self, event: &Value, out: &mut AdapterStep) {
        let Some(turn) = &mut self.turn else { return };
        match text(event, "/type") {
            Some("message_start") => {
                turn.finish_response(out);
                turn.streamed = None;
                let mut usage = Usage::default();
                usage.update(&event["message"]["usage"], USAGE);
                turn.response = Some(usage);
                turn.streamed = text(event, "/message/id").map(str::to_owned);
            }
            Some("message_delta") => {
                if let Some(usage) = &mut turn.response {
                    usage.update(&event["usage"], USAGE);
                }
            }
            Some("message_stop") => turn.finish_response(out),
            Some("content_block_delta") => {
                let (piece, reasoning) = match text(event, "/delta/type") {
                    Some("text_delta") => (text(event, "/delta/text"), false),
                    Some("thinking_delta") => (text(event, "/delta/thinking"), true),
                    _ => return,
                };
                out.stream(piece, reasoning);
            }
            _ => {}
        }
    }

    fn on_assistant(&mut self, line: &Value, out: &mut AdapterStep) {
        let api_error = self.api_error(line);
        let Some(turn) = &mut self.turn else { return };
        let Some(blocks) = line["message"]["content"].as_array() else {
            return self.give_up("protocol_changed", "assistant without content", out);
        };
        let streamed =
            turn.streamed.is_some() && turn.streamed.as_deref() == text(line, "/message/id");
        let silent = streamed || api_error.is_some();
        turn.api_error = api_error;
        for block in blocks {
            match text(block, "/type") {
                Some("text") if !silent => out.stream(text(block, "/text"), false),
                Some("thinking") if !silent => out.stream(text(block, "/thinking"), true),
                Some("tool_use") => {
                    let id = text(block, "/id").unwrap_or_default().to_owned();
                    let name = text(block, "/name").unwrap_or_default().to_owned();
                    self.tools.insert(id.clone(), name.clone());
                    out.events.push(HarnessEvent::ToolStart { id, name });
                }
                _ => {}
            }
        }
    }

    /// Claude writes an API error as an assistant message.
    fn api_error(&self, line: &Value) -> Option<(String, String)> {
        let error = text(line, "/error")?;
        let message = text(line, "/message/content/0/text").unwrap_or_default();
        let window = line.pointer("/api_error_params/rate_limit_info");
        let window = window
            .filter(|window| window["rateLimitType"].is_string())
            .or(self.spent.as_ref());
        let spent = match error {
            "billing_error" => true,
            "rate_limit" => window.is_some() || line["api_error"] == "usage_limit_reached",
            _ => message.contains(API_SPEND_LIMIT),
        };
        let mut detail = message.to_owned();
        if let Some(at) = window.and_then(|window| window["resetsAt"].as_u64()) {
            detail.push_str(&format!(" (resets at Unix time {at})"));
        }
        let reason = if spent { "out_of_quota" } else { error };
        Some((reason.into(), detail))
    }

    fn on_user(&mut self, line: &Value, out: &mut AdapterStep) {
        // A plain string is a prompt.
        for block in line["message"]["content"].as_array().into_iter().flatten() {
            let id = text(block, "/tool_use_id").unwrap_or_default();
            if let Some(name) = self.tools.remove(id) {
                out.events.push(HarnessEvent::ToolEnd {
                    id: id.into(),
                    name,
                    is_error: block["is_error"] == true,
                });
            }
        }
    }

    /// Claude waits for the answer to every one of these.
    fn on_request(&mut self, line: &Value, out: &mut AdapterStep) {
        let id = text(line, "/request_id").unwrap_or_default();
        let request = &line["request"];
        let subtype = text(request, "/subtype").unwrap_or("untyped");
        if let ("can_use_tool", Some(tool)) = (subtype, text(request, "/tool_name")) {
            self.permissions.insert(id.into(), request["input"].clone());
            out.events.push(HarnessEvent::PermissionOpened {
                id: id.into(),
                tool: tool.into(),
                detail: json!({
                    "input": request["input"],
                    "description": request["description"],
                    "tool_use_id": request["tool_use_id"],
                }),
            });
            return;
        }
        let error = format!("{subtype} is not supported");
        let response = json!({ "subtype": "error", "request_id": id, "error": error });
        out.write(json!({ "type": "control_response", "response": response }));
        let kind = format!("control_request/{subtype}");
        out.report(&kind, line);
    }

    fn close_permission(&mut self, id: &str, decision: &str, out: &mut AdapterStep) {
        if self.permissions.remove(id).is_some() {
            out.events.push(HarnessEvent::PermissionClosed {
                id: id.into(),
                decision: decision.into(),
            });
        }
    }

    fn on_result(&mut self, line: &Value, out: &mut AdapterStep) {
        let turn = self.turn.take();
        let ending = outcome(line, turn.as_ref(), out);
        let Some(mut turn) = turn else {
            // It failed before any turn, as a session that can't be resumed does.
            if let (HarnessEvent::TurnError { reason, detail, .. }, Some(id)) =
                (&ending, &self.sending)
            {
                let reason = match (&self.resume, &self.native_id) {
                    (Some(_), None) => "resume_failed",
                    _ => reason,
                };
                let reason = format!(
                    "{reason}: {}",
                    detail.as_deref().unwrap_or("no reason given")
                );
                let id = id.clone();
                self.sending = None;
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            } else {
                out.report("result/no_turn", line);
            }
            return;
        };
        turn.finish_response(out);
        if !turn.any_response && line["usage"].is_object() {
            let mut usage = Usage::default();
            usage.update(&line["usage"], USAGE);
            out.respond(usage);
        }
        self.end_turn(turn, ending, out);
    }

    fn end_turn(&mut self, turn: Turn, ending: HarnessEvent, out: &mut AdapterStep) {
        out.events.push(ending);
        self.tools.clear();
        self.stop_timer = Timer::Off;
        if let NativeWork::Settling(timer) = &mut self.work {
            if turn.follows_work {
                self.work = NativeWork::None;
                let running = false;
                out.events.push(HarnessEvent::NativeWorkChanged { running });
            } else {
                *timer = Timer::Armed(QUIET_MS);
            }
        }
    }

    /// End the turn as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        if let Some(turn) = self.turn.take() {
            let ending = failed(reason, Some(format!("Claude: {detail}")));
            self.end_turn(turn, ending, out);
        }
        if let Some(id) = self.sending.take() {
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
        self.broken = Some(format!("{reason}: {detail}"));
        out.request_signal_stop = true;
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        let asking = !self.permissions.is_empty();
        self.phase.update(self.turn.is_some(), asking, &mut out);
        out
    }
}

impl StdioAdapter for ClaudeAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        capabilities()
    }

    fn on_stdout_line(&mut self, line: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        if self.broken.is_none()
            && let Some(line) = out.parse(line)
        {
            self.on_line(&line, &mut out);
        }
        self.finish(out)
    }

    fn on_send_message(&mut self, id: &str, text: &str, join_active: bool) -> AdapterStep {
        let mut out = AdapterStep::default();
        let id = id.to_owned();
        if let Some(reason) = self.broken.clone() {
            out.events.push(HarnessEvent::MessageFailed { id, reason });
            return out;
        }
        let mut line = json!({
            "type": "user",
            "uuid": id,
            "session_id": "",
            "parent_tool_use_id": null,
            "message": { "role": "user", "content": text },
        });
        if !join_active {
            // Claude may start a turn itself before it reads this. That one mustn't take it.
            line["priority"] = json!("later");
        }
        self.sending = Some(id);
        out.write(line);
        out
    }

    fn on_answer_permission(
        &mut self,
        id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(input) = self.permissions.get(id) {
            let (decision, answer) = if allow {
                (
                    "allow",
                    json!({ "behavior": "allow", "updatedInput": input }),
                )
            } else {
                let message = message.unwrap_or("Denied.");
                ("deny", json!({ "behavior": "deny", "message": message }))
            };
            let response = json!({ "subtype": "success", "request_id": id, "response": answer });
            out.write(json!({ "type": "control_response", "response": response }));
            self.close_permission(id, decision, &mut out);
        }
        self.finish(out)
    }

    fn on_stop(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(turn) = &mut self.turn {
            turn.stopping = true;
            self.stop_timer = Timer::Armed(STOP_LIMIT_MS);
            self.stops += 1;
            let line = json!({
                "type": "control_request",
                "request_id": format!("stop-{}", self.stops),
                "request": { "subtype": "interrupt" },
            });
            out.write(line);
        }
        out
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if self.stop_timer.fired(now_ms) {
            self.give_up("protocol_changed", "a Stop didn't end the turn", &mut out);
        }
        if let NativeWork::Settling(timer) = &mut self.work
            && timer.fired(now_ms)
        {
            self.work = NativeWork::None;
            let running = false;
            out.events.push(HarnessEvent::NativeWorkChanged { running });
        }
        self.finish(out)
    }
}

impl Turn {
    fn finish_response(&mut self, out: &mut AdapterStep) {
        if let Some(usage) = self.response.take() {
            self.any_response = true;
            out.respond(usage);
        }
    }
}

/// How a `result` line ends its turn. Only what is known to mean success does.
fn outcome(line: &Value, turn: Option<&Turn>, out: &mut AdapterStep) -> HarnessEvent {
    let changed = |what: &str| failed("protocol_changed", Some(format!("Claude: result {what}")));
    let (Some(subtype), Some(is_error)) = (text(line, "/subtype"), line["is_error"].as_bool())
    else {
        return changed("without subtype or is_error");
    };
    let ended = text(line, "/terminal_reason");
    let stopping = turn.is_some_and(|turn| turn.stopping);
    if ended.is_some_and(|reason| reason.starts_with("aborted"))
        || (stopping && subtype == "error_during_execution")
    {
        return HarnessEvent::TurnCancelled {
            stop_id: None,
            text: String::new(),
        };
    }
    let api_error = turn.and_then(|turn| turn.api_error.clone());
    let answer = text(line, "/result");
    match subtype {
        "success" => {}
        "error_max_turns"
        | "error_during_execution"
        | "error_max_budget_usd"
        | "error_max_structured_output_retries" => {
            if let Some((reason, detail)) = api_error {
                return failed(&reason, Some(detail));
            }
            let errors = line["errors"].as_array().into_iter().flatten();
            let errors: Vec<_> = errors.filter_map(Value::as_str).collect();
            return failed(subtype, Some(errors.join("; ")));
        }
        _ => return changed(&format!("with the unknown subtype {subtype}")),
    }
    let Some(answer) = answer else {
        return changed("without its text");
    };
    let stop_reason = text(line, "/stop_reason");
    if is_error {
        // Claude also sets it on some turns that end well: their text is the agent's own report.
        let ended_well = api_error.is_none()
            && line["api_error_status"].is_null()
            && stop_reason == Some("end_turn")
            && ended.is_none_or(|reason| reason == "completed")
            && !answer.trim().is_empty();
        if !ended_well {
            let (reason, detail) = api_error.unwrap_or(("api_error".into(), answer.into()));
            return failed(&reason, Some(detail));
        }
        out.report("result/is_error", line);
    }
    // The answer isn't the reason: it is what the turn had said by then.
    let cut_off = |reason: &str| HarnessEvent::TurnError {
        reason: reason.into(),
        detail: None,
        text: answer.into(),
    };
    match (ended, stop_reason) {
        (Some(reason), _) if reason != "completed" => cut_off(reason),
        (_, None | Some("end_turn" | "stop_sequence" | "tool_use")) => {
            let text = answer.into();
            HarnessEvent::TurnCompleted { text }
        }
        (_, Some(reason @ ("refusal" | "max_tokens" | "model_context_window_exceeded"))) => {
            cut_off(reason)
        }
        (_, Some(reason)) => changed(&format!("with the unknown stop_reason {reason}")),
    }
}
