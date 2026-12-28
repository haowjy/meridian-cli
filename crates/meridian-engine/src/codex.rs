//! Codex, as `codex app-server --stdio` or as the server of a person's TUI: JSON-RPC both ways.
//!
//! `Session` says which of the two, and its methods hold every difference that isn't one of connecting.

mod attached;

pub(crate) use attached::attach;

use crate::contract::{
    AdapterStep, CliAdapter, Harness, HarnessCapabilities, LaunchError, LaunchPlan, LaunchRequest,
    Phase, SessionMode, Timer, Usage, failed, text,
};
use crate::events::HarnessEvent;
use attached::Shared;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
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
    thread/queue/changed turn/diff/updated turn/plan/updated turn/moderationMetadata hook/started hook/completed \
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

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        let total = match request.mode {
            SessionMode::Fresh => Some(Usage::default()),
            SessionMode::Resume(_) | SessionMode::Fork(_) => None,
        };
        let session = Session::Own(Box::new(request.clone()));
        Box::new(CodexAdapter::new(session, Link::New, total))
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

/// Whose thread it is.
enum Session {
    /// Ours, in a process that the engine started.
    Own(Box<LaunchRequest>),
    /// A person's too, who has it open in their TUI. Nothing of theirs may change by us.
    Shared(Shared),
}

impl Session {
    /// Codex waits for an answer, but not for ours alone where a TUI gets the request too.
    fn on_unknown_request(
        &self,
        method: &str,
        rpc_id: &Value,
        line: &Value,
        out: &mut AdapterStep,
    ) {
        match self {
            Self::Own(_) => {
                let error = json!({ "code": -32601, "message": "Method not found" });
                out.write(json!({ "jsonrpc": "2.0", "id": rpc_id, "error": error }));
                out.report(method, line);
            }
            Self::Shared(_) => attached::leave_to_the_tui(method, line, out),
        }
    }

    /// Whether the reply to `turn/start` proves that the turn it names carries the message. In a shared thread
    /// that turn may be the person's, and only the message's own item proves it.
    fn reply_is_proof(&self) -> bool {
        matches!(self, Self::Own(_))
    }

    /// What became of a permission request that we answered. A person may have been faster, and Codex doesn't
    /// say whose answer counted.
    fn decision(&self, allow: bool) -> &'static str {
        match self {
            Self::Own(_) if allow => "allow",
            Self::Own(_) => "deny",
            Self::Shared(_) => "answered",
        }
    }

    /// Never what a person began: it would stop their work, and drop what they typed since.
    fn may_interrupt(&self, execution: &Execution) -> bool {
        matches!(self, Self::Own(_)) || !execution.began_alone
    }

    fn why_silent(&self) -> String {
        match self {
            Self::Shared(Shared {
                lost: Some(lost), ..
            }) => format!("the connection is lost: {lost}"),
            _ => "no answer to a request".into(),
        }
    }

    /// The server isn't ours to signal, so there only the connection to it ends.
    fn end(&self, why: &str, out: &mut AdapterStep) {
        match self {
            Self::Own(_) => out.request_signal_interrupt = true,
            Self::Shared(_) => out.events.push(HarnessEvent::HarnessExited {
                code: None,
                signal: None,
                killed: 0,
                error: Some(why.into()),
            }),
        }
    }
}

struct CodexAdapter {
    session: Session,
    link: Link,
    sending: Option<Sending>,
    execution: Option<Execution>,
    told: Told,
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
    /// Of a shared thread: until the host has a connection.
    Lost,
    Opening,
    /// Shared, and without its first turn: it takes a message, and can't be subscribed to.
    Unsaved(String),
    /// With the thread's ID.
    Ready(String),
    /// Why this process can't be used any more.
    Broken(String),
}

/// Which turns of the thread are told, up to their end.
enum Told {
    Unknown,
    Nothing,
    UpTo(String),
}

/// The one message no execution carries yet.
enum Sending {
    /// Not written: the thread isn't open.
    Held { id: String, text: String },
    Sent {
        id: String,
        /// As `turn/steer`, and otherwise as `turn/start`.
        steers: bool,
        /// Codex accepted it, and this turn is to take it.
        turn: Option<String>,
        /// The connection it was written to is gone, and with it the reply.
        lost: bool,
    },
}

/// Codex calls an execution a turn.
#[derive(Default)]
struct Execution {
    turn_id: String,
    /// The core knows of it. Not before it is clear whether it began with the message being sent.
    announced: bool,
    /// Without a message of ours.
    began_alone: bool,
    interrupting: bool,
    /// The last whole message.
    answer: String,
    /// By item, field and place in it, how many bytes of a text are told.
    texts: BTreeMap<(String, &'static str, u64), usize>,
    /// Whether each is told as ended.
    tools: BTreeMap<String, bool>,
    /// A part of the execution that couldn't be read.
    changed: Option<&'static str>,
}

struct Permission {
    rpc_id: Value,
    method: String,
    params: Value,
    /// This connection brought it.
    repeated: bool,
}

impl Execution {
    /// As much of a text as there is.
    fn tell(
        &mut self,
        id: String,
        field: &'static str,
        place: u64,
        whole: &str,
        out: &mut AdapterStep,
    ) {
        let told = self.texts.entry((id, field, place)).or_default();
        out.stream(whole.get(*told..), field != "text");
        *told = whole.len().max(*told);
    }

    fn on_tool(
        &mut self,
        id: String,
        kind: &str,
        item: &Value,
        ended: bool,
        out: &mut AdapterStep,
    ) {
        let name = match (text(item, "/server"), text(item, "/tool")) {
            (Some(server), Some(tool)) => format!("mcp__{server}__{tool}"),
            (None, Some(tool)) => tool.into(),
            _ => kind.into(),
        };
        let told_ended = self.tools.entry(id.clone()).or_insert_with(|| {
            let (id, name) = (id.clone(), name.clone());
            out.events.push(HarnessEvent::ToolStart { id, name });
            false
        });
        if ended && !std::mem::replace(told_ended, true) {
            let is_error = matches!(text(item, "/status"), Some("failed" | "declined"));
            out.events
                .push(HarnessEvent::ToolEnd { id, name, is_error });
        }
    }
}

impl CodexAdapter {
    fn new(session: Session, link: Link, total: Option<Usage>) -> Self {
        Self {
            session,
            link,
            sending: None,
            execution: None,
            told: Told::Unknown,
            total,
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
            (None, None) => self.on_connection(line, out),
        }
    }

    fn call(&mut self, id: &str, method: &str, params: Value, out: &mut AdapterStep) {
        self.reply_timer = Timer::Armed(REPLY_LIMIT_MS);
        out.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    fn initialize(&mut self, out: &mut AdapterStep) {
        self.link = Link::Opening;
        let version = env!("CARGO_PKG_VERSION");
        let params = json!({
            "clientInfo": { "name": "meridian-engine", "version": version },
            "capabilities": { "experimentalApi": true },
        });
        self.call(INITIALIZE, "initialize", params, out);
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
                match &self.session {
                    Session::Own(request) if request.lockdown => {
                        let params = json!({ "cwd": request.cwd, "excludeOrigins": true });
                        self.call(CONFIG, "config/read", params, out);
                    }
                    Session::Own(_) => self.open_thread(Map::new(), out),
                    Session::Shared(_) => self.subscribe(out),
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
            THREAD => match self.session {
                Session::Own(_) => self.on_thread(result, error, out),
                Session::Shared(_) => self.on_subscribed(result, error, out),
            },
            INTERRUPT => {}
            _ if self.on_settled(id, out) => {}
            _ => self.on_message_reply(id, result, error, out),
        }
    }

    fn open_thread(&mut self, mcp_servers: Map<String, Value>, out: &mut AdapterStep) {
        let Session::Own(request) = &self.session else {
            return;
        };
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
        let Session::Own(request) = &self.session else {
            return;
        };
        let mode = &request.mode;
        let failure = mode.failure();
        if let Some(error) = error {
            return self.give_up(failure, error, out);
        }
        let Some(id) = text(result, "/thread/id") else {
            return self.give_up("protocol_changed", "a thread without its ID", out);
        };
        if let Some(why) = mode.rejects(id) {
            return self.give_up(failure, why, out);
        }
        self.link = Link::Ready(id.into());
        let native_id = id.into();
        out.events.push(HarnessEvent::NativeBound { native_id });
        self.send_held(out);
    }

    fn send_held(&mut self, out: &mut AdapterStep) {
        if let Some(Sending::Held { id, text }) = &self.sending {
            let (id, text) = (id.clone(), text.clone());
            self.send(id, &text, false, out);
        }
    }

    fn send(&mut self, id: String, text: &str, join: bool, out: &mut AdapterStep) {
        let (Link::Ready(thread_id) | Link::Unsaved(thread_id)) = &self.link else {
            return;
        };
        let mut params = json!({
            "threadId": thread_id,
            "clientUserMessageId": id,
            "input": [{ "type": "text", "text": text }],
        });
        let joined = self.execution.as_ref().filter(|_| join);
        let method = match (joined, &self.session) {
            (Some(execution), _) => {
                params["expectedTurnId"] = json!(execution.turn_id);
                "turn/steer"
            }
            (None, Session::Own(request)) => {
                if let Some(effort) = &request.effort {
                    params["effort"] = json!(effort);
                }
                "turn/start"
            }
            (None, Session::Shared(_)) => "turn/start",
        };
        self.sending = Some(Sending::Sent {
            id: id.clone(),
            steers: joined.is_some(),
            turn: None,
            lost: false,
        });
        self.call(&id, method, params, out);
    }

    fn on_message_reply(
        &mut self,
        id: &str,
        result: &Value,
        error: Option<&str>,
        out: &mut AdapterStep,
    ) {
        let Some(Sending::Sent {
            id: sent,
            steers,
            turn,
            ..
        }) = &mut self.sending
        else {
            return;
        };
        if sent != id {
            return;
        }
        let (id, steers) = (id.to_owned(), *steers);
        if let Some(error) = error {
            if self.execution.is_some() {
                self.announce(None, out);
            }
            self.sending = None;
            // Codex took nothing: the execution just ended, or is of a kind that takes no message.
            out.events.push(match steers || self.execution.is_some() {
                true => HarnessEvent::MessageRefused { id },
                false => {
                    let reason = error.into();
                    HarnessEvent::MessageFailed { id, reason }
                }
            });
            return;
        }
        let named = text(result, if steers { "/turnId" } else { "/turn/id" });
        *turn = Some(named.unwrap_or_default().into());
        if !steers && self.session.reply_is_proof() {
            self.enter(named.unwrap_or_default(), out);
            self.announce(Some(id), out);
        }
        if named.is_none() {
            return self.give_up(
                "protocol_changed",
                "a message's reply without a turn's ID",
                out,
            );
        }
        self.settle_sent(out);
        self.on_stir(out);
    }

    /// A message accepted into an execution that ended without reading it. One still unanswered may
    /// yet be refused, and then it can be sent again.
    fn settle_sent(&mut self, out: &mut AdapterStep) {
        if let (Some(Sending::Sent { id, turn, .. }), Told::UpTo(ended)) =
            (&self.sending, &self.told)
            && turn.as_ref() == Some(ended)
        {
            let id = id.clone();
            self.sending = None;
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
    }

    /// This turn runs. It may have begun with a message sent by `turn/start`, and its first item says so.
    fn enter(&mut self, turn_id: &str, out: &mut AdapterStep) {
        if self
            .execution
            .as_ref()
            .is_some_and(|it| it.turn_id == turn_id)
        {
            return;
        }
        self.execution = Some(Execution {
            turn_id: turn_id.into(),
            ..Default::default()
        });
        if matches!(&self.told, Told::UpTo(last) if last == turn_id) {
            self.told = Told::Unknown;
        }
        if !matches!(self.sending, Some(Sending::Sent { steers: false, .. })) {
            self.announce(None, out);
        }
    }

    /// The running execution carries the message being sent, or began without one.
    fn announce(&mut self, message: Option<String>, out: &mut AdapterStep) {
        let Some(execution) = &mut self.execution else {
            return;
        };
        if message.is_some() {
            self.sending = None;
        } else if execution.announced {
            return;
        }
        let message_ids: Vec<_> = message.into_iter().collect();
        out.events.push(if execution.announced {
            HarnessEvent::ExecutionJoined { message_ids }
        } else {
            execution.announced = true;
            execution.began_alone = message_ids.is_empty();
            HarnessEvent::ExecutionStarted { message_ids }
        });
    }

    fn on_notification(&mut self, method: &str, line: &Value, out: &mut AdapterStep) {
        let params = &line["params"];
        if method == "thread/status/changed" && attached::is_of(&self.session, params) {
            self.on_stir(out);
        }
        // One connection carries every thread, a subagent's too. A resume may repeat old executions.
        let Link::Ready(thread_id) = &self.link else {
            return;
        };
        if text(params, "/threadId").is_some_and(|id| id != thread_id) {
            return;
        }
        match method {
            "turn/started" => match text(params, "/turn/id") {
                Some(id) => self.enter(id, out),
                None => self.give_up("protocol_changed", "turn/started without an ID", out),
            },
            "turn/completed" => self.on_turn_completed(&params["turn"], out),
            "item/started" | "item/completed" => {
                let turn_id = text(params, "/turnId").unwrap_or_default();
                self.on_item(&params["item"], turn_id, method == "item/completed", out);
            }
            "item/agentMessage/delta" => self.on_delta(params, "text", None, out),
            "item/reasoning/textDelta" => {
                self.on_delta(params, "content", Some("contentIndex"), out);
            }
            "item/reasoning/summaryTextDelta" => {
                self.on_delta(params, "summary", Some("summaryIndex"), out);
            }
            "thread/tokenUsage/updated" => self.on_usage(params, out),
            "serverRequest/resolved" => {
                let resolved = &params["requestId"];
                self.withdraw(|_, permission| permission.rpc_id == *resolved, out);
            }
            _ => out.report_unless(IGNORED, method, line),
        }
    }

    fn on_delta(
        &mut self,
        params: &Value,
        field: &'static str,
        place: Option<&str>,
        out: &mut AdapterStep,
    ) {
        let Some(execution) = &mut self.execution else {
            return;
        };
        let id = text(params, "/itemId").unwrap_or_default().to_owned();
        let place = place.and_then(|place| params[place].as_u64());
        let delta = text(params, "/delta").unwrap_or_default();
        out.stream(Some(delta), field != "text");
        let told = execution.texts.entry((id, field, place.unwrap_or(0)));
        *told.or_default() += delta.len();
    }

    /// An item as it stands, from an event or from the thread's history.
    fn on_item(&mut self, item: &Value, turn_id: &str, ended: bool, out: &mut AdapterStep) {
        let kind = text(item, "/type").unwrap_or("untyped");
        if kind == "userMessage" {
            let is_sent = |id: &str| matches!(&self.sending, Some(Sending::Sent { id: sent, .. }) if sent == id);
            let ours = text(item, "/clientId").filter(|id| is_sent(id));
            if let Some(id) = ours
                && !turn_id.is_empty()
            {
                self.enter(turn_id, out);
                self.announce(Some(id.into()), out);
            }
        }
        // Without ours as its first item, it began without ours.
        self.announce(None, out);
        let Some(execution) = &mut self.execution else {
            return;
        };
        let id = text(item, "/id").unwrap_or_default().to_owned();
        match kind {
            "agentMessage" => match text(item, "/text") {
                Some(whole) => {
                    execution.tell(id, "text", 0, whole, out);
                    if ended {
                        execution.answer = whole.into();
                    }
                }
                None if ended => execution.changed = Some("agentMessage without text"),
                None => {}
            },
            "reasoning" => {
                for field in ["summary", "content"] {
                    let texts = item[field].as_array().into_iter().flatten();
                    for (place, whole) in (0..).zip(texts) {
                        let whole = whole.as_str().unwrap_or_default();
                        execution.tell(id.clone(), field, place, whole, out);
                    }
                }
            }
            "contextCompaction" => self.phase.compacting = !ended,
            _ if TOOLS.split_whitespace().any(|tool| tool == kind) => {
                execution.on_tool(id, kind, item, ended, out);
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
        let ends = |execution: &Execution| id.is_none_or(|id| execution.turn_id == id);
        if !self.execution.as_ref().is_some_and(ends) {
            return;
        }
        self.announce(None, out);
        let Some(mut execution) = self.execution.take() else {
            return;
        };
        let changed = |what: &str| failed_with("protocol_changed", what);
        let ending = match (text(ended, "/status"), execution.changed) {
            (Some("completed"), None) => HarnessEvent::ExecutionCompleted {
                text: std::mem::take(&mut execution.answer),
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
        self.end_execution(execution, ending, out);
    }

    fn end_execution(&mut self, ended: Execution, ending: HarnessEvent, out: &mut AdapterStep) {
        let turn_id = ended.turn_id;
        self.told = Told::UpTo(turn_id.clone());
        self.settle_sent(out);
        self.withdraw(|_, it| text(&it.params, "/turnId") == Some(&turn_id), out);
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
            _ => return self.session.on_unknown_request(method, rpc_id, line, out),
        };
        // Codex counts from 0 in every process, so its ID alone would fit a later request too.
        let within = text(params, "/turnId").or(text(params, "/threadId"));
        let id = format!("{}:{rpc_id}", within.unwrap_or_default());
        if let Some(known) = self.permissions.get_mut(&id) {
            known.repeated = true;
            return;
        }
        out.events.push(HarnessEvent::PermissionOpened {
            id: id.clone(),
            tool: tool.into(),
            detail: params.clone(),
        });
        let permission = Permission {
            rpc_id: rpc_id.clone(),
            method: method.into(),
            params: params.clone(),
            repeated: true,
        };
        self.permissions.insert(id, permission);
    }

    fn interrupt(&mut self, out: &mut AdapterStep) {
        if let (Some(execution), Link::Ready(thread_id)) = (&self.execution, &self.link) {
            let params = json!({ "threadId": thread_id, "turnId": execution.turn_id });
            self.call(INTERRUPT, "turn/interrupt", params, out);
            self.reply_timer = Timer::Armed(INTERRUPT_LIMIT_MS);
        }
    }

    fn withdraw(&mut self, gone: impl Fn(&str, &Permission) -> bool, out: &mut AdapterStep) {
        self.permissions.retain(|id, permission| {
            let gone = gone(id, permission);
            if gone {
                out.events.push(withdrawn(id));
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
            Some(Sending::Sent { id, .. }) => {
                out.events.push(HarnessEvent::MessageUnknown { id });
            }
            None => {}
        }
        self.announce(None, out);
        if let Some(execution) = self.execution.take() {
            self.end_execution(execution, failed_with(reason, detail), out);
        }
        self.session.end(&broken, out);
        self.link = Link::Broken(broken);
    }

    fn is_owed(&self) -> bool {
        let message = match &self.sending {
            // The execution that runs takes it in its own time.
            Some(Sending::Sent { turn: Some(_), .. }) => self.execution.is_none(),
            Some(_) => true,
            None => false,
        };
        let execution = self.execution.as_ref();
        message
            || matches!(self.link, Link::Opening)
            || matches!(self.link, Link::Lost) && execution.is_some()
            || execution.is_some_and(|execution| execution.interrupting)
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        if !self.is_owed() {
            self.reply_timer = Timer::Off;
        } else if matches!(self.reply_timer, Timer::Off) {
            self.reply_timer = Timer::Armed(REPLY_LIMIT_MS);
        }
        let asking = !self.permissions.is_empty();
        let runs = self.execution.as_ref().is_some_and(|it| it.announced);
        self.phase.update(runs, asking, &mut out);
        out
    }
}

impl CliAdapter for CodexAdapter {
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
            Link::Ready(_) | Link::Unsaved(_) => self.send(id, &text, join_active, &mut out),
            Link::New => {
                self.sending = Some(Sending::Held { id, text });
                self.initialize(&mut out);
            }
            Link::Opening | Link::Lost => self.sending = Some(Sending::Held { id, text }),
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
        if matches!(self.link, Link::Lost) {
            // It opens again with the next connection.
            out.events.push(withdrawn(id));
            return self.finish(out);
        }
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
            decision: self.session.decision(allow).into(),
        });
        self.finish(out)
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(execution) = &mut self.execution {
            if self.session.may_interrupt(execution) {
                execution.interrupting = true;
                self.interrupt(&mut out);
            } else {
                let refused = json!({ "turnId": execution.turn_id });
                out.report("interrupt refused", &refused);
            }
        }
        out
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if self.reply_timer.fired(now_ms) {
            let why = self.session.why_silent();
            self.give_up("protocol_changed", &why, &mut out);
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

fn withdrawn(id: &str) -> HarnessEvent {
    HarnessEvent::PermissionClosed {
        id: id.into(),
        decision: "withdrawn".into(),
    }
}

fn failed_with(reason: &str, what: &str) -> HarnessEvent {
    failed(reason, Some(format!("Codex: {what}")))
}
