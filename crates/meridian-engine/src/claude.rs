//! Claude Code, as `claude -p` with stream-json both ways.

pub(crate) mod policy;
mod transcript;

use crate::LaunchMode;
use crate::contract::{
    AdapterStep, ChatClient, CliAdapter, Harness, HarnessCapabilities, LaunchError, LaunchPlan,
    LaunchRequest, NewInstructions, Owed, Phase, Readiness, SessionMode, Surroundings, Timer,
    Usage, cancelled, failed, text, text_if_any,
};
use crate::events::HarnessEvent;
use crate::policy::{Approval, Policy};
use crate::transcript::Conversations;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

/// Claude then writes a message that begins an execution before it calls the model, which can otherwise answer first.
const EAGER_VARIABLE: &str = "CLAUDE_CODE_EAGER_FLUSH";
const CACHE_VARIABLE: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";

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

/// Claude writes down the system prompt that a conversation begins with, and sends that whatever a later launch says, unless
/// it has this. It keeps what is written down, so each later launch needs this again.
pub(crate) const NOT_THE_FIRST: [&str; 2] = ["--system-prompt-snapshot", "off"];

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
    system/session_state_changed system/control_request_progress";

/// In the message of a spend limit set on an API organization, which has no field of its own.
const API_SPEND_LIMIT: &str = "reached your specified API usage limits";

pub(crate) struct Claude;

impl Harness for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn store(&self, cli: Surroundings) -> Option<PathBuf> {
        let set = cli.set(CONFIG_VARIABLE);
        Some(set.unwrap_or_else(|| cli.home().join(".claude")))
    }

    fn store_variables(&self) -> &'static [&'static str] {
        &[CONFIG_VARIABLE]
    }

    fn conversations(&self) -> Option<&'static Conversations> {
        Some(&transcript::CONVERSATIONS)
    }

    fn session_variable(&self) -> Option<&'static str> {
        Some("CLAUDE_CODE_SESSION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: false,
            can_join_mid_execution: true,
            supports_permissions: true,
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            needs_whole_session_id: true,
            late_results_follow_the_screen: true,
            chat_client: ChatClient::InTheTui,
            closing_check: false,
            // An hour on some accounts. The shorter one is never wrong about a warm cache.
            default_cache_lifetime_secs: Some(300),
            min_version: "2.1.345",
            new_instructions: NewInstructions::Replaced,
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let mut args = args(request);
        if !request.policy.denied_commands.is_empty() && request.policy_hook.is_none() {
            let cli = self.name();
            return Err(LaunchError::PolicyNotHeld { cli });
        }
        let settings = policy::settings(&request.policy, request.policy_hook.as_ref());
        if !settings.is_null() {
            args.extend(["--settings".into(), settings.to_string().into()]);
        }
        let mut plan = LaunchPlan::new(self, request, "claude", args, Some(CONFIG_VARIABLE))?;
        plan.env.push((EAGER_VARIABLE.into(), "1".into()));
        plan.cache_lifetime_secs = self.cache_lifetime(&plan.env).or(plan.cache_lifetime_secs);
        Ok(plan)
    }

    fn cache_lifetime(&self, env: &[(OsString, OsString)]) -> Option<u64> {
        let mut asked = env.iter().rev().filter(|(name, _)| name == CACHE_VARIABLE);
        (asked.next()?.1 == "1h").then_some(3600)
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        Box::new(ClaudeAdapter::new(request))
    }

    fn holds(&self, _: Approval) -> bool {
        true
    }

    fn leaves_open(&self, policy: &Policy, _: LaunchMode) -> Vec<String> {
        policy::leaves_open(policy)
    }

    fn refuses_message(&self, text: &str) -> Option<&'static str> {
        let command = text.split_whitespace().next()?;
        let moves = MOVES.contains(&command);
        moves.then_some("a headless spawn cannot move to another conversation")
    }
}

/// Have it be this agent in the place of its own prompt. What the agent is stands in what is appended to that.
pub(crate) fn be_an_agent(name: &str) -> [String; 4] {
    let agent = json!({ name: {
        "description": "Meridian agent profile",
        "prompt": "Follow the agent profile in the appended system prompt.",
    } });
    let [define, choose] = ["--agents", "--agent"].map(str::to_owned);
    [define, agent.to_string(), choose, name.to_owned()]
}

fn args(request: &LaunchRequest) -> Vec<OsString> {
    let mut args: Vec<OsString> = "-p --input-format stream-json --output-format stream-json \
        --verbose --include-partial-messages --permission-prompt-tool stdio"
        .split_whitespace()
        .map(OsString::from)
        .collect();
    if let SessionMode::Resume(id) | SessionMode::Fork(id) = &request.mode {
        args.extend(["--resume".into(), id.into()]);
    }
    if let SessionMode::Fork(_) = &request.mode {
        // Never with a `--session-id`: given the parent's, Claude goes on in the parent.
        args.push("--fork-session".into());
    }
    let mut flag = |name: &str, value: OsString| args.extend([name.into(), value]);
    if let Some(model) = &request.model {
        flag("--model", model.into());
    }
    match (&request.system_prompt_file, &request.system_prompt) {
        (Some(file), _) => flag("--append-system-prompt-file", file.into()),
        (None, Some(prompt)) => flag("--append-system-prompt", prompt.into()),
        (None, None) => {}
    }
    let agent = request.agent.as_deref().map(be_an_agent);
    args.extend(agent.into_iter().flatten().map(OsString::from));
    if request.instructions_changed {
        args.extend(NOT_THE_FIRST.map(OsString::from));
    }
    args.extend(
        policy::args(&request.policy)
            .into_iter()
            .map(OsString::from),
    );
    args
}

struct ToolCall {
    name: String,
    subagent: Option<String>,
    input: Value,
}

struct ClaudeAdapter {
    mode: SessionMode,
    native_id: Option<String>,
    /// Written, and no execution carries it yet.
    sending: Option<String>,
    execution: Option<Execution>,
    /// Open requests, whole: allowing one sends the tool's input back.
    permissions: BTreeMap<String, Value>,
    tools: BTreeMap<String, ToolCall>,
    phase: Phase,
    background: Background,
    owed: Owed,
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
    /// Messages it carries that Claude may not have written down yet.
    unsaved: Vec<String>,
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
    fn new(request: &LaunchRequest) -> Self {
        Self {
            mode: request.mode.clone(),
            native_id: None,
            sending: None,
            execution: None,
            permissions: BTreeMap::new(),
            tools: BTreeMap::new(),
            phase: Phase::default(),
            background: Background::None,
            owed: Owed::default(),
            interrupts: 0,
            spent: None,
            broken: None,
        }
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        let kind = text(line, "/type").unwrap_or("untyped");
        // A subagent's own text doesn't become the parent's answer.
        let nested = text(line, "/parent_tool_use_id").is_some();
        match kind {
            "system" => self.on_system(line, out),
            "command_lifecycle" => self.on_lifecycle(line, out),
            "stream_event" if nested => {}
            "stream_event" => self.on_stream(&line["event"], out),
            "assistant" => {
                if !nested {
                    self.on_assistant(line, out);
                }
                self.on_tool_uses(line, out);
            }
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
                match (&self.native_id, self.mode.rejects(id)) {
                    (Some(bound), _) if bound == id => {}
                    (Some(_), _) => {
                        let detail = format!("it went on in another session, {id}");
                        self.give_up("conversation_moved", &detail, out);
                    }
                    (None, Some(why)) => self.give_up(self.mode.failure(), why, out),
                    (None, None) => {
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
            // Never after an answer of ours.
            "permission_denied" => {
                let call = text(line, "/tool_use_id").and_then(|id| self.tools.get(id));
                // The rest tells the model what to do about it.
                let why = text(line, "/message").and_then(|it| it.split(". ").next());
                let input = call.map_or(Value::Null, |it| it.input.clone());
                let summary = summarize_input(&input, None);
                out.events.push(HarnessEvent::PermissionRefused {
                    tool: text(line, "/tool_name").unwrap_or("a tool").into(),
                    detail: input,
                    summary,
                    why: why.unwrap_or("Claude refused it").into(),
                    tool_id: text(line, "/tool_use_id").map(str::to_owned),
                });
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
            "cancelled" if ours => {
                self.sending = None;
                out.events.push(HarnessEvent::MessageFailed {
                    id: id.into(),
                    reason: "Claude dropped it".into(),
                });
            }
            _ if ours => {
                self.sending = None;
                out.report("command_lifecycle", line);
                out.events
                    .push(HarnessEvent::MessageUnknown { id: id.into() });
            }
            _ => {}
        }
    }

    /// An execution starts, or the running one takes the message.
    fn enter(&mut self, message: Option<String>, out: &mut AdapterStep) {
        let message_ids: Vec<_> = message.into_iter().collect();
        if let Some(execution) = &mut self.execution {
            execution.unsaved.extend_from_slice(&message_ids);
            out.events
                .push(HarnessEvent::ExecutionJoined { message_ids });
            return;
        }
        let mut execution = Execution {
            unsaved: message_ids.clone(),
            ..Execution::default()
        };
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
                // It answers everything that came before it began.
                out.saved(std::mem::take(&mut execution.unsaved));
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
                _ => {}
            }
        }
    }

    fn on_tool_uses(&mut self, line: &Value, out: &mut AdapterStep) {
        for block in line["message"]["content"].as_array().into_iter().flatten() {
            if text(block, "/type") != Some("tool_use") {
                continue;
            }
            if let (Some(id), Some(name)) = (text(block, "/id"), text(block, "/name"))
                && !self.tools.contains_key(id)
            {
                let subagent = text(line, "/parent_tool_use_id").map(str::to_owned);
                let call = ToolCall {
                    name: name.into(),
                    subagent: subagent.clone(),
                    input: block["input"].clone(),
                };
                self.tools.insert(id.into(), call);
                out.events.push(HarnessEvent::ToolStart {
                    id: id.into(),
                    name: name.into(),
                    subagent,
                    input: block.get("input").cloned(),
                });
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
            if let Some(call) = self.tools.remove(id) {
                out.events.push(HarnessEvent::ToolEnd {
                    id: id.into(),
                    name: call.name,
                    is_error: block["is_error"] == true,
                    subagent: call.subagent,
                    result: block.get("content").cloned(),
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
            self.permissions.insert(id.into(), request.clone());
            let reason =
                text(request, "/decision_reason").or_else(|| text(request, "/description"));
            let summary = summarize_input(&request["input"], reason);
            out.events.push(HarnessEvent::PermissionOpened {
                id: id.into(),
                tool: tool.into(),
                detail: json!({
                    "input": request["input"],
                    "description": request["description"],
                    "tool_use_id": request["tool_use_id"],
                }),
                summary,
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
        if let Some(request) = self.permissions.remove(id) {
            out.events.push(HarnessEvent::PermissionClosed {
                id: id.into(),
                decision: decision.into(),
                tool_id: text(&request, "/tool_use_id").map(str::to_owned),
            });
        }
    }

    fn on_result(&mut self, line: &Value, out: &mut AdapterStep) {
        let execution = self.execution.take();
        let ending = outcome(line, execution.as_ref(), out);
        let Some(mut execution) = execution else {
            // It failed before any execution, as a session that can't be resumed or forked does. The session ID
            // that such a line has is of none.
            let HarnessEvent::ExecutionError { reason, detail, .. } = &ending else {
                return out.report("result/no_execution", line);
            };
            let reason = match (&self.mode, &self.native_id) {
                (SessionMode::Fresh, _) | (_, Some(_)) => reason,
                (mode, None) => mode.failure(),
            };
            let detail = detail.as_deref().unwrap_or("no reason given");
            if let Some(id) = self.sending.take() {
                let reason = format!("{reason}: {detail}");
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            } else {
                out.report("result/no_execution", line);
            }
            return;
        };
        execution.finish_response(out);
        // A call that failed has no model event, and its message is written all the same.
        out.saved(std::mem::take(&mut execution.unsaved));
        if !execution.any_response && line["usage"].is_object() {
            let mut usage = Usage::default();
            usage.update(&line["usage"], USAGE);
            out.respond(usage);
        }
        self.end_execution(execution, ending, out);
    }

    fn end_execution(&mut self, execution: Execution, ending: HarnessEvent, out: &mut AdapterStep) {
        out.events.push(ending);
        self.tools.retain(|_, call| call.subagent.is_some());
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
        if self.execution.is_none() && matches!(self.background, Background::None) {
            self.tools.clear();
        }
        let interrupting = |it: &Execution| it.interrupting;
        let interrupted = self.execution.as_ref().is_some_and(interrupting);
        let end = (
            "the end of an interrupted execution".into(),
            INTERRUPT_LIMIT_MS,
        );
        let owed = Vec::from_iter(interrupted.then_some(end));
        self.owed.update(owed);
        let asking = !self.permissions.is_empty();
        self.phase
            .update(self.execution.is_some(), asking, &mut out);
        out
    }
}

impl CliAdapter for ClaudeAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        Claude.capabilities()
    }

    fn readiness(&self) -> Readiness {
        match &self.broken {
            Some(reason) => Readiness::Never(reason.clone()),
            None => Readiness::Ready,
        }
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
        if let Some(reason) = Claude.refuses_message(text) {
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
        if let Some(request) = self.permissions.get(id) {
            let input = &request["input"];
            let (decision, answer) = if allow {
                let mut input = input.clone();
                // `AskUserQuestion` takes any words for its answer. One text answers all that it asks at once.
                let asked = input["questions"].as_array().into_iter().flatten();
                let asked = asked.filter_map(|it| text(it, "/question"));
                let answers: Map<_, _> = asked
                    .zip(std::iter::repeat(message))
                    .filter_map(|(question, answer)| Some((question.to_owned(), json!(answer?))))
                    .collect();
                if !answers.is_empty() {
                    input["answers"] = answers.into();
                }
                (
                    "allow",
                    json!({ "behavior": "allow", "updatedInput": input }),
                )
            } else {
                // It is all that the agent reads.
                let message = match message {
                    Some(why) => format!("This was declined: {why}"),
                    None => "Denied.".to_owned(),
                };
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
            self.interrupts += 1;
            let line = json!({
                "type": "control_request",
                "request_id": format!("interrupt-{}", self.interrupts),
                "request": { "subtype": "interrupt" },
            });
            out.write(line);
        }
        self.finish(out)
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(owed) = self.owed.overdue(now_ms) {
            self.give_up("protocol_changed", &format!("{owed} never came"), &mut out);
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
    let (Ok(ended), Ok(stop_reason)) = (
        text_if_any(line, "terminal_reason"),
        text_if_any(line, "stop_reason"),
    ) else {
        return changed("with an unreadable terminal_reason or stop_reason");
    };
    let interrupting = execution.is_some_and(|execution| execution.interrupting);
    if ended.is_some_and(|reason| reason.starts_with("aborted"))
        || (interrupting && subtype == "error_during_execution")
    {
        return cancelled();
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

/// What a person decides on: the command, file path, URL or pattern, and Claude's reason if any.
fn summarize_input(input: &Value, reason: Option<&str>) -> Option<String> {
    let keys = [
        "command",
        "file_path",
        "path",
        "notebook_path",
        "url",
        "pattern",
        "query",
    ];
    let what = keys
        .iter()
        .find_map(|key| input[key].as_str().filter(|it| !it.is_empty()));
    let reason = reason.filter(|it| !it.is_empty() && Some(*it) != what);
    match (what, reason) {
        (Some(what), Some(reason)) => Some(format!("{what} ({reason})")),
        (Some(what), None) => Some(what.to_owned()),
        (None, Some(reason)) => Some(reason.to_owned()),
        (None, None) => None,
    }
}
