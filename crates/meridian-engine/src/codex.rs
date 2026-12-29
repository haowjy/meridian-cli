//! Codex, as `codex app-server --stdio` or as the server of a person's TUI: JSON-RPC both ways.
//!
//! `Session` says which of the two, and its methods hold what they differ in beside connecting. How a shared
//! thread connects, and catches up after a connection was lost, is in `attached`.

mod attached;
mod sandbox;

pub(crate) use attached::attach;

use crate::contract::{
    AdapterStep, CALL_LIMIT_SECS, CliAdapter, Harness, HarnessCapabilities, LaunchError,
    LaunchPlan, LaunchRequest, NewInstructions, Owed, Phase, ProjectFile, Readiness, SessionMode,
    Usage, UserFiles, UsersPlace, cancelled, failed, text, text_if_any, withdrawn,
};
use crate::events::HarnessEvent;
use crate::sandbox::{System, UserSetup};
use attached::Shared;
use sandbox::{Projection, READ_ONLY};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;

/// Where Codex keeps its settings and sessions, instead of `~/.codex`.
const HOME_VARIABLE: &str = "CODEX_HOME";

/// How long Codex may take over a message, and to open a conversation. A long one takes seconds.
const REPLY_LIMIT_MS: u64 = 120_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;
/// The end of the CLI waits for both of these, and with the time that the CLI gets to exit they have to fit into what a host
/// allows for it all: Meridian's daemon 30 s. Each takes milliseconds, unless Codex hangs.
const REST_LIMIT_MS: u64 = 10_000;
const HAND_BACK_LIMIT_MS: u64 = 2_000;

/// JSON-RPC's errors for a request that Codex took nothing of: it is invalid, or its parameters are, as of a message that
/// is too long. After any other it may have the message.
const REFUSALS: [i64; 2] = [-32600, -32602];

/// Our own requests' IDs. A message's request carries the message's ID.
const INITIALIZE: &str = "engine:initialize";
const REQUIREMENTS: &str = "engine:requirements";
const CONFIG: &str = "engine:config";
const PARENT: &str = "engine:parent";
const THREAD: &str = "engine:thread";
const NEW_INSTRUCTIONS: &str = "engine:new-instructions";
const INTERRUPT: &str = "engine:interrupt";
const HAND_BACK: &str = "engine:hand-back";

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

    fn asked_fields(&self) -> &'static [&'static str] {
        &["networkApprovalContext", "command", "changes"]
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
            reports_background: false,
            takes_skills: false,
            takes_extensions: false,
            takes_server: true,
            needs_program: false,
            needs_whole_session_id: false,
            late_results_follow_the_screen: false,
            tui_has_server: true,
            closing_check: true,
            default_cache_lifetime_secs: Some(1800),
            min_version: "0.179.0",
            new_instructions: NewInstructions::Added,
        }
    }

    fn project_files(&self) -> &'static [ProjectFile] {
        &[(".codex", None), (".agents", None)]
    }

    fn users_places(&self) -> &'static [UsersPlace] {
        &[(".codex", Some((HOME_VARIABLE, "")))]
    }

    fn follows_replaced_roots(&self, system: System) -> bool {
        system == System::Linux
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let mut args = vec!["app-server", "--stdio"];
        args.extend(NO_LOGIN_SHELL);
        let mut args: Vec<_> = args.into_iter().map(OsString::from).collect();
        let sandbox = projection(request);
        let settings = sandbox.iter().flat_map(|it| &it.args);
        args.extend(settings.map(OsString::from));
        let mut plan = LaunchPlan::new(self, request, "codex", args, Some(HOME_VARIABLE))?;
        if let Some(sandbox) = sandbox {
            plan.enforcement = Some(sandbox.report);
            plan.mount_points = sandbox.mount_points;
        }
        Ok(plan)
    }

    fn read_setup(&self, request: &LaunchRequest, files: &UserFiles) -> Result<UserSetup, String> {
        let account = request.account_dir.clone();
        let account = account.or_else(|| (files.variable)(HOME_VARIABLE));
        let account = account.unwrap_or_else(|| files.home.join(".codex"));
        sandbox::read_setup(request, files, &account)
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        let total = match request.mode {
            SessionMode::Fresh => Some(Usage::default()),
            SessionMode::Resume(_) | SessionMode::Fork(_) => None,
        };
        let session = Session::Own(Box::new(request.clone()), projection(request).map(Box::new));
        Box::new(CodexAdapter::new(session, Link::New, total))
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

fn projection(request: &LaunchRequest) -> Option<Projection> {
    let policy = request.sandbox.as_ref()?;
    Some(sandbox::project(request, policy))
}

/// Whose thread it is.
enum Session {
    /// Ours, in a process that the engine started.
    Own(Box<LaunchRequest>, Option<Box<Projection>>),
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
            Self::Own(..) => {
                let error = json!({ "code": -32601, "message": "Method not found" });
                out.write(json!({ "jsonrpc": "2.0", "id": rpc_id, "error": error }));
                out.report(method, line);
            }
            Self::Shared(_) => attached::leave_to_the_tui(method, line, out),
        }
    }

    /// What became of a permission request that we answered. A person may have been faster, and Codex doesn't
    /// say whose answer counted.
    fn decision(&self, allow: bool) -> &'static str {
        match self {
            Self::Own(..) if allow => "allow",
            Self::Own(..) => "deny",
            Self::Shared(_) => "answered",
        }
    }

    /// Whether what came with a new connection isn't complete yet.
    fn is_unsettled(&self) -> bool {
        matches!(self, Self::Shared(shared) if shared.is_unsettled)
    }

    fn why_silent(&self, owed: &str) -> String {
        match self {
            Self::Shared(Shared {
                lost: Some(lost), ..
            }) => format!("the connection is lost: {lost}"),
            _ => format!("{owed} never came"),
        }
    }

    /// The server isn't ours to signal, so there only the connection to it ends.
    fn end(&self, why: &str, out: &mut AdapterStep) {
        match self {
            Self::Own(..) => out.request_signal_interrupt = true,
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
    /// What a thread is to have of the user's, until it is opened.
    mcp_servers: Map<String, Value>,
    permissions: BTreeMap<String, Permission>,
    phase: Phase,
    owed: Owed,
    hand_back: HandBack,
    /// The person's own instructions, by their configuration.
    configured: Option<String>,
}

/// Before the end, a thread that ran under a policy gets permissions that a bare Codex has too.
#[derive(Clone, Copy, PartialEq)]
enum HandBack {
    /// The CLI isn't to end yet, or this is over.
    Idle,
    /// Until the thread is open, which already gives it our permissions, and until no turn runs.
    Due,
    Asked,
}

enum Link {
    /// The first message opens it.
    New,
    /// Of a shared thread: until the host has a connection. A message may wait for that.
    Lost {
        awaited: bool,
    },
    Opening,
    /// It is open, and has yet to take our new instructions.
    Telling(String),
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
    /// The connection that the message was written to is gone.
    Lost,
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
    tools: BTreeMap<String, bool>,
    /// By item, the paths and the diff of each file. A request to allow them names only the item.
    file_changes: BTreeMap<String, Value>,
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
            mcp_servers: Map::new(),
            permissions: BTreeMap::new(),
            phase: Phase::default(),
            owed: Owed::default(),
            hand_back: HandBack::Idle,
            configured: None,
        }
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        let method = text(line, "/method");
        if method.is_some() && self.hold(line) {
            return;
        }
        match (method, line.get("id")) {
            (Some(method), Some(id)) => self.on_request(method, id, line, out),
            (Some(method), None) => self.on_notification(method, line, out),
            (None, Some(id)) => self.on_reply(id.as_str().unwrap_or_default(), line, out),
            (None, None) => self.on_connection(line, out),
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
            INITIALIZE | REQUIREMENTS | CONFIG if error.is_some() => {
                self.give_up("handshake_failed", error.unwrap_or_default(), out);
            }
            INITIALIZE if !result.is_object() => {
                self.give_up("protocol_changed", "initialize without a result", out);
            }
            INITIALIZE => {
                out.write(json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
                match &self.session {
                    Session::Own(request, Some(_)) => {
                        if let Err(why) = request.check_version(text(result, "/userAgent")) {
                            return self.give_up("sandbox_unsafe", &why, out);
                        }
                        self.call(REQUIREMENTS, "configRequirements/read", json!({}), out);
                    }
                    Session::Own(request, None) if request.system_prompt.is_some() => {
                        let params = config_params(&json!(request.cwd));
                        self.call(CONFIG, "config/read", params, out);
                    }
                    Session::Own(..) => self.find_thread(Map::new(), out),
                    Session::Shared(_) => self.subscribe(out),
                }
            }
            REQUIREMENTS => self.on_requirements(result, out),
            CONFIG => self.on_config(result, out),
            PARENT => self.on_parent(result, error, out),
            THREAD => match self.session {
                Session::Own(..) => self.on_thread(result, error, out),
                Session::Shared(_) => self.on_subscribed(result, error, out),
            },
            NEW_INSTRUCTIONS => self.on_told(error, out),
            attached::HISTORY => self.on_history(result, error, out),
            INTERRUPT => {}
            HAND_BACK => {
                self.hand_back = HandBack::Idle;
                if failure.is_some() {
                    out.report("thread/settings/update", line);
                }
            }
            _ if self.on_settled(id, out) => {}
            _ => {
                let is_refusal =
                    failure.is_some_and(|error| REFUSALS.iter().any(|code| error["code"] == *code));
                self.on_message_reply(id, result, error, is_refusal, out);
            }
        }
    }

    /// Whoever manages the machine or the account sets these, and no setting of ours is above them.
    fn on_requirements(&mut self, result: &Value, out: &mut AdapterStep) {
        let Session::Own(request, Some(sandbox)) = &self.session else {
            return;
        };
        let Some(requirements) = result.get("requirements") else {
            return self.give_up("protocol_changed", "no requirements in the reply", out);
        };
        if let Err(why) = sandbox.check_requirements(&requirements["network"]) {
            return self.give_up("sandbox_unsafe", &why, out);
        }
        let params = config_params(&json!(request.cwd));
        self.call(CONFIG, "config/read", params, out);
    }

    /// What a policy and our instructions need to know of the user's configuration, before a thread is there.
    fn on_config(&mut self, result: &Value, out: &mut AdapterStep) {
        let Session::Own(_, sandbox) = &self.session else {
            return;
        };
        let servers = &result["config"]["mcp_servers"];
        if !result["config"].is_object() || !(servers.is_null() || servers.is_object()) {
            return self.give_up("protocol_changed", "config/read without config", out);
        }
        self.configured = text(&result["config"], INSTRUCTIONS).map(str::to_owned);
        let Some(sandbox) = sandbox else {
            return self.find_thread(Map::new(), out);
        };
        if sandbox.needs_own_profile() {
            let Some(layers) = result["layers"].as_array() else {
                return self.give_up("protocol_changed", "config/read without layers", out);
            };
            if let Err(why) = sandbox::check_layers(layers) {
                return self.give_up("sandbox_unsafe", &why, out);
            }
        }
        let proxy = &result["config"]["features"]["network_proxy"];
        if let Err(why) = sandbox.check_proxy(proxy) {
            return self.give_up("sandbox_unsafe", &why, out);
        }
        // Only the thread's own table can turn one off: it replaces the launch flags'.
        let names = servers.as_object().into_iter().flat_map(Map::keys);
        let off = names
            .filter(|_| sandbox.without_servers)
            .map(|name| (name.clone(), json!({ "enabled": false })));
        self.find_thread(off.collect(), out);
    }

    /// A fork would run on the configured model and effort, so its parent is asked for its own first.
    fn find_thread(&mut self, mcp_servers: Map<String, Value>, out: &mut AdapterStep) {
        self.mcp_servers = mcp_servers;
        let Session::Own(request, _) = &self.session else {
            return;
        };
        match &request.mode {
            SessionMode::Fork(parent) => {
                let params = json!({ "threadId": parent, "includeTurns": false });
                self.call(PARENT, "thread/read", params, out);
            }
            _ => self.open_thread(out),
        }
    }

    fn on_parent(&mut self, result: &Value, error: Option<&str>, out: &mut AdapterStep) {
        let Session::Own(request, _) = &mut self.session else {
            return;
        };
        if let Some(error) = error {
            let failure = request.mode.failure();
            return self.give_up(failure, error, out);
        }
        let of_parent = |name: &str| text(&result["thread"], name).map(str::to_owned);
        request.model = of_parent("/model").or(request.model.take());
        request.effort = of_parent("/reasoningEffort").or(request.effort.take());
        if request.model.is_none() {
            let problem = "thread/read without the model that the parent runs on";
            return self.give_up("protocol_changed", problem, out);
        }
        self.open_thread(out);
    }

    fn open_thread(&mut self, out: &mut AdapterStep) {
        if self.hand_back == HandBack::Due {
            // Nobody is to use it any more, and a fork would stay behind.
            self.hand_back = HandBack::Idle;
            return;
        }
        let mut mcp_servers = std::mem::take(&mut self.mcp_servers);
        let Session::Own(request, sandbox) = &self.session else {
            return;
        };
        let mut params = json!({ "cwd": request.cwd });
        if let Some(model) = &request.model {
            params["model"] = json!(model);
        }
        let mut config = Map::new();
        if let Some(sandbox) = sandbox {
            // A thread with a history otherwise keeps what it was saved with. Never `sandbox` too: it would undo these.
            config.extend(sandbox.config.clone());
            params["approvalPolicy"] = json!(sandbox.approval_policy);
            params["approvalsReviewer"] = json!("user");
        }
        if let Some(server) = &request.server {
            // In a launch's flags it would be lost: these take the place of those.
            let about = json!({
                "enabled": true,
                // Else the first request goes to the model without its tools, if it isn't up yet.
                "required": true,
                "command": server.program,
                "args": server.args,
                "env_vars": server.variables,
                "default_tools_approval_mode": "approve",
                "tool_timeout_sec": CALL_LIMIT_SECS,
            });
            mcp_servers.insert(server.name.clone(), about);
        }
        if !mcp_servers.is_empty() {
            config.insert("mcp_servers".into(), json!(mcp_servers));
        }
        if !config.is_empty() {
            params["config"] = json!(config);
        }
        if let Some(ours) = &request.system_prompt {
            add_instructions(&mut params, self.configured.as_deref(), ours);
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
        let Session::Own(request, sandbox) = &self.session else {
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
        if let Some(sandbox) = sandbox
            && text(result, "/activePermissionProfile/id") != Some(sandbox.profile)
        {
            let why = "Codex didn't take the permissions of this launch";
            return self.give_up("sandbox_unsafe", why, out);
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
        let (Link::Telling(id), Session::Own(request, _)) = (&self.link, &self.session) else {
            return;
        };
        if let Some(error) = error {
            let why = format!("it didn't take the new instructions: {error}");
            return self.give_up(request.mode.failure(), &why, out);
        }
        let native_id = id.clone();
        let name = Some(request.instructions_name.clone());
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
            self.settle_sent(out);
            return self.on_stir(out);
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
        self.on_stir(out);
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
    /// it does: Codex accepts one before it has written it down, and in a shared thread the turn may be the person's.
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
        if method == "thread/status/changed" {
            self.on_status(params, out);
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
        self.told = Told::UpTo(turn_id.clone());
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
        let tool = match method {
            "item/commandExecution/requestApproval" => "commandExecution",
            "item/fileChange/requestApproval" => "fileChange",
            "item/permissions/requestApproval" => "permissions",
            "item/tool/requestUserInput" => "requestUserInput",
            "mcpServer/elicitation/request" => text(params, "/serverName").unwrap_or("mcp"),
            _ => return self.session.on_unknown_request(method, rpc_id, line, out),
        };
        // Codex counts from 0 in every process, so its ID alone would fit a later request too.
        if self.is_of_the_running_turn(params) {
            // Whatever asks comes after the message that its turn began with.
            self.announce(None, out);
        } else if self.is_shared() {
            return;
        }
        let within = text(params, "/turnId").or(text(params, "/threadId"));
        let id = format!("{}:{rpc_id}", within.unwrap_or_default());
        if let Some(known) = self.permissions.get_mut(&id) {
            known.repeated = true;
            return;
        }
        let mut detail = params.clone();
        if tool == "fileChange" {
            let execution = self.execution.as_ref();
            let changes = text(params, "/itemId")
                .and_then(|item| execution.and_then(|it| it.file_changes.get(item)).cloned());
            detail["changes"] = changes.unwrap_or_else(|| "unknown: Codex didn't say".into());
        }
        out.events.push(HarnessEvent::PermissionOpened {
            id: id.clone(),
            tool: tool.into(),
            detail,
        });
        let permission = Permission {
            rpc_id: rpc_id.clone(),
            method: method.into(),
            params: params.clone(),
            repeated: true,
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
        self.session.end(&broken, out);
        self.link = Link::Broken(broken);
    }

    fn interrupt(&mut self, out: &mut AdapterStep) {
        if let (Some(execution), Link::Ready(thread_id)) = (&mut self.execution, &self.link) {
            execution.interrupting = true;
            let params = json!({ "threadId": thread_id, "turnId": execution.turn_id });
            self.call(INTERRUPT, "turn/interrupt", params, out);
        }
    }

    /// The next step to it. A message on its way may still begin a turn.
    fn hand_back(&mut self, out: &mut AdapterStep) {
        match (&self.execution, &self.sending, &self.link) {
            (Some(execution), ..) if execution.interrupting => {}
            (Some(_), ..) => self.interrupt(out),
            (None, None, Link::Ready(thread_id)) => {
                let params = json!({
                    "threadId": thread_id, "permissions": READ_ONLY, "approvalPolicy": "on-request",
                });
                self.hand_back = HandBack::Asked;
                self.call(HAND_BACK, "thread/settings/update", params, out);
            }
            _ => {}
        }
    }

    fn owes(&self) -> Vec<(String, u64)> {
        match self.hand_back {
            HandBack::Idle => {}
            HandBack::Due => return vec![("a thread without a turn".into(), REST_LIMIT_MS)],
            HandBack::Asked => return vec![("a reply".into(), HAND_BACK_LIMIT_MS)],
        }
        let mut owed = Vec::new();
        let execution = self.execution.as_ref();
        let waits = self.sending.is_some() || execution.is_some();
        let is_behind = match self.link {
            Link::Opening | Link::Telling(_) => true,
            // The host may take its time while nobody waits.
            Link::Lost { awaited } => awaited || waits,
            Link::Ready(_) | Link::Unsaved(_) => self.session.is_unsettled(),
            Link::New | Link::Broken(_) => false,
        };
        if is_behind {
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
        if self.hand_back == HandBack::Due {
            self.hand_back(&mut out);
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

    fn is_shared(&self) -> bool {
        matches!(self.session, Session::Shared(_))
    }

    fn readiness(&self) -> Readiness {
        match &self.link {
            Link::Ready(_) | Link::Unsaved(_) if !self.session.is_unsettled() => Readiness::Ready,
            Link::New => Readiness::NotYet,
            Link::Lost { .. }
            | Link::Opening
            | Link::Telling(_)
            | Link::Ready(_)
            | Link::Unsaved(_) => Readiness::Behind,
            Link::Broken(reason) => Readiness::Never(reason.clone()),
        }
    }

    fn on_message_waiting(&mut self, _: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        match &mut self.link {
            Link::New => self.initialize(&mut out),
            Link::Lost { awaited } => *awaited = true,
            _ => {}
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
        let (Link::Ready(thread_id) | Link::Unsaved(thread_id)) = &self.link else {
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
            if let Session::Own(request, _) = &self.session
                && let Some(effort) = &request.effort
            {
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
        self.interrupt(&mut out);
        self.finish(out)
    }

    /// The saved thread names the profile it ran under, and without one of that name a bare Codex doesn't open it.
    fn on_close(&mut self) -> AdapterStep {
        if let (Session::Own(_, Some(_)), Link::Opening | Link::Telling(_) | Link::Ready(_)) =
            (&self.session, &self.link)
        {
            self.hand_back = HandBack::Due;
        }
        self.finish(AdapterStep::default())
    }

    fn holds_open(&self) -> bool {
        self.hand_back != HandBack::Idle && !matches!(self.link, Link::Broken(_))
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        let overdue = self.owed.overdue(now_ms);
        if self.hand_back != HandBack::Idle {
            if let Some(owed) = overdue {
                self.hand_back = HandBack::Idle;
                let why = format!("{owed} never came, and the thread keeps its permissions");
                out.report("thread/settings/update", &json!(why));
            }
        } else if let Some(owed) = overdue {
            let why = self.session.why_silent(&owed);
            self.give_up("protocol_changed", &why, &mut out);
        }
        self.finish(out)
    }
}

fn failed_with(reason: &str, what: &str) -> HarnessEvent {
    failed(reason, Some(format!("Codex: {what}")))
}
