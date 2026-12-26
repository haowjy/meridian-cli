//! Codex, as `codex app-server --stdio`: JSON-RPC both ways.

use crate::adapter::{
    AdapterStep, HarnessCapabilities, LaunchRequest, Phase, SessionMode, StdioAdapter, Timer,
    Usage, failed, text,
};
use crate::events::HarnessEvent;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

/// How long Codex may take over a request. Resuming a long conversation takes seconds.
const REPLY_LIMIT_MS: u64 = 120_000;
const STOP_LIMIT_MS: u64 = 30_000;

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

/// Known, and nothing the engine reports. A final `error` comes again with the turn's end.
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

pub(crate) fn capabilities() -> HarnessCapabilities {
    HarnessCapabilities {
        can_resume: true,
        can_fork: false,
        can_join_mid_turn: true,
        can_interrupt: true,
        supports_permissions: true,
        closing_check: true,
        default_cache_lifetime_secs: None,
        min_version: "0.179.0",
    }
}

pub(crate) fn args(request: &LaunchRequest) -> Vec<OsString> {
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

pub struct CodexAdapter {
    request: LaunchRequest,
    link: Link,
    sending: Option<Sending>,
    turn: Option<Turn>,
    /// The conversation's count so far. Unknown after a resume until Codex says it.
    total: Option<Usage>,
    permissions: BTreeMap<String, Permission>,
    phase: Phase,
    /// Runs while Codex owes a reply, or a stopped turn its end.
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

/// The one message no turn carries yet.
enum Sending {
    /// Not written: the thread isn't open.
    Held { id: String, text: String },
    /// Written as `turn/start`.
    Start(String),
    /// Written as `turn/steer`.
    Steer { id: String, accepted: bool },
}

#[derive(Default)]
struct Turn {
    id: String,
    stopping: bool,
    /// The last whole message.
    answer: String,
    /// Messages whose text came in pieces. The whole text comes again.
    streamed: BTreeSet<String>,
    /// A part of the turn that couldn't be read.
    changed: Option<&'static str>,
}

struct Permission {
    rpc_id: Value,
    method: String,
    params: Value,
}

impl CodexAdapter {
    pub fn new(request: &LaunchRequest) -> Self {
        Self {
            total: match request.mode {
                SessionMode::Fresh => Some(Usage::default()),
                SessionMode::Resume(_) => None,
            },
            request: request.clone(),
            link: Link::New,
            sending: None,
            turn: None,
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
        if let Some(prompt) = &request.system_prompt {
            params["developerInstructions"] = json!(prompt);
        }
        if request.lockdown {
            // A resumed thread otherwise keeps what it was saved with.
            params["sandbox"] = json!("read-only");
            params["approvalPolicy"] = json!("on-request");
            params["approvalsReviewer"] = json!("user");
        }
        if !mcp_servers.is_empty() {
            params["config"] = json!({ "mcp_servers": mcp_servers });
        }
        let method = match &request.mode {
            SessionMode::Fresh => "thread/start",
            SessionMode::Resume(id) => {
                params["threadId"] = json!(id);
                params["excludeTurns"] = json!(true);
                "thread/resume"
            }
        };
        self.call(THREAD, method, params, out);
    }

    fn on_thread(&mut self, result: &Value, error: Option<&str>, out: &mut AdapterStep) {
        let resumed = match &self.request.mode {
            SessionMode::Fresh => None,
            SessionMode::Resume(id) => Some(id.as_str()),
        };
        let failure = match resumed {
            Some(_) => "resume_failed",
            None => "handshake_failed",
        };
        if let Some(error) = error {
            return self.give_up(failure, error, out);
        }
        let Some(id) = text(result, "/thread/id") else {
            return self.give_up("protocol_changed", "a thread without its ID", out);
        };
        if resumed.is_some_and(|wanted| wanted != id) {
            return self.give_up(failure, "Codex opened another thread", out);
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
        let method = match self.turn.as_ref().filter(|_| join) {
            Some(turn) => {
                params["expectedTurnId"] = json!(turn.id);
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
            // Codex took nothing: the turn just ended, or is of a kind that takes no message.
            (Some(Sending::Steer { id: sent, .. }), Some(_)) if sent == id => {
                self.sending = None;
                out.events
                    .push(HarnessEvent::MessageRefused { id: message });
            }
            (Some(Sending::Steer { id: sent, accepted }), None) if sent == id => {
                *accepted = true;
                if self.turn.is_none() {
                    self.settle_steer(out);
                }
            }
            _ => {}
        }
    }

    /// A message accepted into a turn that ended without reading it. One still unanswered may
    /// yet be refused, and then it can be sent again.
    fn settle_steer(&mut self, out: &mut AdapterStep) {
        if let Some(Sending::Steer { id, accepted: true }) = &self.sending {
            let id = id.clone();
            self.sending = None;
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
    }

    /// A turn starts, or the running one takes the message.
    fn enter(&mut self, turn_id: &str, message: Option<String>, out: &mut AdapterStep) {
        if message.is_some() {
            self.sending = None;
        }
        let message_ids: Vec<_> = message.into_iter().collect();
        if self.turn.as_ref().is_some_and(|turn| turn.id == turn_id) {
            if !message_ids.is_empty() {
                out.events.push(HarnessEvent::TurnJoined { message_ids });
            }
            return;
        }
        self.turn = Some(Turn {
            id: turn_id.into(),
            ..Default::default()
        });
        out.events.push(HarnessEvent::TurnStarted { message_ids });
    }

    fn on_notification(&mut self, method: &str, line: &Value, out: &mut AdapterStep) {
        let params = &line["params"];
        // One connection carries every thread, a subagent's too. A resume may repeat old turns.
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
                if let Some(turn) = &mut self.turn {
                    let id = text(params, "/itemId").unwrap_or_default();
                    if !turn.streamed.contains(id) {
                        turn.streamed.insert(id.into());
                    }
                    out.stream(text(params, "/delta"), false);
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                if self.turn.is_some() {
                    out.stream(text(params, "/delta"), true);
                }
            }
            "thread/tokenUsage/updated" => self.on_usage(&params["tokenUsage"], out),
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
        let Some(turn) = &mut self.turn else { return };
        match kind {
            "agentMessage" if !started => match text(item, "/text") {
                Some(whole) => {
                    let id = text(item, "/id").unwrap_or_default();
                    if !turn.streamed.remove(id) {
                        out.stream(Some(whole), false);
                    }
                    turn.answer = whole.into();
                }
                None => turn.changed = Some("agentMessage without text"),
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

    /// Codex counts the whole conversation, earlier processes' part too, once per model call.
    fn on_usage(&mut self, usage: &Value, out: &mut AdapterStep) {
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
        if self.turn.is_some() {
            out.respond(spent);
        }
    }

    fn on_turn_completed(&mut self, ended: &Value, out: &mut AdapterStep) {
        let id = text(ended, "/id");
        let Some(turn) = self.turn.take_if(|turn| id.is_none_or(|id| turn.id == id)) else {
            return;
        };
        let changed = |what: &str| failed("protocol_changed", Some(format!("Codex: {what}")));
        let ending = match (text(ended, "/status"), turn.changed) {
            (Some("completed"), None) => HarnessEvent::TurnCompleted { text: turn.answer },
            (Some("completed"), Some(what)) => changed(what),
            (Some("interrupted"), _) => HarnessEvent::TurnCancelled {
                stop_id: None,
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
        self.end_turn(&turn.id, ending, out);
    }

    fn end_turn(&mut self, turn_id: &str, ending: HarnessEvent, out: &mut AdapterStep) {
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

    /// End the turn as failed and take nothing more from this process.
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
        if let Some(turn) = self.turn.take() {
            let ending = failed(reason, Some(format!("Codex: {detail}")));
            self.end_turn(&turn.id, ending, out);
        }
        self.link = Link::Broken(broken);
        out.request_signal_stop = true;
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        let owed = match &self.sending {
            Some(Sending::Steer { accepted, .. }) => !accepted,
            Some(_) => true,
            None => false,
        };
        if !owed && !self.turn.as_ref().is_some_and(|turn| turn.stopping) {
            self.reply_timer = Timer::Off;
        }
        let asking = !self.permissions.is_empty();
        self.phase.update(self.turn.is_some(), asking, &mut out);
        out
    }
}

impl StdioAdapter for CodexAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        capabilities()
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

    fn on_stop(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let (Some(turn), Link::Ready(thread_id)) = (&mut self.turn, &self.link) {
            turn.stopping = true;
            let params = json!({ "threadId": thread_id, "turnId": turn.id });
            self.call(INTERRUPT, "turn/interrupt", params, &mut out);
            self.reply_timer = Timer::Armed(STOP_LIMIT_MS);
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
