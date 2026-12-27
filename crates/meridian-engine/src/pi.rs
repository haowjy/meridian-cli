//! Pi, as `pi --mode rpc`: commands one way, their responses and the session's events the other.

use crate::contract::{
    AdapterStep, Harness, HarnessCapabilities, LaunchError, LaunchPlan, LaunchRequest, Phase,
    SessionMode, StdioAdapter, Timer, Usage, failed, text,
};
use crate::events::HarnessEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// How long Pi may take over a command. Opening a long conversation takes seconds.
const REPLY_LIMIT_MS: u64 = 120_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;
/// Pi may compact a conversation before it takes a message, which is a model call over all of it.
const COMPACTION_LIMIT_MS: u64 = 600_000;

/// Our own commands' IDs. A message's command carries the message's ID.
const STATE: &str = "engine:state";
const COMMANDS: &str = "engine:commands";
const CLEAR: &str = "engine:clear";
const ABORT: &str = "engine:abort";

const USAGE: [&str; 4] = ["input", "output", "cacheRead", "cacheWrite"];

/// Pi takes any other for its default, with no more than a warning.
const EFFORTS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Known, and nothing the engine reports.
const IGNORED: &str = "agent_start agent_end turn_start turn_end tool_execution_update queue_update \
    auto_retry_start auto_retry_end entry_appended session_info_changed thinking_level_changed \
    summarization_retry_scheduled summarization_retry_attempt_start summarization_retry_finished";
const IGNORED_UPDATES: &str = "start text_start text_end thinking_start thinking_end toolcall_start \
    toolcall_delta toolcall_end done error";

/// What an extension shows, and waits for no answer to.
const NOTICES: &str = "notify setStatus setWidget setTitle set_editor_text";

/// Pi passes on what the provider wrote and has no code of its own, so these words decide.
const QUOTA: [&str; 11] = [
    "insufficient_quota",
    "usage_limit_reached",
    "usage_limit_exceeded",
    "gousagelimiterror",
    "freeusagelimiterror",
    "quota exceeded",
    "usage limit reached",
    "hit your chatgpt usage limit",
    "credit balance is too low",
    "insufficient balance",
    "run out of credits",
];

pub(crate) struct Pi;

impl Harness for Pi {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn session_variable(&self) -> Option<&'static str> {
        Some("PI_SESSION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            can_resume: true,
            can_fork: true,
            can_join_mid_execution: true,
            can_interrupt: true,
            // Only an extension asks: Pi has none of its own.
            supports_permissions: true,
            // A command that it left running may go on.
            reports_background: false,
            takes_skills: true,
            takes_extensions: true,
            needs_program: false,
            late_results_follow_the_screen: false,
            tui_has_server: false,
            closing_check: false,
            default_cache_lifetime_secs: None,
            min_version: "1.11.0",
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let effort = request.effort.as_deref();
        for (setting, refused) in [
            (
                "an effort other than off, minimal, low, medium, high, xhigh or max",
                effort.is_some_and(|it| !EFFORTS.contains(&it)),
            ),
            // Pi sends the path itself to the model when it can't read the file.
            (
                "a system prompt file that wasn't read before the launch",
                request.system_prompt_file.is_some() && request.system_prompt.is_none(),
            ),
            (
                "a lockdown without an extension that asks",
                request.lockdown && request.extensions.is_empty(),
            ),
        ] {
            if refused {
                let cli = self.name();
                return Err(LaunchError::SettingUnsupported { cli, setting });
            }
        }
        LaunchPlan::new(
            self,
            request,
            "pi",
            args(request),
            Some("PI_CODING_AGENT_DIR"),
        )
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn StdioAdapter> {
        Box::new(PiAdapter::new(request))
    }
}

fn args(request: &LaunchRequest) -> Vec<OsString> {
    // An extension can start an execution of its own at any time. Without those the user set up, an
    // execution's end proves that Pi is done.
    let mut args: Vec<OsString> = ["--mode", "rpc", "--no-extensions"].map(Into::into).into();
    if !request.skills.is_empty() {
        // Of two skills with one name Pi drops the later in silence, and the user's come first.
        args.push("--no-skills".into());
    }
    let mut flag = |name: &str, value: OsString| args.extend([name.into(), value]);
    match &request.mode {
        SessionMode::Fresh => {}
        // Never a path: Pi begins a new session where there is no file. Never `--session-id` either.
        SessionMode::Resume(id) => flag("--session", id.into()),
        SessionMode::Fork(id) => flag("--fork", id.into()),
    }
    if let Some(model) = &request.model {
        flag("--model", model.into());
    }
    if let Some(effort) = &request.effort {
        flag("--thinking", effort.into());
    }
    // Pi doesn't save it, so a resume and a fork need it again.
    match (&request.system_prompt_file, &request.system_prompt) {
        (Some(file), _) => flag("--append-system-prompt", file.into()),
        (None, Some(prompt)) => flag("--append-system-prompt", prompt.into()),
        (None, None) => {}
    }
    for skill in &request.skills {
        flag("--skill", skill.into());
    }
    for extension in &request.extensions {
        flag("--extension", extension.into());
    }
    args
}

struct PiAdapter {
    mode: SessionMode,
    /// With their paths as Pi says them.
    skills: Vec<PathBuf>,
    link: Link,
    sending: Option<Sending>,
    execution: Option<Execution>,
    stop: Stop,
    questions: BTreeMap<String, Question>,
    phase: Phase,
    compacting: bool,
    /// Runs while Pi owes something.
    timer: Timer,
}

enum Link {
    /// The first message opens it.
    New,
    Opening,
    Ready,
    /// Why this process can't be used any more.
    Broken(String),
}

/// The one message no execution carries yet.
struct Sending {
    id: String,
    text: String,
    state: SendingState,
}

#[derive(Clone, Copy, PartialEq)]
enum SendingState {
    /// Not written: the conversation isn't open, or an interrupt isn't over.
    Held,
    Written,
    /// Pi begins an execution with it.
    Accepted,
    /// Pi keeps it for the next model call of the running execution.
    Queued,
}

/// An interrupt on its way.
#[derive(Clone, Copy, PartialEq)]
enum Stop {
    No,
    /// It waits for the reply to a message: Pi would clear its queue before the message is in it.
    Wanted,
    Written,
}

#[derive(Default)]
struct Execution {
    /// The last assistant message.
    last: Value,
}

struct Question {
    method: String,
    options: Value,
    /// Pi stops waiting then, and doesn't say so.
    expiry: Timer,
}

impl PiAdapter {
    fn new(request: &LaunchRequest) -> Self {
        let skills = request.skills.iter().map(|it| whole(&request.cwd, it));
        Self {
            mode: request.mode.clone(),
            skills: skills.collect(),
            link: Link::New,
            sending: None,
            execution: None,
            stop: Stop::No,
            questions: BTreeMap::new(),
            phase: Phase::default(),
            compacting: false,
            timer: Timer::Off,
        }
    }

    fn call(&mut self, id: &str, command: &str, out: &mut AdapterStep) {
        out.write(json!({ "id": id, "type": command }));
        self.timer = Timer::Off;
    }

    fn on_line(&mut self, line: &Value, out: &mut AdapterStep) {
        match text(line, "/type").unwrap_or("untyped") {
            "response" => self.on_response(line, out),
            "extension_ui_request" => self.on_question(line, out),
            "message_start" => self.on_message_start(line, out),
            "message_update" => self.on_message_update(line, out),
            "message_end" => {
                if let Some(execution) = &mut self.execution
                    && text(line, "/message/role") == Some("assistant")
                {
                    execution.last = line["message"].clone();
                    self.count(&line["message"]["usage"], out);
                }
            }
            "tool_execution_start" => {
                let (id, name) = tool(line);
                out.events.push(HarnessEvent::ToolStart { id, name });
            }
            "tool_execution_end" => {
                let (id, name) = tool(line);
                let is_error = line["isError"] == true;
                out.events
                    .push(HarnessEvent::ToolEnd { id, name, is_error });
            }
            "compaction_start" => self.compact(true),
            "compaction_end" => {
                self.compact(false);
                self.count(&line["result"]["usage"], out);
            }
            "agent_settled" => self.on_settled(line, out),
            kind => out.report_unless(IGNORED, kind, line),
        }
    }

    fn compact(&mut self, runs: bool) {
        self.compacting = runs;
        self.phase.compacting = runs;
        self.timer = Timer::Off;
    }

    /// One model call's.
    fn count(&mut self, counts: &Value, out: &mut AdapterStep) {
        if self.execution.is_some() {
            let mut usage = Usage::default();
            usage.update(counts, USAGE);
            out.respond(usage);
        }
    }

    fn on_response(&mut self, line: &Value, out: &mut AdapterStep) {
        let Some(id) = text(line, "/id") else {
            // Pi couldn't read a line of ours, and doesn't say which.
            return out.report("response", line);
        };
        let Some(success) = line["success"].as_bool() else {
            return self.give_up("protocol_changed", "a response without success", out);
        };
        let error = (!success).then(|| text(line, "/error").unwrap_or("unnamed error"));
        match (id, error) {
            (STATE | COMMANDS, Some(error)) => self.give_up("handshake_failed", error, out),
            (CLEAR | ABORT, Some(error)) => self.give_up("protocol_changed", error, out),
            (STATE, None) => self.on_state(&line["data"], out),
            (COMMANDS, None) => self.on_commands(&line["data"], out),
            (CLEAR, None) => self.on_cleared(&line["data"], out),
            (ABORT, None) => {
                self.stop = Stop::No;
                self.release(out);
            }
            _ => self.on_message_response(id, error, line, out),
        }
    }

    fn on_state(&mut self, state: &Value, out: &mut AdapterStep) {
        let Some(id) = text(state, "/sessionId") else {
            return self.give_up("protocol_changed", "get_state without a session's ID", out);
        };
        if let Some(why) = self.mode.rejects(id) {
            return self.give_up(self.mode.failure(), why, out);
        }
        let native_id = id.into();
        out.events.push(HarnessEvent::NativeBound { native_id });
        if self.skills.is_empty() {
            self.link = Link::Ready;
            self.release(out);
        } else {
            self.call(COMMANDS, "get_commands", out);
        }
    }

    /// Pi says nothing of a skill that it couldn't load, but lists those that it did.
    fn on_commands(&mut self, data: &Value, out: &mut AdapterStep) {
        let Some(commands) = data["commands"].as_array() else {
            return self.give_up("protocol_changed", "get_commands without commands", out);
        };
        let skills = commands.iter().filter(|it| it["source"] == "skill");
        let loaded: Vec<_> = skills
            .filter_map(|it| text(it, "/sourceInfo/path"))
            .map(Path::new)
            .collect();
        let missing = |asked: &&PathBuf| !loaded.iter().any(|it| it.starts_with(asked));
        if let Some(skill) = self.skills.iter().find(missing) {
            let why = format!("it didn't load the skill {}", skill.display());
            return self.give_up("handshake_failed", &why, out);
        }
        self.link = Link::Ready;
        self.release(out);
    }

    /// Write the message that was held back.
    fn release(&mut self, out: &mut AdapterStep) {
        let ready = matches!(self.link, Link::Ready) && self.stop == Stop::No;
        if let Some(sending) = &mut self.sending
            && sending.state == SendingState::Held
            && ready
        {
            sending.state = SendingState::Written;
            // Right for an idle Pi too, which then begins an execution with it. The commands `steer` and
            // `follow_up` would leave it lying there.
            out.write(json!({
                "id": sending.id,
                "type": "prompt",
                "message": sending.text,
                "streamingBehavior": "steer",
            }));
            self.timer = Timer::Off;
        }
    }

    fn on_message_response(
        &mut self,
        id: &str,
        error: Option<&str>,
        line: &Value,
        out: &mut AdapterStep,
    ) {
        let written = |it: &&mut Sending| it.id == id && it.state == SendingState::Written;
        let Some(sending) = self.sending.as_mut().filter(written) else {
            return;
        };
        // Pi refuses a message only before it takes it.
        let refusal = match (error, text(line, "/data/disposition")) {
            // What follows names files of the user's.
            (Some(error), _) => Some(error.lines().next().unwrap_or_default()),
            (None, Some("started")) => {
                sending.state = SendingState::Accepted;
                None
            }
            (None, Some("queued")) => {
                sending.state = SendingState::Queued;
                None
            }
            (None, Some("handled")) => Some("an extension took it, and no execution follows"),
            (None, _) => {
                return self.give_up("protocol_changed", "an unknown disposition", out);
            }
        };
        if let Some(refusal) = refusal {
            self.sending = None;
            let (id, reason) = (id.into(), without_names(refusal));
            out.events.push(HarnessEvent::MessageFailed { id, reason });
        }
        if self.stop == Stop::Wanted {
            self.write_stop(out);
        }
    }

    fn on_cleared(&mut self, data: &Value, out: &mut AdapterStep) {
        let Some(sending) = self.sending.take_if(|it| it.state == SendingState::Queued) else {
            return;
        };
        let queues = ["steering", "followUp"].map(|queue| data[queue].as_array());
        let mut texts = queues.into_iter().flatten().flatten();
        let id = sending.id.clone();
        if texts.any(|it| *it == *sending.text) {
            // It was taken out again, so nothing read it.
            out.events.push(HarnessEvent::MessageRefused { id });
        } else if self.execution.is_none() {
            out.events.push(HarnessEvent::MessageUnknown { id });
        } else {
            // It has just left the queue, or an extension changed its text. What follows tells.
            self.sending = Some(sending);
        }
    }

    /// Pi names no message in its events, but it holds one of ours at most. The text alone doesn't tell: a
    /// skill's command comes back as what it stands for.
    fn on_message_start(&mut self, line: &Value, out: &mut AdapterStep) {
        let message = &line["message"];
        let Some(role) = text(message, "/role") else {
            return self.give_up("protocol_changed", "message_start without a role", out);
        };
        // The system prompt comes ahead of the message that a conversation begins with.
        if role == "system" {
            return;
        }
        let carried = self.sending.take_if(|sending| {
            role == "user"
                && match sending.state {
                    SendingState::Held => false,
                    SendingState::Written => blocks(message) == Some(sending.text.clone()),
                    SendingState::Accepted | SendingState::Queued => true,
                }
        });
        let message_ids: Vec<_> = carried.into_iter().map(|it| it.id).collect();
        let Some(execution) = &mut self.execution else {
            self.execution = Some(Execution::default());
            out.events
                .push(HarnessEvent::ExecutionStarted { message_ids });
            return;
        };
        if !message_ids.is_empty() {
            // What came before isn't the answer to this one.
            execution.last = Value::Null;
            out.events
                .push(HarnessEvent::ExecutionJoined { message_ids });
        }
    }

    fn on_message_update(&mut self, line: &Value, out: &mut AdapterStep) {
        let update = &line["assistantMessageEvent"];
        match text(update, "/type").unwrap_or("untyped") {
            "text_delta" => out.stream(text(update, "/delta"), false),
            "thinking_delta" => out.stream(text(update, "/delta"), true),
            kind => out.report_unless(IGNORED_UPDATES, kind, line),
        }
    }

    /// Pi does nothing more by itself: no retry, no compaction, no message from its queue.
    fn on_settled(&mut self, line: &Value, out: &mut AdapterStep) {
        if self.stop == Stop::Wanted {
            self.stop = Stop::No;
        }
        self.withdraw(|_| true, out);
        if let Some(execution) = self.execution.take() {
            out.events.push(outcome(line, &execution.last));
        }
        // It accepted the message, and the execution ended before it began with it.
        if let Some(Sending { id, .. }) = self
            .sending
            .take_if(|it| it.state == SendingState::Accepted)
        {
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
        // One still in Pi's queue would lie there until the next execution.
        let queued = |it: &Sending| it.state == SendingState::Queued;
        if self.sending.as_ref().is_some_and(queued) {
            self.call(CLEAR, "clear_queue", out);
        }
    }

    /// Pi waits for the answer to every one that isn't a notice, for good unless it has a `timeout`.
    fn on_question(&mut self, line: &Value, out: &mut AdapterStep) {
        let method = text(line, "/method").unwrap_or("untyped");
        if NOTICES.split_whitespace().any(|it| it == method) {
            return;
        }
        let Some(id) = text(line, "/id") else {
            return out.report(method, line);
        };
        if !matches!(method, "confirm" | "select" | "input" | "editor") {
            out.write(cancelled(id));
            return out.report(method, line);
        }
        out.events.push(HarnessEvent::PermissionOpened {
            id: id.into(),
            tool: method.into(),
            detail: line.clone(),
        });
        let question = Question {
            method: method.into(),
            options: line["options"].clone(),
            expiry: match line["timeout"].as_u64() {
                Some(limit_ms) => Timer::Armed(limit_ms),
                None => Timer::Off,
            },
        };
        self.questions.insert(id.into(), question);
        // One that is asked during an interrupt would hold it up for good.
        if self.stop != Stop::No {
            self.withdraw(|_| true, out);
        }
    }

    /// Pi never says that a question is over. One that is still open gets its answer, and Pi takes no notice
    /// of an answer that comes too late.
    fn withdraw(&mut self, mut gone: impl FnMut(&mut Question) -> bool, out: &mut AdapterStep) {
        self.questions.retain(|id, question| {
            let gone = gone(question);
            if gone {
                out.write(cancelled(id));
                out.events.push(HarnessEvent::PermissionClosed {
                    id: id.clone(),
                    decision: "withdrawn".into(),
                });
            }
            !gone
        });
    }

    /// In this order. A message left in the queue would run after the next one, and a question that nobody
    /// answers can hold up `abort` for good.
    fn write_stop(&mut self, out: &mut AdapterStep) {
        self.call(CLEAR, "clear_queue", out);
        self.withdraw(|_| true, out);
        self.call(ABORT, "abort", out);
        self.stop = Stop::Written;
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        let broken = format!("{reason}: {}", without_names(detail));
        if let Some(Sending { id, state, .. }) = self.sending.take() {
            out.events.push(match state {
                SendingState::Held => {
                    let reason = broken.clone();
                    HarnessEvent::MessageFailed { id, reason }
                }
                _ => HarnessEvent::MessageUnknown { id },
            });
        }
        self.withdraw(|_| true, out);
        if self.execution.take().is_some() {
            let detail = format!("Pi: {}", without_names(detail));
            out.events.push(failed(reason, Some(detail)));
        }
        self.link = Link::Broken(broken);
        out.request_signal_interrupt = true;
    }

    /// How long Pi may take over what it owes. A question that is open may be what holds it up.
    fn limit(&self) -> Option<u64> {
        let owes = match self.sending.as_ref().map(|it| it.state) {
            Some(SendingState::Written | SendingState::Accepted) => true,
            Some(SendingState::Queued) => self.execution.is_none(),
            Some(SendingState::Held) | None => false,
        };
        match self.link {
            Link::New | Link::Broken(_) => None,
            Link::Opening => Some(REPLY_LIMIT_MS),
            Link::Ready if self.stop != Stop::No => Some(INTERRUPT_LIMIT_MS),
            Link::Ready if !owes || !self.questions.is_empty() => None,
            Link::Ready if self.compacting => Some(COMPACTION_LIMIT_MS),
            Link::Ready => Some(REPLY_LIMIT_MS),
        }
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        match (self.limit(), &self.timer) {
            (None, _) => self.timer = Timer::Off,
            (Some(limit_ms), Timer::Off) => self.timer = Timer::Armed(limit_ms),
            _ => {}
        }
        let asking = !self.questions.is_empty();
        self.phase
            .update(self.execution.is_some(), asking, &mut out);
        out
    }
}

impl StdioAdapter for PiAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        Pi.capabilities()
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

    /// Pi itself decides whether a message joins: one that may not is only given to it while no execution runs.
    fn on_send_message(&mut self, id: &str, text: &str, _join_active: bool) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Link::Broken(reason) = &self.link {
            let (id, reason) = (id.into(), reason.clone());
            out.events.push(HarnessEvent::MessageFailed { id, reason });
            return out;
        }
        self.sending = Some(Sending {
            id: id.into(),
            text: text.into(),
            state: SendingState::Held,
        });
        if matches!(self.link, Link::New) {
            self.link = Link::Opening;
            // Only its reply names the session. It is also the line that Pi takes for a no when it asks
            // whether to fork a session of another directory.
            self.call(STATE, "get_state", &mut out);
        }
        self.release(&mut out);
        self.finish(out)
    }

    fn on_answer_permission(
        &mut self,
        id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> AdapterStep {
        let mut out = AdapterStep::default();
        let Some(asked) = self.questions.remove(id) else {
            return out;
        };
        // Anything but a yes or no needs words, and a choice one of the options that were offered.
        let offered = |words: &&str| match asked.options.as_array() {
            Some(options) => options.iter().any(|it| it == words),
            None => true,
        };
        let (answer, value) = match message.filter(|_| allow).filter(offered) {
            _ if asked.method == "confirm" => ("confirmed", json!(allow)),
            Some(words) => ("value", json!(words)),
            None => ("cancelled", json!(true)),
        };
        let allowed = allow && answer != "cancelled";
        out.write(json!({ "type": "extension_ui_response", "id": id, answer: value }));
        out.events.push(HarnessEvent::PermissionClosed {
            id: id.into(),
            decision: if allowed { "allow" } else { "deny" }.into(),
        });
        self.finish(out)
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if self.execution.is_none() || !matches!(self.link, Link::Ready) {
            return out;
        }
        self.timer = Timer::Off;
        let unanswered = |it: &Sending| it.state == SendingState::Written;
        if self.sending.as_ref().is_some_and(unanswered) {
            self.stop = Stop::Wanted;
            // An extension may ask before Pi answers to the message.
            self.withdraw(|_| true, &mut out);
        } else {
            self.write_stop(&mut out);
        }
        self.finish(out)
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        self.withdraw(|it| it.expiry.fired(now_ms), &mut out);
        if self.timer.fired(now_ms) {
            self.give_up("protocol_changed", "no answer to a command", &mut out);
        }
        self.finish(out)
    }

    fn on_process_exit(&mut self, code: Option<i32>, _: Option<i32>) -> AdapterStep {
        let mut out = AdapterStep::default();
        let held = |it: &mut Sending| it.state == SendingState::Held;
        let Some(Sending { id, .. }) = self.sending.take_if(held) else {
            return out;
        };
        // Pi writes no reason to its output, and its exit code is 0 for a session of another directory.
        let opening = matches!(self.link, Link::Opening) && self.mode != SessionMode::Fresh;
        out.events.push(if opening && code.is_some() {
            let failure = self.mode.failure();
            let reason = format!(
                "{failure}: Pi ended without opening the session: it has none with this ID, or one of \
                 another directory"
            );
            HarnessEvent::MessageFailed { id, reason }
        } else {
            HarnessEvent::MessageRefused { id }
        });
        out
    }
}

/// Pi takes each `..` out of a path together with the name before it, and leaves symlinks as they are.
fn whole(cwd: &Path, path: &Path) -> PathBuf {
    let mut whole = PathBuf::new();
    for part in cwd.join(path).components() {
        match part {
            Component::ParentDir => {
                whole.pop();
            }
            part => whole.push(part),
        }
    }
    whole
}

fn cancelled(id: &str) -> Value {
    json!({ "type": "extension_ui_response", "id": id, "cancelled": true })
}

fn tool(line: &Value) -> (String, String) {
    let field = |pointer| text(line, pointer).unwrap_or_default().to_owned();
    (field("/toolCallId"), field("/toolName"))
}

/// A message's text. Pi writes it in blocks, among those for thinking and tool calls.
fn blocks(message: &Value) -> Option<String> {
    let blocks = message["content"].as_array()?.iter();
    let texts: Vec<_> = blocks
        .filter(|block| block["type"] == "text")
        .filter_map(|block| text(block, "/text"))
        .collect();
    Some(texts.join("\n"))
}

/// `agent_settled` says only whether it was aborted. How it went is in the last assistant message.
fn outcome(settled: &Value, last: &Value) -> HarnessEvent {
    let changed = |what: &str| failed("protocol_changed", Some(format!("Pi: {what}")));
    match settled["aborted"].as_bool() {
        Some(true) => {
            return HarnessEvent::ExecutionCancelled {
                interrupt_id: None,
                text: String::new(),
            };
        }
        Some(false) => {}
        None => return changed("agent_settled without aborted"),
    }
    let answer = blocks(last);
    match (text(last, "/stopReason"), answer) {
        (Some("stop"), Some(text)) => HarnessEvent::ExecutionCompleted { text },
        (Some("stop"), None) => changed("an answer without its content"),
        (Some("error"), _) => {
            let error = text(last, "/errorMessage").unwrap_or_default();
            let said = error.to_lowercase();
            // 402 is "Payment Required".
            let spent = said.starts_with("402") || QUOTA.iter().any(|words| said.contains(words));
            let reason = if spent { "out_of_quota" } else { "api_error" };
            failed(reason, Some(without_names(error)))
        }
        (Some(reason @ ("length" | "toolUse" | "aborted")), _) => failed(reason, None),
        (Some(reason), _) => changed(&format!("the unknown stopReason {reason}")),
        (None, _) => changed("an execution without an answer that says how it ended"),
    }
}

/// A provider's error may name the account or a part of its key.
fn without_names(error: &str) -> String {
    let in_word = |it: char| it.is_ascii_alphanumeric() || "-_@.*+".contains(it);
    let mut shown = String::new();
    let mut rest = error;
    while let Some(first) = rest.chars().next() {
        let same = in_word(first);
        let end = rest.find(|it| in_word(it) != same).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        let names = ["org-", "org_", "user-", "proj_", "sk-"]
            .iter()
            .any(|it| word.starts_with(it));
        shown.push_str(if same && (names || word.contains('@')) {
            "[left out]"
        } else {
            word
        });
        rest = after;
    }
    shown
}
