//! Codex, as `codex app-server --stdio`: JSON-RPC both ways.

use crate::contract::{
    AdapterStep, Harness, HarnessCapabilities, LaunchError, LaunchPlan, LaunchRequest, Phase,
    SessionMode, StdioAdapter, Timer, Usage, failed, text,
};
use crate::events::HarnessEvent;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

/// How long Codex may take over a request. Resuming a long conversation takes seconds.
const REPLY_LIMIT_MS: u64 = 120_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;

/// Our own requests' IDs. A message's request carries the message's ID.
const INITIALIZE: &str = "engine:initialize";
const CONFIG: &str = "engine:config";
const THREAD: &str = "engine:thread";
const INTERRUPT: &str = "engine:interrupt";

const USAGE: [&str; 4] = [
    "inputTokens",
    "outputTokens",
    "cachedInputTokens",
    "cacheWriteInputTokens",
];

const TOOLS: &str = "mcpToolCall commandExecution fileChange webSearch dynamicToolCall \
    collabAgentToolCall imageView imageGeneration sleep";

const QUOTA: &str = "usageLimitExceeded apiKeySpendLimitExceeded projectSpendLimitExceeded \
    organizationSpendLimitExceeded gatewaySpendLimitExceeded";

/// How `usageLimitExceeded` begins when the plan never had Codex.
const PLAN_WITHOUT_CODEX: &str = "To use Codex with your ChatGPT plan";

/// Known, and nothing the engine reports. A final `error` comes again with the execution's end.
const IGNORED: &str = "error warning configWarning deprecationNotice guardianWarning \
    thread/started thread/status/changed thread/name/updated thread/settings/updated \
    thread/goal/updated thread/goal/cleared thread/compacted thread/closed \
    thread/environment/connected thread/environment/disconnected thread/readState/changed \
    turn/diff/updated turn/plan/updated turn/moderationMetadata hook/started hook/completed \
    item/plan/delta item/reasoning/summaryPartAdded item/commandExecution/outputDelta \
    item/commandExecution/terminalInteraction item/fileChange/outputDelta \
    item/fileChange/patchUpdated item/mcpToolCall/progress item/autoApprovalReview/started \
    item/autoApprovalReview/completed mcpServer/startupStatus/updated account/updated \
    account/rateLimits/updated app/list/updated skills/changed remoteControl/status/changed \
    model/rerouted model/verification model/safetyBuffering/updated";

pub(crate) struct Codex;

impl Harness for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn session_variable(&self) -> Option<&'static str> {
        Some("CODEX_SESSION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            can_resume: true,
            can_fork: true,
            can_join_mid_execution: true,
            can_interrupt: true,
            supports_permissions: true,
            // A command that it left running may go on.
            reports_background: false,
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            late_results_follow_the_screen: false,
            tui_has_server: true,
            closing_check: true,
            default_cache_lifetime_secs: None,
            min_version: "0.179.0",
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        if matches!(request.mode, SessionMode::Fork(_)) && request.model.is_none() {
            return Err(LaunchError::ForkWithoutModel { cli: self.name() });
        }
        LaunchPlan::new(self, request, "codex", args(request), Some("CODEX_HOME"))
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn StdioAdapter> {
        Box::new(CodexAdapter::new(request))
    }
}

fn args(request: &LaunchRequest) -> Vec<OsString> {
    let mut args = vec!["app-server", "--stdio"];
    if request.lockdown {
        // The user's hooks stay on, and one can approve: a host's own rules may be a hook too.
        // An `allow` rule in the user's `rules/` also runs unasked. No setting stops it.
        args.extend([
            "-c",
            r#"sandbox_mode="read-only""#,
            "-c",
            r#"approval_policy="on-request""#,
            "-c",
            r#"approvals_reviewer="user""#,
            "-c",
            r#"web_search="disabled""#,
            // They carry a second web search, which doesn't ask.
            "--disable",
            "apps",
        ]);
    }
    args.into_iter().map(OsString::from).collect()
}

struct CodexAdapter {
    request: LaunchRequest,
    link: Link,
    sending: Option<Sending>,
    execution: Option<Execution>,
    /// The conversation's count so far, a fork's with its parent's. Unknown after a resume or a fork until
    /// Codex says it.
    total: Option<Usage>,
    permissions: BTreeMap<String, Permission>,
    phase: Phase,
    /// Runs while Codex owes a reply, or an interrupted execution its end.
    reply_timer: Timer,
}

enum Link {
    /// The first message opens it.
    New,
    Opening,
    /// With the thread's ID.
    Ready(String),
    /// Why this process can't be used any more.
    Broken(String),
}

/// The one message no execution carries yet.
enum Sending {
    /// Not written: the thread isn't open.
    Held { id: String, text: String },
    /// Written as `turn/start`.
    Start(String),
    /// Written as `turn/steer`.
    Steer { id: String, accepted: bool },
}

#[derive(Default)]
struct Execution {
    /// Codex calls an execution a turn.
    turn_id: String,
    interrupting: bool,
    /// The last whole message.
    answer: String,
    /// Messages whose text came in pieces. The whole text comes again.
    streamed: BTreeSet<String>,
    /// A part of the execution that couldn't be read.
    changed: Option<&'static str>,
}

struct Permission {
    rpc_id: Value,
    method: String,
    params: Value,
}

impl CodexAdapter {
    fn new(request: &LaunchRequest) -> Self {
        Self {
            total: match request.mode {
                SessionMode::Fresh => Some(Usage::default()),
                SessionMode::Resume(_) | SessionMode::Fork(_) => None,
            },
            request: request.clone(),
            link: Link::New,
            sending: None,
            execution: None,
            permissions: BTreeMap::new(),
            phase: Phase::default(),
            reply_timer: Timer::Off,
        }
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        match (text(line, "/method"), line.get("id")) {
            (Some(method), Some(id)) => self.on_request(method, id, line, out),
            (Some(method), None) => self.on_notification(method, line, out),
            (None, Some(id)) => self.on_reply(id.as_str().unwrap_or_default(), line, out),
            (None, None) => out.report("untyped", line),
        }
    }

    fn call(&mut self, id: &str, method: &str, params: Value, out: &mut AdapterStep) {
        self.reply_timer = Timer::Armed(REPLY_LIMIT_MS);
        out.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    fn on_reply(&mut self, id: &str, line: &Value, out: &mut AdapterStep) {
        let result = &line["result"];
        let error = line.get("error").filter(|error| !error.is_null());
        let error = error.map(|error| text(error, "/message").unwrap_or("unnamed error"));
        match id {
            INITIALIZE | CONFIG if error.is_some() => {
                self.give_up("handshake_failed", error.unwrap_or_default(), out);
            }
            INITIALIZE => {
                out.write(json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
                if self.request.lockdown {
                    let params = json!({ "cwd": self.request.cwd, "excludeOrigins": true });
                    self.call(CONFIG, "config/read", params, out);
                } else {
                    self.open_thread(Map::new(), out);
                }
            }
            CONFIG => {
                // A server the user set to approve its own tools would never ask. Only the
                // thread's own table can turn it off: it replaces the launch flags'.
                let Some(config) = result["config"].as_object() else {
                    return self.give_up("protocol_changed", "config/read without config", out);
                };
                let servers = config.get("mcp_servers").and_then(Value::as_object);
                let names = servers.into_iter().flat_map(Map::keys);
                let off = names.map(|name| (name.clone(), json!({ "enabled": false })));
                self.open_thread(off.collect(), out);
            }
            THREAD => self.on_thread(result, error, out),
            INTERRUPT => {}
            _ => self.on_message_reply(id, result, error, out),
        }
    }

    fn open_thread(&mut self, mcp_servers: Map<String, Value>, out: &mut AdapterStep) {
        let request = &self.request;
        let mut params = json!({ "cwd": request.cwd });
        if let Some(model) = &request.model {
            params["model"] = json!(model);
        }
        if request.lockdown {
            // A thread with a history otherwise keeps what it was saved with.
            params["sandbox"] = json!("read-only");
            params["approvalPolicy"] = json!("on-request");
            params["approvalsReviewer"] = json!("user");
        }
        if !mcp_servers.is_empty() {
            params["config"] = json!({ "mcp_servers": mcp_servers });
        }
        let method = match &request.mode {
            SessionMode::Fresh => {
                // Codex takes no notice of it in a thread that has a history.
                if let Some(prompt) = &request.system_prompt {
                    params["developerInstructions"] = json!(prompt);
                }
                "thread/start"
            }
            SessionMode::Resume(_) => "thread/resume",
            SessionMode::Fork(_) => "thread/fork",
        };
        if let SessionMode::Resume(id) | SessionMode::Fork(id) = &request.mode {
            params["threadId"] = json!(id);
            params["excludeTurns"] = json!(true);
        }
        self.call(THREAD, method, params, out);
    }

    fn on_thread(&mut self, result: &Value, error: Option<&str>, out: &mut AdapterStep) {
        let failure = self.request.mode.failure();
        if let Some(error) = error {
            return self.give_up(failure, error, out);
        }
        let Some(id) = text(result, "/thread/id") else {
            return self.give_up("protocol_changed", "a thread without its ID", out);
        };
        if let Some(why) = self.request.mode.rejects(id) {
            return self.give_up(failure, why, out);
        }
        self.link = Link::Ready(id.into());
        let native_id = id.into();
        out.events.push(HarnessEvent::NativeBound { native_id });
        if let Some(Sending::Held { id, text }) = self.sending.take() {
            self.send(id, &text, false, out);
        }
    }

    fn send(&mut self, id: String, text: &str, join: bool, out: &mut AdapterStep) {
        let Link::Ready(thread_id) = &self.link else {
            return;
        };
        let mut params = json!({
            "threadId": thread_id,
            "clientUserMessageId": id,
            "input": [{ "type": "text", "text": text }],
        });
        let method = match self.execution.as_ref().filter(|_| join) {
            Some(execution) => {
                params["expectedTurnId"] = json!(execution.turn_id);
                let id = id.clone();
                let accepted = false;
                self.sending = Some(Sending::Steer { id, accepted });
                "turn/steer"
            }
            None => {
                if let Some(effort) = &self.request.effort {
                    params["effort"] = json!(effort);
                }
                self.sending = Some(Sending::Start(id.clone()));
                "turn/start"
            }
        };
        self.call(&id, method, params, out);
    }

    fn on_message_reply(
        &mut self,
        id: &str,
        result: &Value,
        error: Option<&str>,
        out: &mut AdapterStep,
    ) {
        let message = id.to_owned();
        match (&mut self.sending, error) {
            (Some(Sending::Start(sent)), Some(error)) if sent == id => {
                self.sending = None;
                let reason = error.into();
                let id = message;
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            }
            (Some(Sending::Start(sent)), None) if sent == id => {
                let turn_id = text(result, "/turn/id").unwrap_or_default();
                self.enter(turn_id, Some(message), out);
                if turn_id.is_empty() {
                    self.give_up("protocol_changed", "turn/start without a turn's ID", out);
                }
            }
            // Codex took nothing: the execution just ended, or is of a kind that takes no message.
            (Some(Sending::Steer { id: sent, .. }), Some(_)) if sent == id => {
                self.sending = None;
                out.events
                    .push(HarnessEvent::MessageRefused { id: message });
            }
            (Some(Sending::Steer { id: sent, accepted }), None) if sent == id => {
                *accepted = true;
                if self.execution.is_none() {
                    self.settle_steer(out);
                }
            }
            _ => {}
        }
    }

    /// A message accepted into an execution that ended without reading it. One still unanswered may
    /// yet be refused, and then it can be sent again.
    fn settle_steer(&mut self, out: &mut AdapterStep) {
        if let Some(Sending::Steer { id, accepted: true }) = &self.sending {
            let id = id.clone();
            self.sending = None;
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
    }

    /// An execution starts, or the running one takes the message.
    fn enter(&mut self, turn_id: &str, message: Option<String>, out: &mut AdapterStep) {
        if message.is_some() {
            self.sending = None;
        }
        let message_ids: Vec<_> = message.into_iter().collect();
        if self
            .execution
            .as_ref()
            .is_some_and(|execution| execution.turn_id == turn_id)
        {
            if !message_ids.is_empty() {
                out.events
                    .push(HarnessEvent::ExecutionJoined { message_ids });
            }
            return;
        }
        self.execution = Some(Execution {
            turn_id: turn_id.into(),
            ..Default::default()
        });
        out.events
            .push(HarnessEvent::ExecutionStarted { message_ids });
    }

    fn on_notification(&mut self, method: &str, line: &Value, out: &mut AdapterStep) {
        let params = &line["params"];
        // One connection carries every thread, a subagent's too. A resume may repeat old executions.
        let Link::Ready(thread_id) = &self.link else {
            return;
        };
        if text(params, "/threadId").is_some_and(|id| id != thread_id) {
            return;
        }
        match method {
            "turn/started" => match text(params, "/turn/id") {
                // The reply to `turn/start` says whose it is.
                _ if matches!(self.sending, Some(Sending::Start(_))) => {}
                Some(id) => self.enter(id, None, out),
                None => self.give_up("protocol_changed", "turn/started without an ID", out),
            },
            "turn/completed" => self.on_turn_completed(&params["turn"], out),
            "item/started" => self.on_item(params, true, out),
            "item/completed" => self.on_item(params, false, out),
            "item/agentMessage/delta" => {
                if let Some(execution) = &mut self.execution {
                    let id = text(params, "/itemId").unwrap_or_default();
                    if !execution.streamed.contains(id) {
                        execution.streamed.insert(id.into());
                    }
                    out.stream(text(params, "/delta"), false);
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                if self.execution.is_some() {
                    out.stream(text(params, "/delta"), true);
                }
            }
            "thread/tokenUsage/updated" => self.on_usage(params, out),
            "serverRequest/resolved" => {
                let resolved = &params["requestId"];
                self.withdraw(|_, permission| permission.rpc_id == *resolved, out);
            }
            _ => out.report_unless(IGNORED, method, line),
        }
    }

    fn on_item(&mut self, params: &Value, started: bool, out: &mut AdapterStep) {
        let item = &params["item"];
        let kind = text(item, "/type").unwrap_or("untyped");
        if kind == "userMessage" {
            let sent = match &self.sending {
                Some(Sending::Start(id) | Sending::Steer { id, .. }) => Some(id.clone()),
                _ => None,
            };
            if let (Some(turn_id), true) = (
                text(params, "/turnId"),
                sent.is_some() && sent.as_deref() == text(item, "/clientId"),
            ) {
                self.enter(turn_id, sent, out);
            }
            return;
        }
        let Some(execution) = &mut self.execution else {
            return;
        };
        match kind {
            "agentMessage" if !started => match text(item, "/text") {
                Some(whole) => {
                    let id = text(item, "/id").unwrap_or_default();
                    if !execution.streamed.remove(id) {
                        out.stream(Some(whole), false);
                    }
                    execution.answer = whole.into();
                }
                None => execution.changed = Some("agentMessage without text"),
            },
            "contextCompaction" => self.phase.compacting = started,
            _ if TOOLS.split_whitespace().any(|tool| tool == kind) => {
                let id = text(item, "/id").unwrap_or_default().to_owned();
                let name = match (text(item, "/server"), text(item, "/tool")) {
                    (Some(server), Some(tool)) => format!("mcp__{server}__{tool}"),
                    (None, Some(tool)) => tool.into(),
                    _ => kind.into(),
                };
                out.events.push(if started {
                    HarnessEvent::ToolStart { id, name }
                } else {
                    let status = text(item, "/status");
                    let is_error = matches!(status, Some("failed" | "declined"));
                    HarnessEvent::ToolEnd { id, name, is_error }
                });
            }
            _ => {}
        }
    }

    /// Codex counts the whole conversation, earlier processes' part too, once per model call. A resumed or
    /// forked thread begins with its history's last count again, which is of no execution here.
    fn on_usage(&mut self, params: &Value, out: &mut AdapterStep) {
        let usage = &params["tokenUsage"];
        let (mut total, mut last) = (Usage::default(), Usage::default());
        total.update(&usage["total"], USAGE);
        last.update(&usage["last"], USAGE);
        let mut spent = match self.total.replace(total) {
            Some(before) => total.since(before),
            None => last,
        };
        // Codex's input includes what the cache read and wrote.
        spent.input = spent
            .input
            .saturating_sub(spent.cache_read + spent.cache_write);
        let turn_id = text(params, "/turnId");
        if let Some(execution) = &self.execution
            && turn_id.is_none_or(|id| id == execution.turn_id)
        {
            out.respond(spent);
        }
    }

    fn on_turn_completed(&mut self, ended: &Value, out: &mut AdapterStep) {
        let id = text(ended, "/id");
        let Some(execution) = self
            .execution
            .take_if(|execution| id.is_none_or(|id| execution.turn_id == id))
        else {
            return;
        };
        let changed = |what: &str| failed("protocol_changed", Some(format!("Codex: {what}")));
        let ending = match (text(ended, "/status"), execution.changed) {
            (Some("completed"), None) => HarnessEvent::ExecutionCompleted {
                text: execution.answer,
            },
            (Some("completed"), Some(what)) => changed(what),
            (Some("interrupted"), _) => HarnessEvent::ExecutionCancelled {
                interrupt_id: None,
                text: String::new(),
            },
            (Some("failed"), _) => {
                let message = text(ended, "/error/message").unwrap_or_default();
                let info = &ended["error"]["codexErrorInfo"];
                let keys = info.as_object().and_then(|info| info.keys().next());
                let info = info
                    .as_str()
                    .or(keys.map(String::as_str))
                    .unwrap_or("other");
                let spent = QUOTA.split_whitespace().any(|quota| quota == info)
                    && !message.starts_with(PLAN_WITHOUT_CODEX);
                let reason = if spent { "out_of_quota" } else { info };
                failed(reason, Some(message.into()))
            }
            (Some(status), _) => changed(&format!("the turn's unknown status {status}")),
            (None, _) => changed("turn/completed without a status"),
        };
        self.end_execution(&execution.turn_id, ending, out);
    }

    fn end_execution(&mut self, turn_id: &str, ending: HarnessEvent, out: &mut AdapterStep) {
        self.settle_steer(out);
        self.withdraw(|_, it| text(&it.params, "/turnId") == Some(turn_id), out);
        out.events.push(ending);
    }

    /// Codex waits for the answer to every one of these.
    fn on_request(&mut self, method: &str, rpc_id: &Value, line: &Value, out: &mut AdapterStep) {
        let params = &line["params"];
        let tool = match method {
            "item/commandExecution/requestApproval" => "commandExecution",
            "item/fileChange/requestApproval" => "fileChange",
            "item/permissions/requestApproval" => "permissions",
            "item/tool/requestUserInput" => "requestUserInput",
            "mcpServer/elicitation/request" => text(params, "/serverName").unwrap_or("mcp"),
            _ => {
                let error = json!({ "code": -32601, "message": "Method not found" });
                out.write(json!({ "jsonrpc": "2.0", "id": rpc_id, "error": error }));
                return out.report(method, line);
            }
        };
        // Codex counts from 0 in every process, so its ID alone would fit a later request too.
        let within = text(params, "/turnId").or(text(params, "/threadId"));
        let id = format!("{}:{rpc_id}", within.unwrap_or_default());
        out.events.push(HarnessEvent::PermissionOpened {
            id: id.clone(),
            tool: tool.into(),
            detail: params.clone(),
        });
        let permission = Permission {
            rpc_id: rpc_id.clone(),
            method: method.into(),
            params: params.clone(),
        };
        self.permissions.insert(id, permission);
    }

    fn withdraw(&mut self, gone: impl Fn(&str, &Permission) -> bool, out: &mut AdapterStep) {
        self.permissions.retain(|id, permission| {
            let gone = gone(id, permission);
            if gone {
                out.events.push(HarnessEvent::PermissionClosed {
                    id: id.clone(),
                    decision: "withdrawn".into(),
                });
            }
            !gone
        });
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        let broken = format!("{reason}: {detail}");
        match self.sending.take() {
            Some(Sending::Held { id, .. }) => {
                let reason = broken.clone();
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            }
            Some(Sending::Start(id) | Sending::Steer { id, .. }) => {
                out.events.push(HarnessEvent::MessageUnknown { id });
            }
            None => {}
        }
        if let Some(execution) = self.execution.take() {
            let ending = failed(reason, Some(format!("Codex: {detail}")));
            self.end_execution(&execution.turn_id, ending, out);
        }
        self.link = Link::Broken(broken);
        out.request_signal_interrupt = true;
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        let owed = match &self.sending {
            Some(Sending::Steer { accepted, .. }) => !accepted,
            Some(_) => true,
            None => false,
        };
        if !owed
            && !self
                .execution
                .as_ref()
                .is_some_and(|execution| execution.interrupting)
        {
            self.reply_timer = Timer::Off;
        }
        let asking = !self.permissions.is_empty();
        self.phase
            .update(self.execution.is_some(), asking, &mut out);
        out
    }
}

impl StdioAdapter for CodexAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        Codex.capabilities()
    }

    fn on_stdout_line(&mut self, line: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        if !matches!(self.link, Link::Broken(_))
            && let Some(line) = out.parse(line)
        {
            self.on_line(&line, &mut out);
        }
        self.finish(out)
    }

    fn on_send_message(&mut self, id: &str, text: &str, join_active: bool) -> AdapterStep {
        let mut out = AdapterStep::default();
        let (id, text) = (id.to_owned(), text.to_owned());
        match &self.link {
            Link::Broken(reason) => {
                let reason = reason.clone();
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            }
            Link::Ready(_) => self.send(id, &text, join_active, &mut out),
            Link::New => {
                self.sending = Some(Sending::Held { id, text });
                self.link = Link::Opening;
                let version = env!("CARGO_PKG_VERSION");
                let params = json!({
                    "clientInfo": { "name": "meridian-engine", "version": version },
                    "capabilities": { "experimentalApi": true },
                });
                self.call(INITIALIZE, "initialize", params, &mut out);
            }
            Link::Opening => self.sending = Some(Sending::Held { id, text }),
        }
        out
    }

    fn on_answer_permission(
        &mut self,
        id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> AdapterStep {
        let mut out = AdapterStep::default();
        let Some(asked) = self.permissions.remove(id) else {
            return out;
        };
        // Never the answers that hold for longer than this one request.
        let result = match asked.method.as_str() {
            "item/permissions/requestApproval" => {
                let granted = match allow {
                    true => asked.params["permissions"].clone(),
                    false => json!({}),
                };
                json!({ "permissions": granted, "scope": "turn" })
            }
            "item/tool/requestUserInput" => {
                let questions = asked.params["questions"].as_array().into_iter().flatten();
                let answers: Map<_, _> = questions
                    .filter_map(|question| text(question, "/id"))
                    .filter(|_| allow)
                    .map(|id| {
                        (
                            id.to_owned(),
                            json!({ "answers": [message.unwrap_or_default()] }),
                        )
                    })
                    .collect();
                json!({ "answers": answers })
            }
            "mcpServer/elicitation/request" if allow => {
                json!({ "action": "accept", "content": {} })
            }
            "mcpServer/elicitation/request" => json!({ "action": "decline" }),
            _ => json!({ "decision": if allow { "accept" } else { "decline" } }),
        };
        out.write(json!({ "jsonrpc": "2.0", "id": asked.rpc_id, "result": result }));
        out.events.push(HarnessEvent::PermissionClosed {
            id: id.into(),
            decision: if allow { "allow" } else { "deny" }.into(),
        });
        self.finish(out)
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let (Some(execution), Link::Ready(thread_id)) = (&mut self.execution, &self.link) {
            execution.interrupting = true;
            let params = json!({ "threadId": thread_id, "turnId": execution.turn_id });
            self.call(INTERRUPT, "turn/interrupt", params, &mut out);
            self.reply_timer = Timer::Armed(INTERRUPT_LIMIT_MS);
        }
        out
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if self.reply_timer.fired(now_ms) {
            self.give_up("protocol_changed", "no answer to a request", &mut out);
        }
        self.finish(out)
    }

    fn on_process_exit(&mut self, _: Option<i32>, _: Option<i32>) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(Sending::Held { id, .. }) = self.sending.take() {
            out.events.push(HarnessEvent::MessageRefused { id });
        }
        out
    }
}
