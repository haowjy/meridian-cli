//! Antigravity's CLI, as `agy -p` with stream-json both ways.

use crate::contract::{
    AdapterStep, Harness, HarnessCapabilities, LaunchError, LaunchPlan, LaunchRequest, Phase,
    Preamble, SessionMode, StdioAdapter, Timer, Usage, failed, text,
};
use crate::events::HarnessEvent;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::ffi::OsString;

/// How long it may take to open the conversation, and then to begin on a message.
const START_LIMIT_MS: u64 = 120_000;
/// How long it may take to exit after an interrupt or a failure.
const EXIT_LIMIT_MS: u64 = 30_000;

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

pub(crate) struct Agy;

impl Harness for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn session_variable(&self) -> Option<&'static str> {
        // In a subagent's shell, `ANTIGRAVITY_CONVERSATION_ID` is the subagent's own.
        Some("ANTIGRAVITY_ROOT_CONVERSATION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            can_resume: true,
            // Only its ACP server can.
            can_fork: false,
            can_join_mid_execution: false,
            can_interrupt: true,
            supports_permissions: false,
            // Its execution lasts until that work is done and answered, so none goes on after one.
            reports_background: true,
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            late_results_follow_the_screen: false,
            tui_has_server: false,
            closing_check: false,
            default_cache_lifetime_secs: None,
            min_version: "1.6.4",
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let mut plan = LaunchPlan::new(self, request, "agy", args(request), None)?;
        // Else the Python Meridian's plugin, where a person has it, takes the conversation for one of theirs.
        plan.env.push(("_MERIDIAN_AGY_RUNNER".into(), "1".into()));
        Ok(plan)
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn StdioAdapter> {
        Box::new(AgyAdapter::new(request))
    }
}

fn args(request: &LaunchRequest) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-p".into(), "".into()];
    // A shared server would write the conversation itself, and go on after this process. A slash command that
    // it refuses ends the process, so all of them go to the model as text.
    let fixed = "--input-format stream-json --output-format stream-json --no-server \
        --disable-slash-commands";
    args.extend(fixed.split_whitespace().map(OsString::from));
    let mut flag = |name: &str, value: &str| args.extend([name.into(), value.into()]);
    // A fork is refused in `LaunchPlan::new`.
    if let SessionMode::Resume(id) = &request.mode {
        flag("--conversation", id);
    }
    if let Some(model) = &request.model {
        flag("--model", model);
    }
    if let Some(effort) = &request.effort {
        flag("--effort", effort);
    }
    if request.lockdown {
        // Of its modes, only this one holds against the user's own allow rules. It denies without asking.
        flag("--settings", r#"{"toolPermission":"strict"}"#);
    }
    args
}

struct AgyAdapter {
    mode: SessionMode,
    preamble: Preamble,
    link: Link,
    native_id: Option<String>,
    is_bound: bool,
    sending: Option<Sending>,
    execution: Option<Execution>,
    /// How many of its `denied_actions` are known: each result repeats those of the whole process.
    denied: usize,
    phase: Phase,
    /// Runs while it owes its first line, the start of a message's execution or its exit.
    timer: Timer,
}

enum Link {
    /// It hasn't said which conversation it opened.
    Starting,
    Ready,
    /// It was interrupted or it failed, so it exits. A message written now would be lost.
    Ending,
    /// Why this process can't be used any more.
    Broken(String),
}

/// The one message no execution carries yet.
enum Sending {
    Held { id: String, text: String },
    Written(String),
}

#[derive(Default)]
struct Execution {
    interrupted: bool,
    /// The steps of the tools that run.
    tools: BTreeSet<String>,
    /// The last tool, while the model has said nothing after it.
    unanswered_tool: Option<String>,
}

impl AgyAdapter {
    fn new(request: &LaunchRequest) -> Self {
        Self {
            mode: request.mode.clone(),
            preamble: Preamble::new(request),
            link: Link::Starting,
            native_id: None,
            is_bound: false,
            sending: None,
            execution: None,
            denied: 0,
            phase: Phase::default(),
            timer: Timer::Off,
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
        self.timer = Timer::Off;
        if let Some(Sending::Held { id, text }) = self.sending.take() {
            self.write(id, &text, out);
        }
    }

    fn write(&mut self, id: String, text: &str, out: &mut AdapterStep) {
        let content = self.preamble.before(text);
        let message = json!({ "role": "user", "content": content });
        out.write(json!({ "event": "user", "message": message }));
        self.sending = Some(Sending::Written(id));
        self.timer = Timer::Armed(START_LIMIT_MS);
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
                let id = step["step_index"].to_string();
                let name = text(step, "/tool_name").unwrap_or(kind).to_owned();
                execution.unanswered_tool = Some(name.clone());
                let is_new = match running {
                    true => execution.tools.insert(id.clone()),
                    false => !execution.tools.remove(&id),
                };
                if is_new {
                    let (id, name) = (id.clone(), name.clone());
                    out.events.push(HarnessEvent::ToolStart { id, name });
                }
                if !running {
                    let is_error = state != "DONE";
                    out.events
                        .push(HarnessEvent::ToolEnd { id, name, is_error });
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
        let Some(Sending::Written(id)) = self
            .sending
            .take_if(|sending| matches!(sending, Sending::Written(_)))
        else {
            return out.report("step_update/user_input", line);
        };
        self.link = Link::Ready;
        self.timer = Timer::Off;
        self.preamble.arrived();
        self.execution = Some(Execution::default());
        let message_ids = vec![id];
        out.events
            .push(HarnessEvent::ExecutionStarted { message_ids });
        // Not when it opened: a conversation without a message can be resumed, and would then never get the
        // system prompt.
        if !std::mem::replace(&mut self.is_bound, true) {
            let native_id = self.native_id.clone();
            let bound = native_id.map(|native_id| HarnessEvent::NativeBound { native_id });
            out.events.extend(bound);
        }
    }

    fn on_result(&mut self, result: &Value, line: &Value, out: &mut AdapterStep) {
        if matches!(self.link, Link::Starting) {
            let detail = text(result, "/error").unwrap_or("it ended before it opened one");
            return self.give_up(self.mode.failure(), detail, out);
        }
        match self.execution.take() {
            Some(execution) => out.events.push(outcome(result, &execution, self.denied)),
            // After a line that it can't read, a second result follows the running execution's.
            None => out.report("result/no_execution", line),
        }
        self.denied = denied_actions(result).len();
        // It exits after every other.
        if result["status"] != "SUCCESS" {
            self.leave();
        }
    }

    fn leave(&mut self) {
        self.link = Link::Ending;
        self.timer = Timer::Armed(EXIT_LIMIT_MS);
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        let broken = format!("{reason}: {detail}");
        if self.execution.take().is_some() {
            out.events
                .push(failed(reason, Some(format!("Antigravity: {detail}"))));
        }
        match self.sending.take() {
            Some(Sending::Held { id, .. }) => {
                let reason = broken.clone();
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            }
            Some(Sending::Written(id)) => out.events.push(HarnessEvent::MessageUnknown { id }),
            None => {}
        }
        self.link = Link::Broken(broken);
        self.timer = Timer::Off;
        out.request_signal_interrupt = true;
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        self.phase.update(self.execution.is_some(), false, &mut out);
        out
    }
}

impl StdioAdapter for AgyAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        Agy.capabilities()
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
        let (id, text) = (id.to_owned(), text.to_owned());
        match &self.link {
            Link::Broken(reason) => {
                let reason = reason.clone();
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            }
            Link::Ready => self.write(id, &text, &mut out),
            Link::Starting => {
                self.sending = Some(Sending::Held { id, text });
                self.timer = Timer::Armed(START_LIMIT_MS);
            }
            Link::Ending => self.sending = Some(Sending::Held { id, text }),
        }
        out
    }

    fn on_answer_permission(&mut self, _: &str, _: bool, _: Option<&str>) -> AdapterStep {
        AdapterStep::default()
    }

    /// It has no message for this. The signal ends the process too.
    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(execution) = &mut self.execution {
            execution.interrupted = true;
            self.leave();
            out.request_signal_interrupt = true;
        }
        out
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if self.timer.fired(now_ms) {
            let detail = match self.link {
                Link::Starting => "it never said which conversation it opened",
                Link::Ending => "it didn't exit after an interrupt or a failure",
                _ => "it never began on a message",
            };
            self.give_up("protocol_changed", detail, &mut out);
        }
        self.finish(out)
    }

    fn on_process_exit(&mut self, _: Option<i32>, _: Option<i32>) -> AdapterStep {
        let mut out = AdapterStep::default();
        // On Windows an interrupt ends it at once, without a result.
        if self.execution.take_if(|it| it.interrupted).is_some() {
            out.events.push(cancelled());
        }
        if let Some(Sending::Held { id, .. }) = self.sending.take() {
            out.events.push(HarnessEvent::MessageRefused { id });
        }
        out
    }
}

fn denied_actions(result: &Value) -> &[Value] {
    let denied = result["denied_actions"].as_array();
    denied.map_or(&[], Vec::as_slice)
}

/// The core fills in both.
fn cancelled() -> HarnessEvent {
    HarnessEvent::ExecutionCancelled {
        interrupt_id: None,
        text: String::new(),
    }
}

/// How a result ends its execution. Only what is known to mean success does.
fn outcome(result: &Value, execution: &Execution, denied_before: usize) -> HarnessEvent {
    let changed = |what: &str| {
        let detail = format!("Antigravity: a result {what}");
        failed("protocol_changed", Some(detail))
    };
    let reason = text(result, "/finished_reason");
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
        return failed("permission_denied", what);
    }
    match text(result, "/response") {
        Some(answer) => HarnessEvent::ExecutionCompleted {
            text: answer.into(),
        },
        None => changed("without its text"),
    }
}
