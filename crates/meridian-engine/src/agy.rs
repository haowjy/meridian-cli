//! Antigravity's CLI, as `agy -p` with stream-json both ways.

pub(crate) mod policy;
pub(crate) mod rules;
mod transcript;

use crate::LaunchMode;
use crate::contract::{
    AcpProgram, AdapterStep, ChatClient, CliAdapter, Harness, HarnessCapabilities, HarnessKind,
    LaunchError, LaunchPlan, LaunchRequest, NewInstructions, Owed, Phase, Readiness, SessionMode,
    Surroundings, Usage, UserFiles, cancelled, failed, text, text_if_any,
};
use crate::events::HarnessEvent;
use crate::own_files::OwnFiles;
use crate::policy::{Approval, Call, HookRefusal, Policy};
use crate::transcript::Conversations;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const PROGRAM: &str = "agy";

/// How long it may take to open the conversation, and then to begin on a message.
const START_LIMIT_MS: u64 = 120_000;
/// How long it may take to exit after an interrupt or a failure.
const EXIT_LIMIT_MS: u64 = 30_000;

/// How long a call of the host's server may take. It may wait for other agents, and `agy`'s own limit is a few minutes.
const CALL_LIMIT_SECS: u64 = 24 * 60 * 60;

/// It has no count of what the cache wrote.
const USAGE: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
];

/// Steps that are known, and nothing the engine reports. `unknown` is its own name for some of its tools,
/// such as the question that it answers itself.
const IGNORED: &str = "step_update/system_message step_update/error_message step_update/checkpoint \
    step_update/unknown";

/// Below the person's home directory.
pub const PERSONS: &str = ".gemini";
/// In there, what they saved.
pub const SETTINGS: &str = "antigravity-cli/settings.json";

pub(crate) struct Agy;

impl Harness for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn store(&self, cli: Surroundings) -> Option<PathBuf> {
        Some(cli.home().join(PERSONS))
    }

    fn conversations(&self) -> Option<&'static Conversations> {
        Some(&transcript::CONVERSATIONS)
    }

    fn session_variable(&self) -> Option<&'static str> {
        // In a subagent's shell, `ANTIGRAVITY_CONVERSATION_ID` is the subagent's own.
        Some("ANTIGRAVITY_ROOT_CONVERSATION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: true,
            can_join_mid_execution: false,
            supports_permissions: false,
            // Its execution lasts until that work is done and answered, so none goes on after one.
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            needs_whole_session_id: false,
            late_results_follow_the_screen: false,
            chat_client: ChatClient::Starter,
            closing_check: false,
            default_cache_lifetime_secs: Some(1800),
            min_version: "1.6.5",
            new_instructions: NewInstructions::Taken,
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let prompt = request.system_prompt.as_deref();
        let prompt = prompt.filter(|it| !it.is_empty());
        if prompt.is_some() && request.own_dir.is_none() {
            return Err(LaunchError::SettingUnsupported {
                cli: self.name(),
                setting: "a system prompt without a directory of the conversation's own",
            });
        }
        let given = request.policy_hook.as_ref();
        let hooks = policy::hooks_file(&request.policy, given);
        let lacks_hook =
            policy::needs_hook(&request.policy) && (hooks.is_none() || request.own_dir.is_none());
        let lacks_settings =
            policy::needs_settings(&request.policy) && request.policy_settings.is_none();
        if lacks_hook || lacks_settings {
            let cli = self.name();
            return Err(LaunchError::PolicyNotHeld { cli });
        }
        let mut plan = LaunchPlan::new(self, request, PROGRAM, args(request), None)?;
        if let Some(directory) = &request.own_dir {
            // A conversation remembers the directory that it began with, so an old text would count again: all of it is replaced.
            let files = prompt.map(|it| rules::rules(it, directory));
            let rules = within(Path::new(".agents/rules"), files.unwrap_or_default());
            let files: Vec<_> = rules.chain(hooks).collect();
            if !files.is_empty() {
                // It takes the rules and the hooks of a directory that it is given, beside the person's and the project's.
                plan.args
                    .extend(["--add-dir".into(), directory.clone().into()]);
            }
            plan.own_files = Some(OwnFiles {
                directory: directory.clone(),
                files,
            });
        }
        plan.env.push(runner_marker());
        Ok(plan)
    }

    /// Only its ACP server can fork, and calls no model for it.
    fn fork_launch(&self, request: &LaunchRequest) -> Option<LaunchRequest> {
        if !matches!(request.mode, SessionMode::Fork(_)) {
            return None;
        }
        let mut server = request.clone();
        server.kind = HarnessKind::Acp;
        server.cli_path.get_or_insert_with(|| PROGRAM.into());
        server.acp = Some(AcpProgram {
            args: vec!["acp".into()],
            account_variable: None,
        });
        server.extra_env.push(runner_marker());
        // They are for the process that resumes the fork.
        server.model = None;
        server.policy = Policy::default();
        Some(server)
    }

    /// Its first turn read nothing from the cache each time that it was measured.
    fn forks_cold(&self, _model: Option<&str>) -> bool {
        true
    }

    fn holds(&self, _: Approval) -> bool {
        true
    }

    fn leaves_open(&self, policy: &Policy, _: LaunchMode) -> Vec<String> {
        policy::leaves_open(policy)
    }

    fn asked_hook(&self, payload: &Value) -> Option<Call> {
        const SHELL: &str = "run_command";
        let tool = text(payload, "/toolCall/name")?.to_owned();
        let command = text(payload, "/toolCall/args/CommandLine").filter(|_| tool == SHELL);
        (tool != SHELL || command.is_some()).then(|| Call {
            command: command.map(str::to_owned),
            tool,
        })
    }

    fn hook_refusal(&self, why: String) -> HookRefusal {
        HookRefusal::Print(policy::refusal(&why).to_string())
    }

    fn policy_settings(
        &self,
        request: &LaunchRequest,
        files: &UserFiles,
    ) -> Result<Option<Value>, String> {
        if !policy::needs_settings(&request.policy) {
            return Ok(None);
        }
        let saved = (files.read_at_home)(&PathBuf::from(PERSONS).join(SETTINGS))?;
        // `agy` ignores one that isn't JSON too.
        let saved = serde_json::from_str(&saved).unwrap_or_default();
        let mut settings = Map::new();
        policy::add_settings(&mut settings, &saved, &request.policy)?;
        if let Some(ours) = &request.own_dir {
            // It would be one of the agent's own folders, with the hook that holds it.
            let rule = format!("write_file({})", ours.display());
            policy::add_rule(&mut settings, &saved, "deny", rule)?;
        }
        Ok(Some(settings.into()))
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        Box::new(AgyAdapter::new(request))
    }
}

/// A plugin with this MCP server, since no flag or setting takes one: its files, by their names. `agy` calls the server by the names
/// of both.
pub(crate) fn plugin_files(name: &str, server: &str, command: &[&str]) -> [(PathBuf, String); 2] {
    let plugin = json!({ "name": name, "version": "1.0.0" });
    let about = json!({
        "command": command[0],
        "args": command[1..],
        "timeoutSeconds": CALL_LIMIT_SECS,
    });
    let servers = json!({ "mcpServers": { server: about } });
    [("plugin.json", plugin), ("mcp_config.json", servers)]
        .map(|(name, text)| (name.into(), text.to_string()))
}

/// What may be done in Meridian without asking: all that this server of this plugin has.
pub(crate) fn server_rule(plugin: &str, server: &str) -> String {
    format!("mcp({plugin}_{server}/*)")
}

/// A whole path stays as it is.
pub(crate) fn within(
    directory: &Path,
    files: impl IntoIterator<Item = (PathBuf, String)>,
) -> impl Iterator<Item = (PathBuf, String)> {
    let files = files.into_iter();
    files.map(move |(path, text)| (directory.join(path), text))
}

/// Else the Python Meridian's plugin, where a person has it, takes the conversation for one of theirs.
pub fn runner_marker() -> (OsString, OsString) {
    (policy::MARKER.into(), "1".into())
}

fn args(request: &LaunchRequest) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-p".into(), "".into()];
    // A shared server would write the conversation itself, and go on after this process. A slash command that
    // it refuses ends the process, so all of them go to the model as text.
    let fixed = "--input-format stream-json --output-format stream-json --no-server \
        --disable-slash-commands";
    args.extend(fixed.split_whitespace().map(OsString::from));
    let mut flag = |name: &str, value: &str| args.extend([name.into(), value.into()]);
    // A fork is made by `fork_launch`'s process, which gets none of these.
    if let SessionMode::Resume(id) = &request.mode {
        flag("--conversation", id);
    }
    if let Some(model) = &request.model {
        flag("--model", model);
    }
    if let Some(settings) = request.policy_settings.as_ref() {
        flag("--settings", &settings.to_string());
    }
    args.extend(
        policy::args(&request.policy)
            .into_iter()
            .map(OsString::from),
    );
    args
}

struct AgyAdapter {
    mode: SessionMode,
    approval: Approval,
    link: Link,
    native_id: Option<String>,
    /// Written, and no execution carries it yet.
    sending: Option<String>,
    execution: Option<Execution>,
    /// How many of its `denied_actions` are known: each result repeats those of the whole process.
    denied: usize,
    phase: Phase,
    owed: Owed,
}

enum Link {
    /// It hasn't said which conversation it opened. A message may wait for that.
    Starting {
        awaited: bool,
    },
    Ready,
    /// It was interrupted or it failed, so it exits. A message written now would be lost.
    Ending,
    /// Why this process can't be used any more.
    Broken(String),
}

#[derive(Default)]
struct Execution {
    interrupted: bool,
    /// The name at the start of each tool and whether it ended.
    tools: BTreeMap<u64, (String, bool)>,
    /// The last tool, while the model has said nothing after it.
    unanswered_tool: Option<String>,
    /// A step of it said that it was refused.
    is_refused: bool,
}

impl AgyAdapter {
    fn new(request: &LaunchRequest) -> Self {
        Self {
            mode: request.mode.clone(),
            approval: request.policy.approval,
            link: Link::Starting { awaited: false },
            native_id: None,
            sending: None,
            execution: None,
            denied: 0,
            phase: Phase::default(),
            owed: Owed::default(),
        }
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        let kind = text(line, "/event").unwrap_or("untyped");
        let body = &line[kind];
        let named = text(body, "/conversation_id");
        if self.native_id.is_some() && named.is_some() && named != self.native_id.as_deref() {
            return out.report(&format!("{kind}/another_conversation"), line);
        }
        match kind {
            "init" => self.on_init(line, out),
            "step_update" => self.on_step(body, line, out),
            "result" => self.on_result(body, line, out),
            // None is known, nor how one would be answered. It would wait forever.
            _ if kind.ends_with("_request") => {
                out.report(kind, line);
                let detail = format!("it asks for an answer to {kind}");
                self.give_up("protocol_changed", &detail, out);
            }
            _ => out.report(kind, line),
        }
    }

    fn on_init(&mut self, line: &Value, out: &mut AdapterStep) {
        let Some(id) = text(line, "/conversation_id").filter(|id| !id.is_empty()) else {
            return self.give_up("protocol_changed", "init without conversation_id", out);
        };
        if let Some(opened) = &self.native_id {
            if opened != id {
                let detail = format!("it went on in another conversation, {id}");
                self.give_up("conversation_moved", &detail, out);
            }
            return;
        }
        if let Some(why) = self.mode.rejects(id) {
            return self.give_up(self.mode.failure(), why, out);
        }
        self.native_id = Some(id.into());
        self.link = Link::Ready;
        // One without a message can be resumed too.
        let native_id = id.into();
        out.events.push(HarnessEvent::NativeBound { native_id });
    }

    fn on_step(&mut self, step: &Value, line: &Value, out: &mut AdapterStep) {
        let (Some(kind), Some(state)) = (text(step, "/step_type"), text(step, "/state")) else {
            return self.give_up("protocol_changed", "a step without its type or state", out);
        };
        if kind == "user_input" {
            return self.on_user_input(line, out);
        }
        let named = format!("step_update/{kind}");
        let Some(execution) = &mut self.execution else {
            return out.report_unless(IGNORED, &named, line);
        };
        let running = state == "ACTIVE";
        match kind {
            "agent_response" => {
                execution.unanswered_tool = None;
                out.stream(text(step, "/text_delta"), false);
            }
            "tool" | "subagent" => {
                let Some(index) = step["step_index"].as_u64() else {
                    return out.report(&named, line);
                };
                let name = text(step, "/tool_name")
                    .or_else(|| text(step, "/tool_info/name"))
                    .unwrap_or(kind)
                    .to_owned();
                execution.unanswered_tool = Some(name.clone());
                let (name, ended) = execution.tools.entry(index).or_insert_with(|| {
                    out.events.push(HarnessEvent::ToolStart {
                        id: index.to_string(),
                        name: name.clone(),
                        subagent: None,
                        input: step
                            .pointer("/tool_info/parameters")
                            .or_else(|| step.get("subagent_info"))
                            .cloned(),
                    });
                    (name, false)
                });
                if !running && !std::mem::replace(ended, true) {
                    if let Some(refused) = refusal(index, name, &step["tool_info"], self.approval) {
                        execution.is_refused = true;
                        out.events.push(refused);
                    }
                    let result = step
                        .pointer("/tool_info/error")
                        .filter(|it| !it.is_null())
                        .or_else(|| step.pointer("/tool_info/output"))
                        .or_else(|| step.get("subagent_info"));
                    let exit = result
                        .and_then(Value::as_str)
                        .and_then(|it| it.strip_prefix("Command exited with code "))
                        .and_then(|it| it.split_once('.'))
                        .and_then(|(code, _)| code.parse::<i64>().ok());
                    out.events.push(HarnessEvent::ToolEnd {
                        id: index.to_string(),
                        name: name.clone(),
                        is_error: state != "DONE" || exit.is_some_and(|code| code != 0),
                        subagent: None,
                        result: result.cloned(),
                    });
                }
            }
            _ => out.report_unless(IGNORED, &named, line),
        }
        // One model call's. A result has the whole conversation's instead.
        if !running {
            let mut usage = Usage::default();
            usage.update(&step["usage"], USAGE);
            out.respond(usage);
        }
    }

    /// An execution starts. The step doesn't say with which message, but only one was written.
    fn on_user_input(&mut self, line: &Value, out: &mut AdapterStep) {
        let Some(id) = self.sending.take() else {
            return out.report("step_update/user_input", line);
        };
        self.link = Link::Ready;
        self.execution = Some(Execution::default());
        let message_ids = vec![id];
        let saved = message_ids.clone();
        out.events
            .push(HarnessEvent::ExecutionStarted { message_ids });
        out.saved(saved);
    }

    fn on_result(&mut self, result: &Value, line: &Value, out: &mut AdapterStep) {
        if matches!(self.link, Link::Starting { .. }) {
            let detail = text(result, "/error").unwrap_or("it ended before it opened one");
            return self.give_up(self.mode.failure(), detail, out);
        }
        match self.execution.take() {
            Some(execution) => {
                let ending = outcome(result, &execution, self.denied);
                if let HarnessEvent::ExecutionError { reason, detail, .. } = &ending
                    && reason == DENIED
                    && !execution.is_refused
                {
                    out.events.push(HarnessEvent::PermissionRefused {
                        tool: detail.clone().unwrap_or_else(|| "a tool".into()),
                        detail: Value::Null,
                        summary: None,
                        why: not_allowed(self.approval).into(),
                        tool_id: None,
                    });
                }
                out.events.push(ending);
            }
            // After a line that it can't read, a second result follows the running execution's.
            None => out.report("result/no_execution", line),
        }
        self.denied = denied_actions(result).len();
        // It exits after every other.
        if result["status"] != "SUCCESS" {
            self.link = Link::Ending;
        }
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        let broken = format!("{reason}: {detail}");
        if self.execution.take().is_some() {
            out.events
                .push(failed(reason, Some(format!("Antigravity: {detail}"))));
        }
        if let Some(id) = self.sending.take() {
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
        self.link = Link::Broken(broken);
        out.request_signal_interrupt = true;
    }

    fn owes(&self) -> Vec<(String, u64)> {
        let mut owed = Vec::new();
        match self.link {
            Link::Starting { awaited: true } => {
                let opened = "word of which conversation it opened";
                owed.push((opened.into(), START_LIMIT_MS));
            }
            Link::Ending => {
                let exit = "its exit after an interrupt or a failure";
                owed.push((exit.into(), EXIT_LIMIT_MS));
            }
            _ => {}
        }
        if let Some(id) = &self.sending {
            owed.push((format!("the execution of message {id}"), START_LIMIT_MS));
        }
        owed
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        self.owed.update(self.owes());
        self.phase.update(self.execution.is_some(), false, &mut out);
        out
    }
}

impl CliAdapter for AgyAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        Agy.capabilities()
    }

    fn readiness(&self) -> Readiness {
        match &self.link {
            Link::Ready => Readiness::Ready,
            Link::Starting { .. } | Link::Ending => Readiness::NotYet,
            Link::Broken(reason) => Readiness::Never(reason.clone()),
        }
    }

    fn on_message_waiting(&mut self, _: &str) -> AdapterStep {
        if let Link::Starting { awaited } = &mut self.link {
            *awaited = true;
        }
        self.finish(AdapterStep::default())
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

    fn on_send_message(&mut self, id: &str, text: &str, _join_active: bool) -> AdapterStep {
        let mut out = AdapterStep::default();
        let message = json!({ "role": "user", "content": text });
        out.write(json!({ "event": "user", "message": message }));
        self.sending = Some(id.into());
        self.finish(out)
    }

    fn on_answer_permission(&mut self, _: &str, _: bool, _: Option<&str>) -> AdapterStep {
        AdapterStep::default()
    }

    /// It has no message for this. The signal ends the process too.
    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(execution) = &mut self.execution {
            execution.interrupted = true;
            self.link = Link::Ending;
            out.request_signal_interrupt = true;
        }
        self.finish(out)
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(owed) = self.owed.overdue(now_ms) {
            let detail = format!("{owed} never came");
            self.give_up("protocol_changed", &detail, &mut out);
        }
        self.finish(out)
    }

    fn on_process_exit(&mut self, _: Option<i32>, _: Option<i32>) -> AdapterStep {
        let mut out = AdapterStep::default();
        // On Windows an interrupt ends it at once, without a result.
        if self.execution.take_if(|it| it.interrupted).is_some() {
            out.events.push(cancelled());
        }
        out
    }
}

const NOT_ALLOWED: &str = "Antigravity's settings don't allow it, and it asks nobody";
const MODEL_REFUSED: &str = "Antigravity's model refused it, and it asks nobody";

fn not_allowed(approval: Approval) -> &'static str {
    match approval {
        Approval::Auto => MODEL_REFUSED,
        Approval::Open | Approval::Confirm => NOT_ALLOWED,
    }
}

/// Of a tool that didn't run. Only its error's text tells a refusal from another error: after one by a rule the execution
/// goes on, and the result has no `denied_actions`.
fn refusal(index: u64, tool: &str, info: &Value, approval: Approval) -> Option<HarnessEvent> {
    let error = text(info, "/error/message")?;
    if !error.starts_with("permission check failed") {
        return None;
    }
    let mut named = ["CommandLine", "TargetFile", "AbsolutePath", "Url"].iter();
    let what = named.find_map(|it| info["parameters"][it].as_str());
    let why = match error.contains("deny rule") {
        true => "a deny rule in Antigravity's settings",
        false => not_allowed(approval),
    };
    Some(HarnessEvent::PermissionRefused {
        tool: tool.into(),
        detail: json!(what),
        summary: what.map(str::to_owned),
        why: why.into(),
        tool_id: Some(index.to_string()),
    })
}

/// It ends the execution.
const DENIED: &str = "permission_denied";

fn denied_actions(result: &Value) -> &[Value] {
    let denied = result["denied_actions"].as_array();
    denied.map_or(&[], Vec::as_slice)
}

/// How a result ends its execution. Only what is known to mean success does.
fn outcome(result: &Value, execution: &Execution, denied_before: usize) -> HarnessEvent {
    let changed = |what: &str| {
        let detail = format!("Antigravity: a result {what}");
        failed("protocol_changed", Some(detail))
    };
    let denied = &result["denied_actions"];
    let Ok(reason) = text_if_any(result, "finished_reason") else {
        return changed("with an unreadable finished_reason");
    };
    if !(denied.is_null() || denied.is_array()) {
        return changed("with unreadable denied_actions");
    }
    let status = text(result, "/status");
    if reason == Some("interrupted") || (execution.interrupted && status == Some("ERROR")) {
        return cancelled();
    }
    match (status, reason) {
        (Some("SUCCESS"), None) => {}
        // Such as `print_timeout`, which cuts the reply off.
        (Some("SUCCESS"), Some(reason)) => return failed(reason, None),
        (Some("ERROR"), _) => {
            let error = text(result, "/error").unwrap_or_default();
            let is_quota = error.to_ascii_lowercase().contains("quota reached");
            let reason = match is_quota {
                true => "out_of_quota",
                false => reason.unwrap_or("error"),
            };
            return failed(reason, Some(error.into()));
        }
        (Some(status), _) => return changed(&format!("with the unknown status {status}")),
        (None, _) => return changed("without a status"),
    }
    // A denied tool ends the execution. The list names each kind of action once and keeps it, so a second
    // denial shows only in that the model never answered the tool.
    let denied = denied_actions(result);
    let new = denied.get(denied_before..).unwrap_or_default();
    let unanswered = execution.unanswered_tool.as_deref();
    if !new.is_empty() || (!denied.is_empty() && unanswered.is_some()) {
        let action = new.first().and_then(|it| text(it, "/display_name"));
        let what = unanswered.or(action).map(str::to_owned);
        return failed(DENIED, what);
    }
    match text(result, "/response") {
        Some(answer) => HarnessEvent::ExecutionCompleted {
            text: answer.into(),
        },
        None => changed("without its text"),
    }
}
