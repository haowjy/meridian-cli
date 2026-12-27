//! Claude Code, as `claude -p` with stream-json both ways.

use crate::adapter::{
    AdapterStep, HarnessCapabilities, LaunchRequest, Phase, SessionMode, StdioAdapter, Timer,
    TuiRequest, Usage, failed, text,
};
use crate::events::HarnessEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;

pub(crate) const CACHE_VARIABLE: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";

/// Set in what a Claude session runs, and Claude won't start inside another.
pub(crate) const NESTED_VARIABLE: &str = "CLAUDECODE";

/// They go on in another conversation, headless too. Those that a headless Claude doesn't take today are
/// here as well: a spawn is bound to its conversation for good.
const MOVES: [&str; 6] = [
    "/clear",
    "/new",
    "/reset",
    "/resume",
    "/continue",
    "/branch",
];

/// Where Claude keeps its settings and sessions, instead of `~/.claude`.
pub(crate) const CONFIG_VARIABLE: &str = "CLAUDE_CONFIG_DIR";

/// How long after its background work Claude may start the execution that answers it. Seen: 1.7 s.
const QUIET_MS: u64 = 5_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;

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
        can_join_mid_execution: true,
        can_interrupt: true,
        supports_permissions: true,
        late_results_follow_the_screen: true,
        tui_has_server: false,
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

pub(crate) fn refuses_message(text: &str) -> Option<&'static str> {
    let command = text.split_whitespace().next()?;
    let moves = MOVES.contains(&command);
    moves.then_some("a headless spawn cannot move to another conversation")
}

/// The hooks that tell Meridian which conversation is on the screen, and which one a call of its tool
/// comes from. Claude starts them itself, without a shell, so each is a child of the TUI's own process.
/// The MCP server can't tell by itself: its environment names the first conversation for good.
fn hooks(meridian: &str) -> Value {
    let hook = |event: &str| {
        json!([{
            "type": "command",
            "command": meridian,
            "args": ["hook", "claude", event],
            "timeout": 30,
        }])
    };
    json!({ "hooks": {
        "SessionStart": [{ "hooks": hook("session-start") }],
        "PreToolUse": [{
            "matcher": "mcp__meridian__meridian",
            "hooks": hook("pre-tool-use"),
        }],
    }})
}

/// The person's own arguments go after these.
pub(crate) fn tui_args(request: &TuiRequest) -> Result<Vec<String>, &'static str> {
    let TuiRequest {
        native_id,
        model,
        meridian,
        passed,
        ..
    } = *request;
    let native_id = native_id.ok_or("Claude needs an ID for its session")?;
    let is_settings = |arg: &String| arg == "--settings" || arg.starts_with("--settings=");
    if passed.iter().any(is_settings) {
        return Err(
            "Claude takes one --settings, and Meridian's hooks are in it. Put yours in \
             .claude/settings.local.json",
        );
    }
    let server = json!({ "command": meridian, "args": ["mcp"] });
    let servers = json!({ "mcpServers": { "meridian": server } }).to_string();
    let settings = hooks(meridian).to_string();
    let session = if request.is_resume {
        "--resume"
    } else {
        "--session-id"
    };
    let model = model.into_iter().flat_map(|model| ["--model", model]);
    // The first takes every argument up to the next option.
    let ours = ["--mcp-config", &servers, "--settings", &settings];
    let args = ours.into_iter().chain([session, native_id]).chain(model);
    let args = args.map(str::to_owned);
    Ok(args.chain(passed.iter().cloned()).collect())
}

pub struct ClaudeAdapter {
    resume: Option<String>,
    native_id: Option<String>,
    /// Written, and no execution carries it yet.
    sending: Option<String>,
    execution: Option<Execution>,
    /// Open requests, with the tool's input: allowing one sends it back.
    permissions: BTreeMap<String, Value>,
    /// Running tool calls' names.
    tools: BTreeMap<String, String>,
    phase: Phase,
    background: Background,
    interrupt_timer: Timer,
    interrupts: u32,
    /// The limit of a plan that is used up, as last reported.
    spent: Option<Value>,
    /// Why this process can't be used any more.
    broken: Option<String>,
}

#[derive(Default)]
struct Execution {
    /// It started after background work ended, so it is the one that answers it.
    follows_background: bool,
    interrupting: bool,
    /// The model call being streamed.
    response: Option<Usage>,
    any_response: bool,
    /// The model call whose text came in pieces. Its whole text comes again.
    streamed: Option<String>,
    /// Reason and detail of the API error that the last assistant message was.
    api_error: Option<(String, String)>,
}

/// Work the CLI does between executions, such as a background command.
enum Background {
    None,
    Running,
    /// It ended, and Claude may be about to start an execution over it.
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
            execution: None,
            permissions: BTreeMap::new(),
            tools: BTreeMap::new(),
            phase: Phase::default(),
            background: Background::None,
            interrupt_timer: Timer::Off,
            interrupts: 0,
            spent: None,
            broken: None,
        }
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        let kind = text(line, "/type").unwrap_or("untyped");
        // A subagent's own messages. Its result reaches the execution as a tool's.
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
            // Claude's first line of every execution, but after `started` for an execution of ours.
            "init" => {
                if self.execution.is_none() {
                    self.enter(None, out);
                }
                let Some(id) = text(line, "/session_id") else {
                    return self.give_up("protocol_changed", "init without session_id", out);
                };
                match (&self.native_id, &self.resume) {
                    (Some(bound), _) if bound == id => {}
                    (Some(_), _) => {
                        let detail = format!("it went on in another session, {id}");
                        self.give_up("conversation_moved", &detail, out);
                    }
                    (None, Some(wanted)) if wanted != id => {
                        self.give_up("resume_failed", "Claude opened another session", out);
                    }
                    (None, _) => {
                        self.native_id = Some(id.into());
                        let native_id = id.into();
                        out.events.push(HarnessEvent::NativeBound { native_id });
                    }
                }
            }
            "status" => self.phase.compacting = line["status"] == "compacting",
            "background_tasks_changed" => {
                let tasks = line["tasks"].as_array().map_or(&[][..], Vec::as_slice);
                // Ambient ones are Claude's own, and never end in an answer.
                let running = tasks.iter().any(|task| task["ambient"] != true);
                match (&self.background, running) {
                    (Background::None, true) => {
                        self.background = Background::Running;
                        out.events.push(HarnessEvent::BackgroundChanged { running });
                    }
                    (Background::Settling(_), true) => self.background = Background::Running,
                    (Background::Running, false) => {
                        let timer = match self.execution {
                            Some(_) => Timer::Off,
                            None => Timer::Armed(QUIET_MS),
                        };
                        self.background = Background::Settling(timer);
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
            "started" if self.execution.is_none() => self.enter(None, out),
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

    /// An execution starts, or the running one takes the message.
    fn enter(&mut self, message: Option<String>, out: &mut AdapterStep) {
        let message_ids: Vec<_> = message.into_iter().collect();
        if self.execution.is_some() {
            out.events
                .push(HarnessEvent::ExecutionJoined { message_ids });
            return;
        }
        let mut execution = Execution::default();
        if let Background::Settling(timer) = &mut self.background {
            *timer = Timer::Off;
            execution.follows_background = true;
        }
        self.execution = Some(execution);
        out.events
            .push(HarnessEvent::ExecutionStarted { message_ids });
    }

    fn on_stream(&mut self, event: &Value, out: &mut AdapterStep) {
        let Some(execution) = &mut self.execution else {
            return;
        };
        match text(event, "/type") {
            Some("message_start") => {
                execution.finish_response(out);
                execution.streamed = None;
                let mut usage = Usage::default();
                usage.update(&event["message"]["usage"], USAGE);
                execution.response = Some(usage);
                execution.streamed = text(event, "/message/id").map(str::to_owned);
            }
            Some("message_delta") => {
                if let Some(usage) = &mut execution.response {
                    usage.update(&event["usage"], USAGE);
                }
            }
            Some("message_stop") => execution.finish_response(out),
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
        let Some(execution) = &mut self.execution else {
            return;
        };
        let Some(blocks) = line["message"]["content"].as_array() else {
            return self.give_up("protocol_changed", "assistant without content", out);
        };
        let streamed = execution.streamed.is_some()
            && execution.streamed.as_deref() == text(line, "/message/id");
        let silent = streamed || api_error.is_some();
        execution.api_error = api_error;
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
        let execution = self.execution.take();
        let ending = outcome(line, execution.as_ref(), out);
        let Some(mut execution) = execution else {
            // It failed before any execution, as a session that can't be resumed does.
            if let (HarnessEvent::ExecutionError { reason, detail, .. }, Some(id)) =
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
                out.report("result/no_execution", line);
            }
            return;
        };
        execution.finish_response(out);
        if !execution.any_response && line["usage"].is_object() {
            let mut usage = Usage::default();
            usage.update(&line["usage"], USAGE);
            out.respond(usage);
        }
        self.end_execution(execution, ending, out);
    }

    fn end_execution(&mut self, execution: Execution, ending: HarnessEvent, out: &mut AdapterStep) {
        out.events.push(ending);
        self.tools.clear();
        self.interrupt_timer = Timer::Off;
        if let Background::Settling(timer) = &mut self.background {
            if execution.follows_background {
                self.background = Background::None;
                let running = false;
                out.events.push(HarnessEvent::BackgroundChanged { running });
            } else {
                *timer = Timer::Armed(QUIET_MS);
            }
        }
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        if let Some(execution) = self.execution.take() {
            let ending = failed(reason, Some(format!("Claude: {detail}")));
            self.end_execution(execution, ending, out);
        }
        if let Some(id) = self.sending.take() {
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
        self.broken = Some(format!("{reason}: {detail}"));
        out.request_signal_interrupt = true;
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        let asking = !self.permissions.is_empty();
        self.phase
            .update(self.execution.is_some(), asking, &mut out);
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
        if let Some(reason) = refuses_message(text) {
            let reason = reason.to_owned();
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
            // Claude may start an execution itself before it reads this. That one mustn't take it.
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

    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(execution) = &mut self.execution {
            execution.interrupting = true;
            self.interrupt_timer = Timer::Armed(INTERRUPT_LIMIT_MS);
            self.interrupts += 1;
            let line = json!({
                "type": "control_request",
                "request_id": format!("interrupt-{}", self.interrupts),
                "request": { "subtype": "interrupt" },
            });
            out.write(line);
        }
        out
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if self.interrupt_timer.fired(now_ms) {
            self.give_up(
                "protocol_changed",
                "an interrupt didn't end the execution",
                &mut out,
            );
        }
        if let Background::Settling(timer) = &mut self.background
            && timer.fired(now_ms)
        {
            self.background = Background::None;
            let running = false;
            out.events.push(HarnessEvent::BackgroundChanged { running });
        }
        self.finish(out)
    }
}

impl Execution {
    fn finish_response(&mut self, out: &mut AdapterStep) {
        if let Some(usage) = self.response.take() {
            self.any_response = true;
            out.respond(usage);
        }
    }
}

/// How a `result` line ends its execution. Only what is known to mean success does.
fn outcome(line: &Value, execution: Option<&Execution>, out: &mut AdapterStep) -> HarnessEvent {
    let changed = |what: &str| failed("protocol_changed", Some(format!("Claude: result {what}")));
    let (Some(subtype), Some(is_error)) = (text(line, "/subtype"), line["is_error"].as_bool())
    else {
        return changed("without subtype or is_error");
    };
    let ended = text(line, "/terminal_reason");
    let interrupting = execution.is_some_and(|execution| execution.interrupting);
    if ended.is_some_and(|reason| reason.starts_with("aborted"))
        || (interrupting && subtype == "error_during_execution")
    {
        return HarnessEvent::ExecutionCancelled {
            interrupt_id: None,
            text: String::new(),
        };
    }
    let api_error = execution.and_then(|execution| execution.api_error.clone());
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
        // Claude also sets it on some executions that end well: their text is the agent's own report.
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
    // The answer isn't the reason: it is what the execution had said by then.
    let cut_off = |reason: &str| HarnessEvent::ExecutionError {
        reason: reason.into(),
        detail: None,
        text: answer.into(),
    };
    match (ended, stop_reason) {
        (Some(reason), _) if reason != "completed" => cut_off(reason),
        (_, None | Some("end_turn" | "stop_sequence" | "tool_use")) => {
            let text = answer.into();
            HarnessEvent::ExecutionCompleted { text }
        }
        (_, Some(reason @ ("refusal" | "max_tokens" | "model_context_window_exceeded"))) => {
            cut_off(reason)
        }
        (_, Some(reason)) => changed(&format!("with the unknown stop_reason {reason}")),
    }
}
