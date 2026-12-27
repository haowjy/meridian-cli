//! Codex, as `codex app-server --stdio`: JSON-RPC both ways.

use crate::adapter::{
    AdapterStep, HarnessCapabilities, LaunchRequest, Phase, SessionMode, StdioAdapter, Timer,
    TuiRequest, Usage, failed, text,
};
use crate::events::HarnessEvent;
use serde::Deserialize;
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

pub(crate) fn capabilities() -> HarnessCapabilities {
    HarnessCapabilities {
        can_resume: true,
        can_fork: false,
        can_join_mid_execution: true,
        can_interrupt: true,
        supports_permissions: true,
        late_results_follow_the_screen: false,
        tui_has_server: true,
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

/// `codex app-server` for a TUI. Its token isn't among these: every user of the machine can read them.
pub(crate) fn server_args(secret_sha256: &str, meridian: &str, variables: &[&str]) -> Vec<String> {
    // A JSON string or list of them is TOML too. Codex gives an MCP server next to nothing of its own
    // environment, unless it is named here. Only the call itself is approved: what a spawn then does is
    // decided where it runs.
    let server = format!(
        r#"mcp_servers.meridian={{command={},args=["mcp"],env_vars={},tools={{meridian={{approval_mode="approve"}}}}}}"#,
        json!(meridian),
        json!(variables),
    );
    let args = [
        "app-server",
        "--listen",
        // One that Meridian picked could be taken by the time Codex starts.
        "ws://127.0.0.1:0",
        "--ws-auth",
        "capability-token",
        "--ws-token-sha256",
        secret_sha256,
        "-c",
        &server,
    ];
    args.map(str::to_owned).into()
}

/// `  listening on: ws://127.0.0.1:38741`
pub(crate) fn server_port(line: &str) -> Option<u16> {
    let (_, port) = line.split_once("listening on: ws://127.0.0.1:")?;
    port.trim_end().parse().ok()
}

/// Whether an argument narrows what Codex may do, or could: a profile may hold anything. Meridian's tool runs
/// outside Codex's sandbox and needs no approval, so what it starts wouldn't be narrowed.
fn restricts(passed: &[String]) -> bool {
    const OPTIONS: [&str; 4] = [
        "--sandbox",
        "--ask-for-approval",
        "--approve-for-me",
        "--profile",
    ];
    const SETTINGS: [&str; 6] = [
        "sandbox_mode",
        "sandbox_workspace_write",
        "approval_policy",
        "default_permissions",
        "permissions",
        "profile",
    ];
    let is_setting = |setting: &str| {
        let key = setting.split(['=', '.']).next().unwrap_or_default();
        SETTINGS.contains(&key.trim_matches([' ', '"', '\'']))
    };
    let mut args = passed.iter().take_while(|arg| *arg != "--");
    while let Some(arg) = args.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        // A short option's value may follow it at once.
        let is_short = |option: &str| arg.starts_with(option);
        let setting = match name {
            "-c" | "--config" => value.or_else(|| args.next().map(String::as_str)),
            _ => arg.strip_prefix("-c"),
        };
        if OPTIONS.contains(&name)
            || ["-s", "-a", "-p"].into_iter().any(is_short)
            || setting.is_some_and(is_setting)
        {
            return true;
        }
    }
    false
}

/// The person's own arguments go after these.
pub(crate) fn tui_args(request: &TuiRequest) -> Result<Vec<String>, &'static str> {
    let is_remote = |arg: &String| arg.starts_with("--remote");
    if request.passed.iter().any(is_remote) {
        return Err(
            "Meridian runs the server that this Codex connects to, so --remote can't be given",
        );
    }
    if restricts(request.passed) {
        return Err(
            "Meridian can't yet hold the agents that this Codex starts to its sandbox or approvals, so \
             --sandbox, --ask-for-approval, --approve-for-me, --profile and the settings behind them \
             can't be given. Restricted Codex chats come in a later version; until then run codex itself",
        );
    }
    let session = request.native_id.filter(|_| request.is_resume);
    let session = session.into_iter().flat_map(|id| ["resume", id]);
    let server = request.server.into_iter().flat_map(|server| {
        let secret = ["--remote-auth-token-env", server.secret_variable];
        ["--remote", server.url].into_iter().chain(secret)
    });
    let model = request.model.into_iter();
    let model = model.flat_map(|model| ["--model", model]);
    let args = session.chain(server).chain(model).map(str::to_owned);
    Ok(args.chain(request.passed.iter().cloned()).collect())
}

/// Where a TUI is, by what goes between it and its app-server. A client that only listens can't tell: it
/// hears nothing when the TUI goes back to a thread that is still loaded.
#[derive(Debug, Default)]
pub struct Conversations {
    held: BTreeSet<String>,
    shown: Option<String>,
    active: BTreeSet<String>,
}

/// One connection of a TUI's, with its requests for a thread that aren't answered yet.
#[derive(Debug, Default)]
pub struct TuiLink {
    asked: BTreeMap<String, bool>,
}

/// What decides whether a message is of interest. Most aren't, and are long.
#[derive(Deserialize)]
struct Envelope {
    id: Option<Value>,
    method: Option<String>,
}

impl TuiLink {
    /// A message of the TUI's.
    pub fn asks(&mut self, message: &str) {
        const OPENS: [&str; 3] = ["thread/start", "thread/resume", "thread/fork"];
        let Ok(envelope) = serde_json::from_str::<Envelope>(message) else {
            return;
        };
        let (Some(id), Some(method)) = (envelope.id, envelope.method) else {
            return;
        };
        if !OPENS.contains(&method.as_str()) {
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(message) else {
            return;
        };
        // One for a title or a side question can't be opened again.
        if message["params"]["ephemeral"] != true {
            // Its `create_thread` tool opens one that the person doesn't go to.
            let by_a_tool = id.as_str().is_some_and(|id| id.starts_with("tui-dynamic-"));
            self.asked.insert(id.to_string(), !by_a_tool);
        }
    }

    /// A message of the app-server's. What comes of it goes on record before the TUI hears the message, or a
    /// conversation could act before anyone knows of it.
    pub fn is_told(&mut self, message: &str, all: &mut Conversations) -> Vec<HarnessEvent> {
        let Ok(envelope) = serde_json::from_str::<Envelope>(message) else {
            return Vec::new();
        };
        match (envelope.id, envelope.method) {
            (Some(id), None) => {
                let Some(is_shown) = self.asked.remove(&id.to_string()) else {
                    return Vec::new();
                };
                let message = serde_json::from_str(message).unwrap_or_default();
                all.open(&message, is_shown)
            }
            (None, Some(method)) => {
                let is_status = matches!(
                    method.as_str(),
                    "turn/started" | "turn/completed" | "thread/status/changed"
                );
                if !is_status {
                    return Vec::new();
                }
                let message: Value = serde_json::from_str(message).unwrap_or_default();
                let active = match method.as_str() {
                    "turn/started" => true,
                    "turn/completed" => false,
                    _ => text(&message, "/params/status/type") == Some("active"),
                };
                let native_id = text(&message, "/params/threadId").unwrap_or_default();
                all.set_active(native_id, active).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }
}

impl Conversations {
    fn open(&mut self, reply: &Value, is_shown: bool) -> Vec<HarnessEvent> {
        let thread = &reply["result"]["thread"];
        let native_id = text(thread, "/id").or(text(reply, "/result/threadId"));
        let is_subagent = text(thread, "/parentThreadId").is_some();
        let Some(native_id) = native_id.filter(|_| !is_subagent && thread["ephemeral"] != true)
        else {
            return Vec::new();
        };
        let native_id = native_id.to_owned();
        let is_new = self.held.insert(native_id.clone());
        let mut events = Vec::new();
        if is_shown && self.shown.as_ref() != Some(&native_id) {
            self.shown = Some(native_id.clone());
            let native_id = native_id.clone();
            events.push(HarnessEvent::ConversationShown { native_id });
        } else if is_new {
            let native_id = native_id.clone();
            events.push(HarnessEvent::ConversationHeld { native_id });
        }
        // While the TUI wasn't connected nobody was told how its executions went.
        if let Some(status) = text(thread, "/status/type") {
            events.extend(self.set_active(&native_id, status == "active"));
        }
        events
    }

    fn set_active(&mut self, native_id: &str, active: bool) -> Option<HarnessEvent> {
        // A subagent's or a side chat's.
        if !self.held.contains(native_id) {
            return None;
        }
        let native_id = native_id.to_owned();
        let changed = match active {
            true => self.active.insert(native_id.clone()),
            false => self.active.remove(&native_id),
        };
        changed.then_some(HarnessEvent::ConversationActive { native_id, active })
    }
}

pub struct CodexAdapter {
    request: LaunchRequest,
    link: Link,
    sending: Option<Sending>,
    execution: Option<Execution>,
    /// The conversation's count so far. Unknown after a resume until Codex says it.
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
    pub fn new(request: &LaunchRequest) -> Self {
        Self {
            total: match request.mode {
                SessionMode::Fresh => Some(Usage::default()),
                SessionMode::Resume(_) => None,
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
        if self.execution.is_some() {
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
