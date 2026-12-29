//! Claude Code, as `claude -p` with stream-json both ways.

mod carried;
mod sandbox;
mod users;

use crate::contract::{
    AdapterStep, ChatClient, CliAdapter, Harness, HarnessCapabilities, LaunchError, LaunchPlan,
    LaunchRequest, NewInstructions, Owed, Phase, ProjectFile, Readiness, SessionMode, Timer, Usage,
    UserFiles, UsersPlace, cancelled, failed, text, text_if_any,
};
use crate::events::HarnessEvent;
use crate::sandbox::{Carried, McpServer, Sandbox, System, UserSetup};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;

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
/// It answers as soon as it has started, in less than a second.
const SETTINGS_LIMIT_MS: u64 = 30_000;
const SETTINGS: &str = "engine:settings";
const INITIALIZE: &str = "engine:initialize";
const SERVERS: &str = "engine:servers";
/// Claude itself gives up after 30 s, says that it failed, and goes on without it.
const SERVERS_LIMIT_MS: u64 = 60_000;
/// How long until it is asked again whether the server is up.
const SERVERS_AGAIN_MS: u64 = 200;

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

pub(crate) struct Claude;

impl Harness for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn asked_fields(&self) -> &'static [&'static str] {
        &["input"]
    }

    fn session_variable(&self) -> Option<&'static str> {
        Some("CLAUDE_CODE_SESSION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: false,
            can_join_mid_execution: true,
            supports_permissions: true,
            reports_background: true,
            takes_skills: false,
            takes_extensions: false,
            takes_server: true,
            needs_program: false,
            needs_whole_session_id: true,
            late_results_follow_the_screen: true,
            chat_client: ChatClient::InTheTui,
            closing_check: false,
            // An hour on some accounts. The shorter one is never wrong about a warm cache.
            default_cache_lifetime_secs: Some(300),
            min_version: "2.1.345",
            new_instructions: NewInstructions::Replaced { since: "2.1.257" },
        }
    }

    fn project_files(&self) -> &'static [ProjectFile] {
        &[
            (".claude", None),
            (".mcp.json", Some("{\"mcpServers\":{}}\n")),
        ]
    }

    fn users_places(&self) -> &'static [UsersPlace] {
        // It takes `env` from the first, whatever settings are left out.
        &[
            (".claude.json", None),
            (".claude", Some((CONFIG_VARIABLE, ""))),
        ]
    }

    fn follows_replaced_roots(&self, _: System) -> bool {
        false
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let mut args = args(request);
        let refused = |setting| LaunchError::SettingUnsupported {
            cli: self.name(),
            setting,
        };
        let limits = match &request.sandbox {
            Some(_) if request.system_prompt_file.is_some() && request.system_prompt.is_none() => {
                return Err(refused(
                    "a policy with a system prompt file that wasn't read before the launch",
                ));
            }
            Some(sandbox) => {
                let carried = carried(request)
                    .ok_or_else(|| refused("a policy before the user's setup was read with it"))?;
                Some((
                    sandbox::project(request, sandbox, carried),
                    &carried.sign_in,
                ))
            }
            None => {
                let settings = carried(request).map(|it| it.settings.to_string());
                let settings = settings.map(|it| ["--settings".into(), it.into()]);
                args.extend(settings.into_iter().flatten());
                None
            }
        };
        args.extend(limits.iter().flat_map(|(it, _)| it.args.clone()));
        let mut plan = LaunchPlan::new(self, request, "claude", args, Some(CONFIG_VARIABLE))?;
        if let (Some((projection, sign_in)), Some(sandbox)) = (limits, &request.sandbox) {
            let opens = |(name, _): &(OsString, _)| users::OPENERS.iter().any(|it| name == it);
            plan.env.retain(|it| !opens(it));
            plan.env_remove.extend(users::OPENERS.map(OsString::from));
            plan.enforcement = Some(projection.report);
            plan.mount_points = projection.mount_points;
            let sign_in = sign_in
                .iter()
                .map(|(name, value)| (name.into(), value.into()));
            let is_new = |(name, _): &(OsString, _)| !plan.env.iter().any(|(it, _)| it == name);
            let sign_in: Vec<_> = sign_in.filter(is_new).collect();
            plan.env.extend(sign_in);
            // It closes Claude's usual one too, which the user's own sessions share.
            let temp_dir = sandbox.temp_dir.clone();
            plan.env
                .push(("CLAUDE_CODE_TMPDIR".into(), temp_dir.into()));
        }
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

    fn read_setup(&self, request: &LaunchRequest, files: &UserFiles) -> Result<UserSetup, String> {
        let account = request.account_dir.clone();
        let account = account.or_else(|| (files.variable)(CONFIG_VARIABLE));
        users::read_setup(request, files, account)
    }

    fn refuses_message(&self, text: &str) -> Option<&'static str> {
        let command = text.split_whitespace().next()?;
        let moves = MOVES.contains(&command);
        moves.then_some("a headless spawn cannot move to another conversation")
    }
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
    if let Some(effort) = &request.effort {
        flag("--effort", effort.into());
    }
    match (&request.system_prompt_file, &request.system_prompt) {
        // `initialize` has it, which would take the place of a flag.
        _ if request.sandbox.is_some() => {}
        (Some(file), _) => flag("--append-system-prompt-file", file.into()),
        (None, Some(prompt)) => flag("--append-system-prompt", prompt.into()),
        (None, None) => {}
    }
    if request.instructions_changed {
        args.extend(NOT_THE_FIRST.map(OsString::from));
    }
    args
}

fn control(id: &str, asked: Value) -> Value {
    json!({ "type": "control_request", "request_id": id, "request": asked })
}

/// What a Claude with a policy is told in place of what it would find by itself. By its standard input, since an argument is
/// limited and anybody on the machine can read it. A conversation keeps the system prompt it began with, whatever this says,
/// but for [`NOT_THE_FIRST`].
fn initialize(request: &LaunchRequest) -> Value {
    let prompts = [
        request.system_prompt.as_deref(),
        carried(request).map(|it| it.prompt.as_str()),
    ];
    let prompts: Vec<_> = prompts.into_iter().flatten().collect();
    json!({ "subtype": "initialize", "appendSystemPrompt": prompts.join("\n\n") })
}

fn carried(request: &LaunchRequest) -> Option<&Carried> {
    request.user.as_ref()?.carried.as_ref()
}

struct ClaudeAdapter {
    mode: SessionMode,
    loaded: Loaded,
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
    owed: Owed,
    interrupts: u32,
    /// The limit of a plan that is used up, as last reported.
    spent: Option<Value>,
    /// Why this process can't be used any more.
    broken: Option<String>,
}

/// Whether the settings that Claude loaded keep what the report promised, and the agent can reach its host. Without a policy there
/// is nothing to keep.
enum Loaded {
    Unasked(Box<LaunchRequest>),
    Asked(Box<LaunchRequest>),
    /// The settings are fine, and it still starts the host's server. When to ask again how that stands.
    Starting(McpServer, Timer),
    Fine,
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
            loaded: match request.sandbox {
                Some(_) => Loaded::Unasked(Box::new(request.clone())),
                None => Loaded::Fine,
            },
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
            "control_response" if line["response"]["request_id"] == INITIALIZE => {
                self.on_initialized(&line["response"], out);
            }
            "control_response" if line["response"]["request_id"] == SETTINGS => {
                self.on_loaded(&line["response"], out);
            }
            "rate_limit_event" => {
                let info = &line["rate_limit_info"];
                // A short-term limit is rejected too, without naming a window.
                let spent = info["status"] == "rejected" && info["rateLimitType"].is_string();
                self.spent = spent.then(|| info.clone());
            }
            "control_response" if line["response"]["request_id"] == SERVERS => {
                self.on_servers(&line["response"], out);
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

    fn on_initialized(&mut self, response: &Value, out: &mut AdapterStep) {
        if text(response, "/subtype") != Some("success") {
            let why = text(response, "/error").unwrap_or("it refused the instructions");
            return self.give_up("handshake_failed", why, out);
        }
        let Loaded::Asked(request) = &self.loaded else {
            return;
        };
        if let Err(why) = request.check_version(text(response, "/response/claude_code_version")) {
            return self.give_up("sandbox_unsafe", &why, out);
        }
        out.write(control(SETTINGS, json!({ "subtype": "get_settings" })));
    }

    fn on_loaded(&mut self, response: &Value, out: &mut AdapterStep) {
        let Loaded::Asked(request) = &self.loaded else {
            return;
        };
        let Some(Sandbox { policy, server, .. }) = &request.sandbox else {
            return;
        };
        let checked = match text(response, "/subtype") {
            Some("success") => sandbox::check_loaded(request, policy, &response["response"]),
            _ => Err("Claude didn't say which settings it loaded".into()),
        };
        match checked {
            Ok(()) => {
                self.loaded = match server {
                    Some(server) => {
                        out.write(control(SERVERS, json!({ "subtype": "mcp_status" })));
                        Loaded::Starting(server.clone(), Timer::Off)
                    }
                    None => Loaded::Fine,
                }
            }
            Err(why) => self.give_up("sandbox_unsafe", &why, out),
        }
    }

    /// Without its server the agent would work on, and could neither ask nor tell its host anything.
    fn on_servers(&mut self, response: &Value, out: &mut AdapterStep) {
        let Loaded::Starting(ours, again) = &mut self.loaded else {
            return;
        };
        let servers = response["response"]["mcpServers"].as_array();
        let server = servers
            .into_iter()
            .flatten()
            .find(|it| it["name"] == *ours.name);
        let state = server.and_then(|it| text(it, "/status"));
        match state {
            Some("connected") => self.loaded = Loaded::Fine,
            Some("pending") => *again = Timer::Armed(SERVERS_AGAIN_MS),
            _ => {
                let state = state.unwrap_or("not there");
                let why = server
                    .and_then(|it| text(it, "/error"))
                    .unwrap_or("Claude doesn't say why");
                let detail = format!(
                    "the MCP server `{}` ({}), by which this agent reaches Meridian, is {state}: {why}",
                    ours.name,
                    ours.program.display()
                );
                self.give_up("handshake_failed", &detail, out);
            }
        }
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
            } else if matches!(self.loaded, Loaded::Asked(_) | Loaded::Starting(..)) {
                // The message still waits for the other answer, which won't come.
                self.give_up(reason, detail, out);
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
        self.tools.clear();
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
        let interrupting = |it: &Execution| it.interrupting;
        let interrupted = self.execution.as_ref().is_some_and(interrupting);
        let end = (
            "the end of an interrupted execution".into(),
            INTERRUPT_LIMIT_MS,
        );
        let mut owed = Vec::from_iter(interrupted.then_some(end));
        if self.broken.is_none() && matches!(self.loaded, Loaded::Asked(_)) {
            owed.push(("which settings it loaded".into(), SETTINGS_LIMIT_MS));
        }
        if self.broken.is_none() && matches!(self.loaded, Loaded::Starting(..)) {
            owed.push((
                "the start of the host's MCP server".into(),
                SERVERS_LIMIT_MS,
            ));
        }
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
            None if matches!(self.loaded, Loaded::Fine) => Readiness::Ready,
            None => Readiness::NotYet,
        }
    }

    fn on_message_waiting(&mut self, _id: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        self.loaded = match std::mem::replace(&mut self.loaded, Loaded::Fine) {
            Loaded::Unasked(request) => {
                out.write(control(INITIALIZE, initialize(&request)));
                Loaded::Asked(request)
            }
            asked => asked,
        };
        self.finish(out)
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
        if let Loaded::Starting(_, again) = &mut self.loaded
            && again.fired(now_ms)
        {
            out.write(control(SERVERS, json!({ "subtype": "mcp_status" })));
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
