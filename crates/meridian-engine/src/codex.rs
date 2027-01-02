//! Codex as `codex app-server --stdio`: JSON-RPC both ways.

mod approvals;
pub(crate) mod policy;
mod transcript;

use crate::LaunchMode;
use crate::contract::{
    AdapterStep, ChatClient, CliAdapter, Harness, HarnessCapabilities, LaunchError, LaunchPlan,
    LaunchRequest, NewInstructions, Owed, Phase, Readiness, SessionMode, Surroundings, Usage,
    cancelled, failed, text, text_if_any, withdrawn,
};
use crate::events::{HarnessEvent, recorded_payload};
use crate::policy::{Approval as Asks, Policy};
use crate::transcript::Conversations;
pub(crate) use approvals::Approval;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

/// Where Codex keeps its settings and sessions, instead of `~/.codex`.
pub(crate) const HOME_VARIABLE: &str = "CODEX_HOME";

/// How long Codex may take over a message, and to open a conversation. A long one takes seconds.
const REPLY_LIMIT_MS: u64 = 120_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;
/// JSON-RPC's errors for a request that Codex took nothing of: it is invalid, or its parameters are, as of a message that
/// is too long. After any other it may have the message.
const REFUSALS: [i64; 2] = [-32600, -32602];

/// Our own requests' IDs. A message's request carries the message's ID.
const INITIALIZE: &str = "engine:initialize";
const CONFIG: &str = "engine:config";
const HOOKS: &str = "engine:hooks";
const PARENT: &str = "engine:parent";
const THREAD: &str = "engine:thread";
const NEW_INSTRUCTIONS: &str = "engine:new-instructions";
const INTERRUPT: &str = "engine:interrupt";
const REASON: &str = "engine:reason";

const USAGE: [&str; 4] = [
    "inputTokens",
    "outputTokens",
    "cachedInputTokens",
    "cacheWriteInputTokens",
];

const TOOLS: &str = "mcpToolCall commandExecution fileChange webSearch dynamicToolCall \
    collabAgentToolCall subAgentActivity imageView imageGeneration sleep";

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
    mcpServer/startupStatus/updated account/updated \
    account/rateLimits/updated app/list/updated skills/changed remoteControl/status/changed \
    model/rerouted model/verification model/safetyBuffering/updated";

pub(crate) struct Codex;

impl Harness for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn store(&self, cli: Surroundings) -> Option<PathBuf> {
        let set = cli.set(HOME_VARIABLE);
        Some(set.unwrap_or_else(|| cli.home().join(".codex")))
    }

    fn store_variables(&self) -> &'static [&'static str] {
        &[HOME_VARIABLE]
    }

    fn conversations(&self) -> Option<&'static Conversations> {
        Some(&transcript::CONVERSATIONS)
    }

    fn session_variable(&self) -> Option<&'static str> {
        Some("CODEX_SESSION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: false,
            can_join_mid_execution: true,
            supports_permissions: true,
            // A command that it left running may go on.
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            needs_whole_session_id: false,
            late_results_follow_the_screen: false,
            chat_client: ChatClient::ServersShim,
            closing_check: true,
            default_cache_lifetime_secs: Some(1800),
            min_version: "0.179.0",
            new_instructions: NewInstructions::Added,
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let mut args = vec!["app-server", "--stdio"];
        args.extend(NO_LOGIN_SHELL);
        let ours = policy::args(&request.policy, request.policy_hook.as_ref(), &request.cwd);
        if policy::needs_hook(&request.policy) && request.policy_hook.is_none() {
            let cli = self.name();
            return Err(LaunchError::PolicyNotHeld { cli });
        }
        let args = args.into_iter().map(str::to_owned).chain(ours);
        let args: Vec<_> = args.map(OsString::from).collect();
        LaunchPlan::new(self, request, "codex", args, Some(HOME_VARIABLE))
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        let total = match request.mode {
            SessionMode::Fresh => Some(Usage::default()),
            SessionMode::Resume(_) | SessionMode::Fork(_) => None,
        };
        Box::new(CodexAdapter {
            request: request.clone(),
            link: Link::New,
            sending: None,
            execution: None,
            subagents: BTreeMap::new(),
            total,
            permissions: BTreeMap::new(),
            phase: Phase::default(),
            owed: Owed::default(),
            configured: None,
        })
    }

    fn holds(&self, _: Asks) -> bool {
        true
    }

    fn leaves_open(&self, _: &Policy, _: LaunchMode) -> Vec<String> {
        Vec::new()
    }

    /// Codex's key for the cache is the thread's ID, and a fork has a new one.
    fn forks_cold(&self, _model: Option<&str>) -> bool {
        true
    }
}

/// Commands run in the environment that Codex is given. The files that a login shell reads put their own directories
/// first on `PATH`, and `meridian` would be another build's.
pub(crate) const NO_LOGIN_SHELL: [&str; 2] = ["-c", "allow_login_shell=false"];

/// In what `config/read` answers with, below `config`.
pub(crate) const INSTRUCTIONS: &str = "/developer_instructions";

pub(crate) fn config_params(cwd: &Value) -> Value {
    json!({ "cwd": cwd, "excludeOrigins": true, "includeLayers": true })
}

/// Put ours into the request that opens a thread, after the person's own, whose place they would take. A request may bring
/// those itself, and else they are as `configured`. A thread that goes on needs them too, though Codex goes by what its
/// history says of them: once it summarizes that, it writes down anew what the thread was opened with.
pub(crate) fn add_instructions(params: &mut Value, configured: Option<&str>, ours: &str) {
    let given = text(params, "/developerInstructions");
    let given = given.or_else(|| text(params, "/config/developer_instructions"));
    let own = given.or(configured).filter(|it| !it.trim().is_empty());
    let all = own.map_or_else(|| ours.to_owned(), |own| format!("{own}\n\n{ours}"));
    params["developerInstructions"] = json!(all);
}

/// In the place of Codex's own, where ours make an agent of it. Codex goes by what it was last opened with.
pub(crate) fn be_an_agent(params: &mut Value) {
    params["baseInstructions"] = json!("Follow the agent profile in your developer instructions.");
}

/// The request that adds ours to the history of a thread, which has others or none.
pub(crate) const ADD_TO_HISTORY: &str = "thread/inject_items";

pub(crate) fn new_instructions(thread_id: &str, ours: Option<&str>) -> Value {
    let text = match ours {
        Some(ours) => format!(
            "[Meridian] Your instructions from Meridian have changed. From now on only those below count. All that you \
             were given of these before in this conversation no longer holds, also where those below don't mention it: \
             don't go on with what it had you do, though earlier replies did. Everything else in this conversation \
             stands.\n\n{ours}"
        ),
        None => "[Meridian] You have no instructions from Meridian now. All that you were given of these before in \
                 this conversation no longer holds, nor does a task directory that they named: don't go on with what \
                 they had you do, though earlier replies did. Everything else in this conversation stands."
            .to_owned(),
    };
    let content = json!([{ "type": "input_text", "text": text }]);
    let item = json!({ "type": "message", "role": "developer", "content": content });
    json!({ "threadId": thread_id, "items": [item] })
}

struct CodexAdapter {
    request: LaunchRequest,
    link: Link,
    sending: Option<Sending>,
    execution: Option<Execution>,
    subagents: BTreeMap<String, Tools>,
    /// The conversation's count so far, a fork's with its parent's. Unknown after a resume or a fork until
    /// Codex says it.
    total: Option<Usage>,
    permissions: BTreeMap<String, Permission>,
    phase: Phase,
    owed: Owed,
    /// The person's own instructions, by their configuration.
    configured: Option<String>,
}

enum Link {
    /// The first message opens it.
    New,
    Opening,
    /// It is open, and has yet to take our new instructions.
    Telling(String),
    /// With the thread's ID.
    Ready(String),
    /// Why this process can't be used any more.
    Broken(String),
}

/// The one message that is written and no execution carries yet.
struct Sending {
    id: String,
    /// As `turn/steer`, and otherwise as `turn/start`.
    steers: bool,
    /// The turn that takes it, if any does: what a steer names, or what Codex accepted it into.
    turn: Option<String>,
    /// The turns that ended since it was written.
    over: Vec<String>,
    reply: Reply,
}

/// To the one message being sent.
enum Reply {
    /// It may be a refusal, after which the message can be sent again.
    Awaited,
    Accepted,
    /// An error that doesn't say that Codex took nothing.
    Doubtful(String),
}

/// Codex calls an execution a turn.
#[derive(Default)]
struct Execution {
    turn_id: String,
    /// The core knows of it. Not before it is clear whether it began with the message being sent.
    announced: bool,
    interrupting: bool,
    /// The last whole message.
    answer: String,
    /// By item, field and place in it, how many bytes of a text are told.
    texts: BTreeMap<(String, &'static str, u64), usize>,
    /// Whether each is told as ended.
    tools: Tools,
    /// By item, the paths and the diff of each file. A request to allow them names only the item.
    file_changes: BTreeMap<String, Value>,
    /// A part of the execution that couldn't be read.
    changed: Option<&'static str>,
}

struct Permission {
    rpc_id: Value,
    kind: Approval,
    params: Value,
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
}

#[derive(Default)]
struct Tools(BTreeMap<String, (String, bool)>);

impl Tools {
    fn report(
        &mut self,
        kind: &str,
        item: &Value,
        ended: bool,
        subagent: Option<&str>,
        out: &mut AdapterStep,
    ) {
        let Some(id) = text(item, "/id") else {
            return;
        };
        if kind == "subAgentActivity" && item["kind"] != "started" {
            return;
        }
        let name = match (text(item, "/server"), text(item, "/tool")) {
            (Some(server), Some(tool)) => format!("mcp__{server}__{tool}"),
            (None, Some(tool)) => tool.into(),
            _ => kind.into(),
        };
        let (name, told_ended) = self.0.entry(id.into()).or_insert_with(|| {
            let input = match kind {
                "commandExecution" => item.get("command"),
                "fileChange" => item.get("changes"),
                "webSearch" => item.get("query"),
                "collabAgentToolCall" => item.get("prompt"),
                "imageView" => item.get("path"),
                "imageGeneration" => item.get("inputImages"),
                "sleep" => item.get("durationMs"),
                "subAgentActivity" => None,
                _ => item.get("arguments"),
            };
            out.events.push(HarnessEvent::ToolStart {
                id: id.into(),
                name: name.clone(),
                subagent: subagent.map(str::to_owned),
                input: input.filter(|it| !it.is_null()).cloned(),
            });
            (name, false)
        });
        if ended && !std::mem::replace(told_ended, true) {
            let is_error = item["success"] == false
                || matches!(text(item, "/status"), Some("failed" | "declined"));
            let result = match kind {
                "commandExecution" => {
                    let output = item.get("aggregatedOutput").filter(|it| !it.is_null());
                    let exit = item.get("exitCode").filter(|it| !it.is_null());
                    (output.is_some() || exit.is_some()).then(|| {
                        let mut result = serde_json::Map::new();
                        if let Some(output) = output {
                            result.insert("aggregatedOutput".into(), recorded_payload(output));
                        }
                        if let Some(exit) = exit {
                            result.insert("exitCode".into(), exit.clone());
                        }
                        Value::Object(result)
                    })
                }
                "fileChange" => item.get("status").cloned(),
                "mcpToolCall" => item
                    .get("error")
                    .filter(|it| !it.is_null())
                    .or_else(|| item.get("result"))
                    .cloned(),
                "dynamicToolCall" => item.get("contentItems").cloned(),
                "collabAgentToolCall" => item.get("agentsStates").cloned(),
                "webSearch" => item.get("results").cloned(),
                "imageGeneration" => item
                    .get("failure")
                    .filter(|it| !it.is_null())
                    .or_else(|| item.get("savedPath"))
                    .cloned(),
                "subAgentActivity" => item.get("agentThreadId").cloned(),
                _ => None,
            };
            out.events.push(HarnessEvent::ToolEnd {
                id: id.into(),
                name: name.clone(),
                is_error,
                subagent: subagent.map(str::to_owned),
                result: result.filter(|it| !it.is_null()),
            });
        }
    }
}

impl CodexAdapter {
    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        match (text(line, "/method"), line.get("id")) {
            (Some(method), Some(id)) => self.on_request(method, id, line, out),
            (Some(method), None) => self.on_notification(method, line, out),
            (None, Some(id)) => self.on_reply(id.as_str().unwrap_or_default(), line, out),
            (None, None) => out.report("untyped", line),
        }
    }

    fn call(&mut self, id: &str, method: &str, params: Value, out: &mut AdapterStep) {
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
        let failure = line.get("error").filter(|error| !error.is_null());
        let error = failure.map(|error| text(error, "/message").unwrap_or("unnamed error"));
        match id {
            INITIALIZE | HOOKS | CONFIG if error.is_some() => {
                self.give_up("handshake_failed", error.unwrap_or_default(), out);
            }
            INITIALIZE if !result.is_object() => {
                self.give_up("protocol_changed", "initialize without a result", out);
            }
            INITIALIZE => {
                out.write(json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
                match policy::needs_hook(&self.request.policy) {
                    true => {
                        let params = policy::list_params(&json!(self.request.cwd));
                        self.call(HOOKS, policy::LIST, params, out);
                    }
                    false => self.read_config(out),
                }
            }
            HOOKS => {
                let hook = self.request.policy_hook.as_ref();
                match policy::check(&self.request.policy, hook, result) {
                    Ok(()) => self.read_config(out),
                    Err(why) => self.give_up("handshake_failed", &why, out),
                }
            }
            CONFIG => self.on_config(result, out),
            PARENT => self.on_parent(result, error, out),
            THREAD => self.on_thread(result, error, out),
            NEW_INSTRUCTIONS => self.on_told(error, out),
            // Without the reason the agent still learns that it was declined.
            INTERRUPT | REASON => {}
            _ => {
                let is_refusal =
                    failure.is_some_and(|error| REFUSALS.iter().any(|code| error["code"] == *code));
                self.on_message_reply(id, result, error, is_refusal, out);
            }
        }
    }

    /// Only our instructions need it.
    fn read_config(&mut self, out: &mut AdapterStep) {
        if self.request.system_prompt.is_none() {
            return self.find_thread(out);
        }
        let params = config_params(&json!(self.request.cwd));
        self.call(CONFIG, "config/read", params, out);
    }

    fn on_config(&mut self, result: &Value, out: &mut AdapterStep) {
        if !result["config"].is_object() {
            return self.give_up("protocol_changed", "config/read without config", out);
        }
        self.configured = text(&result["config"], INSTRUCTIONS).map(str::to_owned);
        self.find_thread(out);
    }

    /// A fork would run on the configured model and effort, so its parent is asked for its own first.
    fn find_thread(&mut self, out: &mut AdapterStep) {
        match &self.request.mode {
            SessionMode::Fork(parent) => {
                let params = json!({ "threadId": parent, "includeTurns": false });
                self.call(PARENT, "thread/read", params, out);
            }
            _ => self.open_thread(out),
        }
    }

    fn on_parent(&mut self, result: &Value, error: Option<&str>, out: &mut AdapterStep) {
        let request = &mut self.request;
        if let Some(error) = error {
            let failure = request.mode.failure();
            return self.give_up(failure, error, out);
        }
        let of_parent = |name: &str| text(&result["thread"], name).map(str::to_owned);
        request.model = of_parent("/model").or(request.model.take());
        let effort = &mut request.policy.effort;
        *effort = of_parent("/reasoningEffort").or(effort.take());
        if request.model.is_none() {
            let problem = "thread/read without the model that the parent runs on";
            return self.give_up("protocol_changed", problem, out);
        }
        self.open_thread(out);
    }

    fn open_thread(&mut self, out: &mut AdapterStep) {
        let request = &self.request;
        let mut params = json!({ "cwd": request.cwd });
        policy::add_to(&mut params, &request.policy);
        if let Some(model) = &request.model {
            params["model"] = json!(model);
        }
        if let Some(ours) = &request.system_prompt {
            add_instructions(&mut params, self.configured.as_deref(), ours);
        }
        if request.agent.is_some() {
            be_an_agent(&mut params);
        }
        let method = match &request.mode {
            SessionMode::Fresh => "thread/start",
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
        let request = &self.request;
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
        let native_id = id.to_owned();
        let changed = request
            .instructions_changed
            .then(|| new_instructions(id, request.system_prompt.as_deref()));
        out.events.push(HarnessEvent::NativeBound {
            native_id: native_id.clone(),
        });
        match changed {
            None => self.link = Link::Ready(native_id),
            Some(params) => {
                self.link = Link::Telling(native_id);
                self.call(NEW_INSTRUCTIONS, ADD_TO_HISTORY, params, out);
            }
        }
    }

    /// Codex has written them down by now.
    fn on_told(&mut self, error: Option<&str>, out: &mut AdapterStep) {
        let Link::Telling(id) = &self.link else {
            return;
        };
        let request = &self.request;
        if let Some(error) = error {
            let why = format!("it didn't take the new instructions: {error}");
            return self.give_up(request.mode.failure(), &why, out);
        }
        let native_id = id.clone();
        let name = request.instructions_name.clone();
        self.link = Link::Ready(native_id.clone());
        out.events.push(HarnessEvent::InstructionsHeld {
            native_id,
            name,
            told_by: None,
        });
    }

    fn on_message_reply(
        &mut self,
        id: &str,
        result: &Value,
        error: Option<&str>,
        is_refusal: bool,
        out: &mut AdapterStep,
    ) {
        let Some(sending) = self.sending.as_mut().filter(|it| it.id == id) else {
            return;
        };
        let (id, steers) = (id.to_owned(), sending.steers);
        if let Some(error) = error.filter(|_| !is_refusal) {
            // The turn that runs or comes next takes it, if Codex has it.
            sending.reply = Reply::Doubtful(error.into());
            let running = self.execution.as_ref().map(|it| it.turn_id.clone());
            sending.turn = sending.turn.take().or(running);
            return self.settle_sent(out);
        }
        if let Some(error) = error {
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
        sending.turn = Some(named.unwrap_or_default().into());
        sending.reply = Reply::Accepted;
        if named.is_none() {
            return self.give_up(
                "protocol_changed",
                "a message's reply without a turn's ID",
                out,
            );
        }
        self.settle_sent(out);
    }

    /// The turn that would have taken the message is over without it.
    fn settle_sent(&mut self, out: &mut AdapterStep) {
        if let Some(sending) = &self.sending
            && !matches!(sending.reply, Reply::Awaited)
            && sending
                .turn
                .as_ref()
                .is_some_and(|it| sending.over.contains(it))
        {
            self.sent_unknown(out);
        }
    }

    fn sent_unknown(&mut self, out: &mut AdapterStep) {
        let sending = self.sending.take().into_iter();
        out.events
            .extend(sending.map(|it| HarnessEvent::MessageUnknown { id: it.id }));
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
        if !matches!(self.sending, Some(Sending { steers: false, .. })) {
            self.announce(None, out);
        }
    }

    /// The running execution carries the message being sent, or began without one. Only the message's own item says that
    /// it does: Codex accepts one before it has written it down.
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
        let saved = message_ids.clone();
        out.events.push(if execution.announced {
            HarnessEvent::ExecutionJoined { message_ids }
        } else {
            execution.announced = true;
            HarnessEvent::ExecutionStarted { message_ids }
        });
        out.saved(saved);
    }

    fn on_notification(&mut self, method: &str, line: &Value, out: &mut AdapterStep) {
        let params = &line["params"];
        // One connection carries every thread, a subagent's too. A resume may repeat old executions.
        let Link::Ready(thread_id) = &self.link else {
            return;
        };
        let of = text(params, "/threadId").unwrap_or(thread_id);
        if of != thread_id && !self.subagents.contains_key(of) {
            return;
        }
        if matches!(method, "item/started" | "item/completed") {
            let item = &params["item"];
            match text(item, "/type") {
                Some("subAgentActivity") if item["kind"] == "started" => {
                    if let Some(child) =
                        text(item, "/agentThreadId").filter(|child| *child != thread_id)
                    {
                        self.subagents.entry(child.into()).or_default();
                    }
                }
                Some("collabAgentToolCall")
                    if method == "item/completed" && item["tool"] == "spawnAgent" =>
                {
                    for child in item["receiverThreadIds"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        if child != thread_id {
                            self.subagents.entry(child.into()).or_default();
                        }
                    }
                }
                _ => {}
            }
        }
        if of != thread_id {
            if matches!(method, "turn/completed" | "thread/closed") {
                self.subagents.remove(of);
                return;
            }
            let tools = self.subagents.get_mut(of).expect("a known subagent");
            match method {
                "item/started" | "item/completed" => {
                    let item = &params["item"];
                    if let Some(kind) = text(item, "/type")
                        .filter(|kind| TOOLS.split_whitespace().any(|it| it == *kind))
                    {
                        tools.report(kind, item, method == "item/completed", Some(of), out);
                    }
                }
                _ => {}
            }
            return;
        }
        match method {
            "turn/started" => match text(params, "/turn/id") {
                Some(id) => {
                    self.enter(id, out);
                    if let Some(sending) = &mut self.sending
                        && !matches!(sending.reply, Reply::Awaited)
                    {
                        sending.turn.get_or_insert_with(|| id.into());
                    }
                }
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
            // Marked as unstable in Codex's schema, so nothing depends on any of it.
            "item/autoApprovalReview/completed" => {
                if text(params, "/review/status") == Some("denied") {
                    let action = &params["action"];
                    let why = text(params, "/review/rationale");
                    out.events.push(HarnessEvent::PermissionRefused {
                        tool: text(action, "/type").unwrap_or("a tool").into(),
                        detail: action.clone(),
                        summary: summarize_action(action),
                        why: why.unwrap_or("Codex's own review refused it").into(),
                        tool_id: text(params, "/targetItemId").map(str::to_owned),
                    });
                }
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

    fn on_item(&mut self, item: &Value, turn_id: &str, ended: bool, out: &mut AdapterStep) {
        let kind = text(item, "/type").unwrap_or("untyped");
        if kind == "userMessage" {
            let is_sent = |id: &&str| self.sending.as_ref().is_some_and(|it| it.id == *id);
            let Ok(client_id) = text_if_any(item, "clientId") else {
                let what = "a message with an unreadable clientId";
                return self.give_up("protocol_changed", what, out);
            };
            if let Some(id) = client_id.filter(is_sent) {
                if turn_id.is_empty() {
                    let what = "a message's item without its turn";
                    return self.give_up("protocol_changed", what, out);
                }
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
                if item["changes"].is_array() {
                    let changes = item["changes"].clone();
                    execution.file_changes.insert(id.clone(), changes);
                }
                execution.tools.report(kind, item, ended, None, out);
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
        let Some(id) = text(ended, "/id") else {
            return self.give_up("protocol_changed", "a turn without its ID", out);
        };
        if !self.execution.as_ref().is_some_and(|it| it.turn_id == id) {
            return;
        }
        let Some(execution) = &self.execution else {
            return;
        };
        let changed = |what: &str| failed_with("protocol_changed", what);
        let ending = match (text(ended, "/status"), execution.changed) {
            (Some("completed"), None) => HarnessEvent::ExecutionCompleted {
                text: execution.answer.clone(),
            },
            (Some("completed"), Some(what)) => changed(what),
            (Some("interrupted"), _) => cancelled(),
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
        self.end_execution(ending, out);
    }

    fn end_execution(&mut self, ending: HarnessEvent, out: &mut AdapterStep) {
        self.announce(None, out);
        let Some(Execution { turn_id, .. }) = self.execution.take() else {
            return;
        };
        if let Some(sending) = &mut self.sending {
            sending.over.push(turn_id.clone());
        }
        self.settle_sent(out);
        self.withdraw(|_, it| text(&it.params, "/turnId") == Some(&turn_id), out);
        out.events.push(ending);
    }

    /// Codex waits for the answer to every one of these.
    fn on_request(&mut self, method: &str, rpc_id: &Value, line: &Value, out: &mut AdapterStep) {
        let params = &line["params"];
        let Some(kind) = Approval::of(method) else {
            let error = json!({ "code": -32601, "message": "Method not found" });
            out.write(json!({ "jsonrpc": "2.0", "id": rpc_id, "error": error }));
            return out.report(method, line);
        };
        // Codex counts from 0 in every process, so its ID alone would fit a later request too.
        if self.is_of_the_running_turn(params) {
            // Whatever asks comes after the message that its turn began with.
            self.announce(None, out);
        }
        let within = text(params, "/turnId").or(text(params, "/threadId"));
        let id = format!("{}:{rpc_id}", within.unwrap_or_default());
        let mut detail = params.clone();
        if kind == Approval::FileChange {
            let execution = self.execution.as_ref();
            let changes = text(params, "/itemId")
                .and_then(|item| execution.and_then(|it| it.file_changes.get(item)).cloned());
            detail["changes"] = changes.unwrap_or_else(|| "unknown: Codex didn't say".into());
        }
        let summary = summarize_request(kind, params, &detail);
        out.events.push(HarnessEvent::PermissionOpened {
            id: id.clone(),
            tool: kind.tool(params).into(),
            detail,
            summary,
        });
        let permission = Permission {
            rpc_id: rpc_id.clone(),
            kind,
            params: params.clone(),
        };
        self.permissions.insert(id, permission);
    }

    fn is_of_the_running_turn(&self, params: &Value) -> bool {
        let (Link::Ready(thread_id), Some(execution)) = (&self.link, &self.execution) else {
            return false;
        };
        text(params, "/threadId") == Some(thread_id)
            && text(params, "/turnId") == Some(&execution.turn_id)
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
        self.sent_unknown(out);
        self.end_execution(failed_with(reason, detail), out);
        out.request_signal_interrupt = true;
        self.link = Link::Broken(broken);
    }

    fn interrupt(&mut self, out: &mut AdapterStep) {
        if let (Some(execution), Link::Ready(thread_id)) = (&mut self.execution, &self.link) {
            execution.interrupting = true;
            let params = json!({ "threadId": thread_id, "turnId": execution.turn_id });
            self.call(INTERRUPT, "turn/interrupt", params, out);
        }
    }

    fn is_opening(&self) -> bool {
        matches!(self.link, Link::Opening | Link::Telling(_))
    }

    fn owes(&self) -> Vec<(String, u64)> {
        let mut owed = Vec::new();
        let execution = self.execution.as_ref();
        if self.is_opening() {
            owed.push(("the conversation as it stands".into(), REPLY_LIMIT_MS));
        }
        match &self.sending {
            Some(Sending {
                id,
                reply: Reply::Awaited,
                ..
            }) => owed.push((format!("the reply to message {id}"), REPLY_LIMIT_MS)),
            Some(Sending {
                id,
                turn: None,
                reply,
                ..
            }) => {
                let after = match reply {
                    Reply::Doubtful(error) => format!(" after the error {error:?}"),
                    _ => String::new(),
                };
                owed.push((
                    format!("what became of message {id}{after}"),
                    REPLY_LIMIT_MS,
                ));
            }
            // An execution that runs takes it in its own time.
            Some(Sending {
                id, turn: Some(_), ..
            }) if execution.is_none() => {
                owed.push((format!("the execution of message {id}"), REPLY_LIMIT_MS));
            }
            _ => {}
        }
        if execution.is_some_and(|it| it.interrupting) {
            owed.push((
                "the end of an interrupted execution".into(),
                INTERRUPT_LIMIT_MS,
            ));
        }
        owed
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        if self.sending.is_none() {
            // Whether the turn carries that message was open only while there was one.
            self.announce(None, &mut out);
        }
        self.owed.update(self.owes());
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

    fn readiness(&self) -> Readiness {
        match &self.link {
            Link::Ready(_) => Readiness::Ready,
            Link::New => Readiness::NotYet,
            Link::Opening | Link::Telling(_) => Readiness::Behind,
            Link::Broken(reason) => Readiness::Never(reason.clone()),
        }
    }

    fn on_message_waiting(&mut self, _: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Link::New = self.link {
            self.initialize(&mut out);
        }
        self.finish(out)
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
        let Link::Ready(thread_id) = &self.link else {
            return out;
        };
        let mut params = json!({
            "threadId": thread_id,
            "clientUserMessageId": id,
            "input": [{ "type": "text", "text": text }],
        });
        let joined = self.execution.as_ref().filter(|_| join_active);
        let method = if let Some(execution) = joined {
            params["expectedTurnId"] = json!(execution.turn_id);
            "turn/steer"
        } else {
            if let Some(effort) = &self.request.policy.effort {
                params["effort"] = json!(effort);
            }
            "turn/start"
        };
        self.sending = Some(Sending {
            id: id.into(),
            steers: joined.is_some(),
            turn: joined.map(|it| it.turn_id.clone()),
            over: Vec::new(),
            reply: Reply::Awaited,
        });
        self.call(id, method, params, &mut out);
        self.finish(out)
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
        // Its answer to most of these has no room for words. The turn waits for the answer, so what joins it before that is
        // there when the agent goes on.
        if let (false, Some(why)) = (allow, message)
            && self.is_of_the_running_turn(&asked.params)
        {
            let tool = asked.kind.tool(&asked.params);
            let said = format!("[Meridian] What you asked for ({tool}) was declined: {why}");
            let params = json!({
                "threadId": asked.params["threadId"],
                "expectedTurnId": asked.params["turnId"],
                "input": [{ "type": "text", "text": said }],
            });
            self.call(REASON, "turn/steer", params, &mut out);
        }
        let result = asked.kind.answer(&asked.params, allow, message);
        out.write(json!({ "jsonrpc": "2.0", "id": asked.rpc_id, "result": result }));
        out.events.push(HarnessEvent::PermissionClosed {
            id: id.into(),
            decision: if allow { "allow" } else { "deny" }.into(),
            tool_id: text(&asked.params, "/itemId").map(str::to_owned),
        });
        self.finish(out)
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        self.interrupt(&mut out);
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

fn failed_with(reason: &str, what: &str) -> HarnessEvent {
    failed(reason, Some(format!("Codex: {what}")))
}

fn with_reason(what: Option<String>, reason: Option<&str>) -> Option<String> {
    let what = what.filter(|it| !it.is_empty());
    let reason = reason.filter(|it| !it.is_empty() && what.as_deref() != Some(*it));
    match (what, reason) {
        (Some(what), Some(reason)) => Some(format!("{what} ({reason})")),
        (Some(what), None) => Some(what),
        (None, Some(reason)) => Some(reason.to_owned()),
        (None, None) => None,
    }
}

/// What a person decides on in Codex: the command, file paths, or question, plus Codex's reason if any.
fn summarize_request(kind: Approval, params: &Value, detail: &Value) -> Option<String> {
    let reason = text(params, "/reason");
    match kind {
        Approval::Command => {
            let cmd = text(params, "/command")
                .map(str::to_owned)
                .or_else(|| {
                    params["argv"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                });
            with_reason(cmd, reason)
        }
        Approval::FileChange => {
            let changes = match &detail["changes"] {
                Value::String(text) => Some(text.clone()),
                Value::Array(items) => {
                    let paths: Vec<_> = items
                        .iter()
                        .filter_map(|it| it.as_str().or_else(|| it["path"].as_str()))
                        .collect();
                    (!paths.is_empty()).then(|| paths.join(", "))
                }
                Value::Object(map) if !map.is_empty() => {
                    Some(map.keys().cloned().collect::<Vec<_>>().join(", "))
                }
                _ => None,
            };
            with_reason(changes, reason)
        }
        Approval::Permissions => with_reason(None, reason),
        Approval::Questions => {
            let first = params["questions"].as_array().and_then(|it| it.first());
            let what = first.and_then(|q| text(q, "/question").or_else(|| text(q, "/header")));
            what.map(str::to_owned)
        }
        Approval::Elicitation => text(params, "/message").map(str::to_owned),
    }
}

fn summarize_action(action: &Value) -> Option<String> {
    ["command", "path", "url"]
        .iter()
        .find_map(|key| action[key].as_str().filter(|it| !it.is_empty()))
        .map(str::to_owned)
}
