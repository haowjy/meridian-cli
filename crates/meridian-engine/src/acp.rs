//! Any program that speaks the Agent Client Protocol, version 1: JSON-RPC both ways, one message a line.
//! What differs between the programs is asked of their capabilities or given by the launch.

use crate::contract::{
    AdapterStep, ChatClient, CliAdapter, Harness, HarnessCapabilities, LaunchError, LaunchPlan,
    LaunchRequest, NewInstructions, Owed, Phase, Preamble, Readiness, SessionMode, Usage,
    cancelled, failed, text, text_if_any, withdrawn,
};
use crate::events::HarnessEvent;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

const VERSION: u64 = 1;

/// How long an agent may take to open a conversation. Loading a long one takes seconds.
const REPLY_LIMIT_MS: u64 = 120_000;
/// How long a prompt may go without a sign that it is being worked on. Nothing acknowledges one, and some
/// agents don't show that the model thinks.
const FIRST_SIGN_LIMIT_MS: u64 = 600_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;

/// JSON-RPC's own errors, all of the request itself: the agent didn't take it.
const REFUSALS: [i64; 4] = [-32700, -32600, -32601, -32602];

/// Our own requests' IDs. A prompt carries the message's ID.
const INITIALIZE: &str = "engine:initialize";
const SESSION: &str = "engine:session";
const SETTING: &str = "engine:setting";

/// Without the output, which is worked out: agents differ in whether it holds the thinking.
const USAGE: [&str; 4] = [
    "inputTokens",
    "outputTokens",
    "cachedReadTokens",
    "cachedWriteTokens",
];

/// Known, and nothing the engine reports.
const IGNORED: &str = "session/update/user_message_chunk session/update/usage_update \
    session/update/session_info_update session/update/available_commands_update \
    session/update/config_option_update session/update/current_mode_update session/update/plan";

pub(crate) struct Acp;

impl Harness for Acp {
    fn name(&self) -> &'static str {
        "acp"
    }

    /// The protocol names none, and each agent has its own.
    fn session_variable(&self) -> Option<&'static str> {
        None
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: false,
            // One agent answers the first prompt as finished once it gets a second, and works on.
            can_join_mid_execution: false,
            supports_permissions: true,
            takes_skills: false,
            takes_extensions: false,
            needs_program: true,
            needs_whole_session_id: false,
            late_results_follow_the_screen: false,
            chat_client: ChatClient::InTheTui,
            closing_check: false,
            default_cache_lifetime_secs: None,
            // Of no one program. The protocol's version is checked in the handshake.
            min_version: "0",
            new_instructions: NewInstructions::Taken,
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let program = request.acp.clone().unwrap_or_default();
        let variable = program.account_variable.as_deref();
        LaunchPlan::new(self, request, "", program.args, variable)
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        Box::new(AcpAdapter::new(request))
    }
}

struct AcpAdapter {
    request: LaunchRequest,
    /// Its program's name, until it says its own and its version.
    agent: String,
    link: Link,
    session_id: String,
    /// Still to be set, in this order.
    settings: VecDeque<Setting>,
    preamble: Preamble,
    /// Never more than one is open.
    prompt: Option<Prompt>,
    permissions: BTreeMap<String, Permission>,
    phase: Phase,
    owed: Owed,
}

enum Link {
    /// The first message opens it.
    New,
    Opening,
    Ready,
    /// Why this process can't be used any more.
    Broken(String),
}

struct Setting {
    name: &'static str,
    /// What the protocol calls it. Its ID is the agent's own.
    category: &'static str,
    value: String,
}

/// A message that was written. Its execution lasts from the first sign of work to the reply.
#[derive(Default)]
struct Prompt {
    id: String,
    started: bool,
    interrupting: bool,
    /// A permission was refused, and the agent has said nothing since.
    denied: bool,
    /// The last whole message.
    answer: String,
    answer_id: Option<String>,
    /// A tool call came since, so what follows is another message.
    answer_ended: bool,
    /// Running tool calls' names.
    tools: BTreeMap<String, String>,
    /// A part of the execution that couldn't be read.
    changed: Option<&'static str>,
}

struct Permission {
    rpc_id: Value,
    call_id: String,
    options: Vec<Value>,
}

impl AcpAdapter {
    fn new(request: &LaunchRequest) -> Self {
        let setting = |name, category, value: &Option<String>| {
            let value = value.clone()?;
            Some(Setting {
                name,
                category,
                value,
            })
        };
        Self {
            agent: match request.cli_path.as_ref().and_then(|it| it.file_stem()) {
                Some(program) => program.to_string_lossy().into_owned(),
                None => "the agent".into(),
            },
            link: Link::New,
            session_id: String::new(),
            // Which efforts there are depends on the model.
            settings: [
                setting("model", "model", &request.model),
                setting("effort", "thought_level", &request.policy.effort),
            ]
            .into_iter()
            .flatten()
            .collect(),
            preamble: Preamble::new(request),
            prompt: None,
            permissions: BTreeMap::new(),
            phase: Phase::default(),
            owed: Owed::default(),
            request: request.clone(),
        }
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        match (text(line, "/method"), line.get("id")) {
            (Some(method), Some(id)) => self.on_request(method, id, line, out),
            (Some("session/update"), None) => self.on_update(line, out),
            (Some("$/cancel_request"), None) => {
                let gone = &line["params"]["requestId"];
                let error = json!({ "code": -32800, "message": "Request cancelled" });
                self.withdraw(|it| it.rpc_id == *gone, "error", &error, out);
            }
            // An agent's extension, which the protocol lets us pass over.
            (Some(method), None) if method.starts_with('_') => {}
            (Some(method), None) => out.report(method, line),
            (None, Some(id)) => self.on_reply(id.as_str().unwrap_or_default(), line, out),
            (None, None) => out.report("untyped", line),
        }
    }

    fn on_reply(&mut self, id: &str, line: &Value, out: &mut AdapterStep) {
        let result = &line["result"];
        let failure = line.get("error").filter(|error| !error.is_null());
        let error = failure.map(describe);
        match id {
            INITIALIZE => self.on_initialized(result, error, out),
            SESSION => self.on_session(result, error, out),
            SETTING => self.on_setting(result, error, out),
            _ if self.prompt.as_ref().is_some_and(|it| it.id == id) => {
                let is_refusal =
                    failure.is_some_and(|error| REFUSALS.iter().any(|code| error["code"] == *code));
                if !is_refusal {
                    self.enter(out);
                }
                self.on_prompt_reply(result, error, out);
            }
            _ => out.report("unexpected reply", line),
        }
    }

    fn on_initialized(&mut self, result: &Value, error: Option<String>, out: &mut AdapterStep) {
        if let Some(error) = error {
            let detail = format!("it was asked for ACP version {VERSION}: {error}");
            return self.give_up("handshake_failed", &detail, out);
        }
        let name = text(result, "/agentInfo/name").unwrap_or(&self.agent);
        let version = text(result, "/agentInfo/version").or(self.request.cli_version.as_deref());
        self.agent = match version {
            Some(version) => format!("{name} {version}"),
            None => name.into(),
        };
        let spoken = &result["protocolVersion"];
        if *spoken != json!(VERSION) {
            let detail =
                format!("it speaks ACP version {spoken}, and Meridian only version {VERSION}");
            return self.give_up("protocol_changed", &detail, out);
        }
        let can = &result["agentCapabilities"];
        let mut params = json!({ "cwd": self.request.cwd, "mcpServers": [] });
        let method = match &self.request.mode {
            SessionMode::Fresh => "session/new",
            SessionMode::Resume(id) => {
                params["sessionId"] = json!(id);
                if can["sessionCapabilities"]["resume"].is_object() {
                    "session/resume"
                } else if can["loadSession"] == true {
                    "session/load"
                } else {
                    return self.give_up("resume_failed", "it can't resume a session", out);
                }
            }
            // Not stable yet, so some agents don't have it.
            SessionMode::Fork(id) => {
                if !can["sessionCapabilities"]["fork"].is_object() {
                    return self.give_up("fork_failed", "it can't fork a session", out);
                }
                params["sessionId"] = json!(id);
                "session/fork"
            }
        };
        call(SESSION, method, params, out);
    }

    fn on_session(&mut self, result: &Value, error: Option<String>, out: &mut AdapterStep) {
        let failure = self.request.mode.failure();
        if let Some(error) = error {
            return self.give_up(failure, &error, out);
        }
        // A resumed session's reply has none.
        let named = text_if_any(result, "sessionId").ok();
        let id = match (named.filter(|_| result.is_object()), &self.request.mode) {
            (Some(Some(id)), _) => id.to_owned(),
            (Some(None), SessionMode::Resume(id)) => id.clone(),
            _ => return self.give_up("protocol_changed", "no session, or one without its ID", out),
        };
        if let Some(why) = self.request.mode.rejects(&id) {
            return self.give_up(failure, why, out);
        }
        self.session_id = id;
        self.set_next(result, out);
    }

    /// `state` holds the settings as they are now. Once all are as asked, the conversation is open.
    fn set_next(&mut self, state: &Value, out: &mut AdapterStep) {
        if let Some(setting) = self.settings.front() {
            let Some(id) = option(state, setting.category).and_then(|it| text(it, "/id")) else {
                let detail = format!("it has no setting for the {}", setting.name);
                return self.give_up("setting_refused", &detail, out);
            };
            let params = json!({
                "sessionId": self.session_id,
                "configId": id,
                "value": setting.value,
            });
            return call(SETTING, "session/set_config_option", params, out);
        }
        self.link = Link::Ready;
        // Only now: a conversation that never opened has no message, nor the system prompt.
        let native_id = self.session_id.clone();
        out.events.push(HarnessEvent::NativeBound { native_id });
    }

    fn on_setting(&mut self, result: &Value, error: Option<String>, out: &mut AdapterStep) {
        let Some(Setting {
            name,
            category,
            value,
        }) = self.settings.pop_front()
        else {
            return;
        };
        if let Some(error) = error {
            let detail = format!("the {name} {value:?}: {error}");
            return self.give_up("setting_refused", &detail, out);
        }
        match option(result, category).and_then(|it| text(it, "/currentValue")) {
            Some(current) if current == value => self.set_next(result, out),
            Some(current) => {
                let detail = format!("the {name} {value:?}: it runs on {current:?}");
                self.give_up("setting_refused", &detail, out);
            }
            None => {
                let detail = format!("no {name} in the reply that sets it");
                self.give_up("protocol_changed", &detail, out);
            }
        }
    }

    /// The agent works on the open prompt.
    fn enter(&mut self, out: &mut AdapterStep) {
        if let Some(prompt) = self.prompt.as_mut().filter(|prompt| !prompt.started) {
            prompt.started = true;
            self.preamble.arrived();
            let message_ids = vec![prompt.id.clone()];
            let saved = message_ids.clone();
            out.events
                .push(HarnessEvent::ExecutionStarted { message_ids });
            out.saved(saved);
        }
    }

    fn on_update(&mut self, line: &Value, out: &mut AdapterStep) {
        // Until then an agent may repeat the conversation so far.
        let Link::Ready = self.link else {
            return;
        };
        let params = &line["params"];
        match text(params, "/sessionId") {
            Some(id) if id == self.session_id => {}
            // A subagent's.
            Some(_) => return,
            None => {
                if let Some(prompt) = &mut self.prompt {
                    prompt.changed = Some("session/update without a session's ID");
                }
                return out.report("session/update/no_session", line);
            }
        }
        let update = &params["update"];
        let kind = text(update, "/sessionUpdate").unwrap_or("untyped");
        // An agent may start to work by itself. It doesn't say when that ends, so it is no execution.
        if self.prompt.is_none() {
            return out.report_unless(IGNORED, &format!("session/update/{kind}"), line);
        }
        if let "agent_message_chunk" | "agent_thought_chunk" | "tool_call" = kind {
            self.enter(out);
        }
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        match kind {
            "agent_message_chunk" => prompt.on_chunk(update, false, out),
            "agent_thought_chunk" => prompt.on_chunk(update, true, out),
            "tool_call" | "tool_call_update" => prompt.on_tool(update, kind == "tool_call", out),
            _ => out.report_unless(IGNORED, &format!("session/update/{kind}"), line),
        }
    }

    fn on_prompt_reply(&mut self, result: &Value, error: Option<String>, out: &mut AdapterStep) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        let failed = |reason: &str, what: &str| {
            let detail = format!("{}: {what}", self.agent);
            failed(reason, Some(detail))
        };
        if let Some(reason) = error {
            out.events.push(match prompt.started {
                true => failed("agent_error", &reason),
                false => HarnessEvent::MessageFailed {
                    id: prompt.id,
                    reason,
                },
            });
            return;
        }
        // Not in the protocol yet, but where it is, it is of this prompt alone.
        let counts = &result["usage"];
        let mut usage = Usage::default();
        usage.update(counts, USAGE);
        if let Some(total) = counts["totalTokens"].as_u64() {
            let input = usage.input + usage.cache_read + usage.cache_write;
            usage.output = usage.output.max(total.saturating_sub(input));
        }
        out.respond(usage);
        out.events
            .push(match (text(result, "/stopReason"), prompt.changed) {
                // Agents differ in which of the two they call an execution that ends with the refusal.
                (Some("end_turn" | "cancelled"), None) if prompt.denied && !prompt.interrupting => {
                    failed(
                        "permission_denied",
                        "it stopped when a permission was refused",
                    )
                }
                (Some("end_turn"), None) => HarnessEvent::ExecutionCompleted {
                    text: prompt.answer,
                },
                (Some("end_turn"), Some(what)) => failed("protocol_changed", what),
                (Some("cancelled"), _) => cancelled(),
                (Some(reason @ ("max_tokens" | "max_turn_requests" | "refusal")), _) => {
                    failed(reason, "it ended without finishing")
                }
                (Some(reason), _) => failed(
                    "protocol_changed",
                    &format!("the unknown stopReason {reason}"),
                ),
                (None, _) => failed("protocol_changed", "a prompt's reply without stopReason"),
            });
    }

    /// The agent waits for the answer to every one of these, with a prompt open or not.
    fn on_request(&mut self, method: &str, rpc_id: &Value, line: &Value, out: &mut AdapterStep) {
        let params = &line["params"];
        if method != "session/request_permission" {
            let error = json!({ "code": -32601, "message": "Method not found" });
            answer(rpc_id, "error", &error, out);
            return out.report(method, line);
        }
        let call = &params["toolCall"];
        let (Some(options), Some(call_id)) =
            (params["options"].as_array(), text(call, "/toolCallId"))
        else {
            let error = json!({ "code": -32602, "message": "Invalid params" });
            answer(rpc_id, "error", &error, out);
            let detail = "a permission request without its options or its tool call";
            return self.give_up("protocol_changed", detail, out);
        };
        if self.prompt.as_ref().is_some_and(|it| it.interrupting) {
            return answer(rpc_id, "result", &no_choice(), out);
        }
        if text(params, "/sessionId") == Some(&self.session_id) {
            self.enter(out);
        }
        let started = self.prompt.as_ref().and_then(|it| it.tools.get(call_id));
        let tool = started.cloned().unwrap_or_else(|| tool_name(call));
        // An agent counts from 0 in every process, so its ID alone would fit a later request too.
        let id = format!("{call_id}:{rpc_id}");
        let summary = text(call, "/rawInput/command")
            .or_else(|| text(call, "/rawInput/file_path"))
            .or_else(|| text(call, "/rawInput/path"))
            .or_else(|| text(call, "/title"))
            .map(str::to_owned);
        out.events.push(HarnessEvent::PermissionOpened {
            id: id.clone(),
            tool,
            detail: call.clone(),
            summary,
        });
        let permission = Permission {
            rpc_id: rpc_id.clone(),
            call_id: call_id.into(),
            options: options.clone(),
        };
        self.permissions.insert(id, permission);
    }

    /// Close these requests, and answer them: an agent waits even for one that no longer matters.
    fn withdraw(
        &mut self,
        gone: impl Fn(&Permission) -> bool,
        field: &str,
        content: &Value,
        out: &mut AdapterStep,
    ) {
        self.permissions.retain(|id, permission| {
            let gone = gone(permission);
            if gone {
                answer(&permission.rpc_id, field, content, out);
                out.events.push(withdrawn(id));
            }
            !gone
        });
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        let detail = format!("{}: {detail}", self.agent);
        let broken = format!("{reason}: {detail}");
        if let Some(prompt) = self.prompt.take() {
            out.events.push(match prompt.started {
                true => failed(reason, Some(detail)),
                false => HarnessEvent::MessageUnknown { id: prompt.id },
            });
        }
        self.link = Link::Broken(broken);
        out.request_signal_interrupt = true;
    }

    fn owes(&self) -> Vec<(String, u64)> {
        let mut owed = Vec::new();
        if let Link::Opening = self.link {
            owed.push(("the open conversation".into(), REPLY_LIMIT_MS));
        }
        if let Some(prompt) = &self.prompt {
            if !prompt.started {
                let sign = format!("a sign of work on message {}", prompt.id);
                owed.push((sign, FIRST_SIGN_LIMIT_MS));
            }
            if prompt.interrupting {
                owed.push((
                    "the end of an interrupted execution".into(),
                    INTERRUPT_LIMIT_MS,
                ));
            }
        }
        owed
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        self.owed.update(self.owes());
        let running = self.prompt.as_ref().is_some_and(|it| it.started);
        let asking = !self.permissions.is_empty();
        self.phase.update(running, asking, &mut out);
        out
    }
}

impl Prompt {
    fn on_chunk(&mut self, update: &Value, reasoning: bool, out: &mut AdapterStep) {
        let content = &update["content"];
        let piece = match (text(content, "/type"), text(content, "/text")) {
            (Some("text"), Some(piece)) => piece,
            (Some("text") | None, _) => {
                self.changed = Some("a piece of a message without its text");
                return;
            }
            // An image or a link.
            _ => return,
        };
        if !reasoning && !piece.is_empty() {
            let id = text(update, "/messageId");
            if self.answer_ended || (id.is_some() && id != self.answer_id.as_deref()) {
                self.answer.clear();
            }
            self.answer_ended = false;
            self.denied = false;
            self.answer_id = id.map(str::to_owned);
            self.answer.push_str(piece);
        }
        out.stream(Some(piece), reasoning);
    }

    fn on_tool(&mut self, update: &Value, is_new: bool, out: &mut AdapterStep) {
        let Some(id) = text(update, "/toolCallId") else {
            self.changed = Some("a tool call without its ID");
            return;
        };
        if is_new && !self.tools.contains_key(id) {
            self.answer_ended = true;
            let name = tool_name(update);
            self.tools.insert(id.into(), name.clone());
            let id = id.into();
            out.events.push(HarnessEvent::ToolStart {
                id,
                name,
                subagent: None,
                input: None,
            });
        }
        let status = text(update, "/status");
        if let Some("completed" | "failed") = status
            && let Some(name) = self.tools.remove(id)
        {
            out.events.push(HarnessEvent::ToolEnd {
                id: id.into(),
                name,
                is_error: status == Some("failed"),
                subagent: None,
                result: None,
            });
        }
    }
}

impl CliAdapter for AcpAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        Acp.capabilities()
    }

    fn readiness(&self) -> Readiness {
        match &self.link {
            Link::Ready => Readiness::Ready,
            Link::New | Link::Opening => Readiness::NotYet,
            Link::Broken(reason) => Readiness::Never(reason.clone()),
        }
    }

    fn on_message_waiting(&mut self, _: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Link::New = self.link {
            self.link = Link::Opening;
            // No files and no terminal: an agent given ours may leave a cancelled command running.
            let params = json!({
                "protocolVersion": VERSION,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": "meridian-engine",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            });
            call(INITIALIZE, "initialize", params, &mut out);
        }
        self.finish(out)
    }

    fn on_stdout_line(&mut self, line: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        if matches!(self.link, Link::Broken(_)) {
            return out;
        }
        if line.starts_with("Content-Length:") {
            // JSON-RPC's other framing. An agent in it doesn't read our lines.
            let detail = "it doesn't write one message a line";
            self.give_up("protocol_changed", detail, &mut out);
        } else if let Some(line) = out.parse(line) {
            self.on_line(&line, &mut out);
        }
        self.finish(out)
    }

    /// The core never asks to join: `can_join_mid_execution` is false.
    fn on_send_message(&mut self, id: &str, text: &str, _join_active: bool) -> AdapterStep {
        let mut out = AdapterStep::default();
        let params = json!({
            "sessionId": self.session_id,
            "prompt": [{ "type": "text", "text": self.preamble.before(text) }],
        });
        call(id, "session/prompt", params, &mut out);
        self.prompt = Some(Prompt {
            id: id.into(),
            ..Prompt::default()
        });
        self.finish(out)
    }

    /// The protocol has no place for the message.
    fn on_answer_permission(&mut self, id: &str, allow: bool, _: Option<&str>) -> AdapterStep {
        let mut out = AdapterStep::default();
        let Some(asked) = self.permissions.remove(id) else {
            return out;
        };
        // Never the kinds that hold for longer than this one request.
        let pick = |kind: &str| {
            let option = asked.options.iter().find(|option| option["kind"] == kind)?;
            Some(option["optionId"].clone())
        };
        let allowed = pick("allow_once").filter(|_| allow);
        let decision = if allowed.is_some() { "allow" } else { "deny" };
        if let Some(prompt) = &mut self.prompt {
            prompt.denied = allowed.is_none();
        }
        let result = match allowed.or_else(|| pick("reject_once")) {
            Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
            None => no_choice(),
        };
        answer(&asked.rpc_id, "result", &result, &mut out);
        out.events.push(HarnessEvent::PermissionClosed {
            id: id.into(),
            decision: decision.into(),
            tool_id: Some(asked.call_id),
        });
        self.finish(out)
    }

    /// The core waits with it for the execution's start. That matters: an agent can lose one that comes right
    /// after the prompt.
    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(prompt) = &mut self.prompt {
            prompt.interrupting = true;
            let params = json!({ "sessionId": self.session_id });
            out.write(json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": params }));
            self.withdraw(|_| true, "result", &no_choice(), &mut out);
        }
        self.finish(out)
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(owed) = self.owed.overdue(now_ms) {
            let why = format!("{owed} never came");
            self.give_up("protocol_changed", &why, &mut out);
        }
        self.finish(out)
    }
}

fn call(id: &str, method: &str, params: Value, out: &mut AdapterStep) {
    out.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
}

fn answer(rpc_id: &Value, field: &str, content: &Value, out: &mut AdapterStep) {
    out.write(json!({ "jsonrpc": "2.0", "id": rpc_id, field: content }));
}

fn no_choice() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

/// The one of the agent's settings that is of this category.
fn option<'a>(state: &'a Value, category: &str) -> Option<&'a Value> {
    let options = state["configOptions"].as_array()?;
    options.iter().find(|option| option["category"] == category)
}

/// Other agents are told the name of a tool that was refused, and a title can have what it was called with. Some agents give
/// only a title, which then is the name.
fn tool_name(call: &Value) -> String {
    let is_name = |it: &&str| it.chars().all(|it| it.is_ascii_alphanumeric() || it == '_');
    let name = text(call, "/name").or(text(call, "/kind"));
    let name = name.or_else(|| text(call, "/title").filter(is_name));
    name.unwrap_or("tool").into()
}

/// The message of some is only the name of its code, and the reason is in the data.
fn describe(error: &Value) -> String {
    let message = text(error, "/message").unwrap_or("unnamed error");
    let reason = ["/data", "/data/details", "/data/detail"];
    match reason.iter().find_map(|pointer| text(error, pointer)) {
        Some(reason) => format!("{message} ({reason})"),
        None => message.into(),
    }
}
