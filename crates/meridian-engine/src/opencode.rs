//! OpenCode, as `opencode serve --stdio`: HTTP requests, and one stream with the events of all its sessions.
//!
//! The stream repeats nothing after it was lost, so its events are then held back while the engine reads
//! how things stand (`Look`). The transcript goes through the same functions as the events, which tell
//! everything by its ID, and so nothing twice.
//!
//! Events and replies come over two connections. What a reply told may still come as an event at any time after it, so
//! what is told is known by OpenCode's IDs and never by which came first.

use crate::contract::{
    AdapterStep, CliAdapter, Connection, Harness, HarnessCapabilities, HttpFailure, HttpLine,
    HttpRequest, HttpServer, LaunchError, LaunchPlan, LaunchRequest, Owed, Phase, Readiness,
    SessionMode, StreamState, Usage, cancelled, failed, text, withdrawn,
};
use crate::events::HarnessEvent;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

/// How long OpenCode may take over a request, over the start of a message's execution, and until it is known how things
/// stand.
const REPLY_LIMIT_MS: u64 = 120_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;

/// Our own requests' IDs. Those about a message end in its ID, and an answer's in its path.
const OPEN: &str = "open";
const INSTRUCTIONS: &str = "open:instructions";
const LEFTOVERS: &str = "open:leftovers";
const LEFTOVERS_AGAIN: &str = "open:leftovers-again";
const STALE_JOBS: &str = "open:jobs";
const NEWEST: &str = "open:newest";
const MODEL: &str = "model:";
const PROMPT: &str = "prompt:";
const ANSWER: &str = "answer:";
const DISMISS: &str = "dismiss:";
const LOOK: &str = "look:";
/// Of a request whose reply tells nothing: what it brings about is an event.
const NOTED: &str = "noted:";

/// Before the ID of every message of ours in OpenCode, so that a later process knows one left behind.
const MESSAGE_PREFIX: &str = "msg_meridian_";

/// What a finished job tells its conversation begins so.
const JOB_RESULT: &str = "<background-result";

const CONFIG_VARIABLE: &str = "OPENCODE_CONFIG_CONTENT";
const NO_PROJECT_CONFIG_VARIABLE: &str = "OPENCODE_CONFIG_PROJECT_DISABLE";
const PASSWORD_VARIABLE: &str = "OPENCODE_PASSWORD";

/// Everything that would run unasked is asked, and what the user denies stays denied. Rules of the session's
/// own would override those denials, and stay in it.
const ASK_FIRST: &str =
    r#"{"policies":[{"action":"experimental.tool.auto","resource":"*","effect":"deny"}]}"#;

const PAGE: usize = 50;

const QUOTA: &str = "provider.quota provider.free-limit provider.go-limit provider.budget-limit \
    provider.model-budget-limit provider.chatgpt-limit provider.chatgpt-workspace-limit";

/// Known, and nothing the engine reports.
const IGNORED: &str = "agent.updated artifact.updated command.updated config.updated credential.switched \
    credential.updated experimental.mcp.event experimental.mcp.subscription.changed \
    experimental.push.updated experimental.space.deleted experimental.space.resync \
    experimental.space.updated filesystem.changed global.disposed \
    installation.update-available installation.updated integration.updated location.shutdown \
    lsp.updated mcp.resources.changed mcp.status.changed mcp.tools.changed \
    models-dev.refreshed model.updated persistent-pty.added persistent-pty.removed \
    persistent-pty.updated plugin.updated project.updated provider.updated pty.created \
    pty.deleted pty.exited pty.updated reference.updated session.agent.selected \
    session.archived session.asset.added session.asset.removed session.asset.updated \
    session.compaction.delta session.deleted session.forked session.idle \
    session.inbox.delivery.changed session.instructions.updated \
    session.message.content.updated session.metadata.updated session.model.selected \
    session.moved session.permissions session.renamed session.retry.scheduled \
    session.revert.cleared session.revert.committed session.revert.staged session.shell.ended \
    session.shell.started session.skill.activated session.status session.step.first-token \
    session.step.streamed session.synthetic session.tool.called session.tool.durable \
    session.tool.input.delta session.tool.input.ended session.tool.progress session.unarchived \
    session.usage.recorded session.usage.updated session.viewed shell.created shell.deleted \
    shell.exited skill.updated tui.command.execute tui.prompt.append tui.session.select \
    tui.toast.show vcs.branch.updated websearch.updated workspace.failed workspace.ready \
    workspace.status worktree.failed worktree.ready worktree.resolved worktree.updated";

pub(crate) struct OpenCode;

impl Harness for OpenCode {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn session_variable(&self) -> Option<&'static str> {
        Some("OPENCODE_SESSION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            can_fork: true,
            can_join_mid_execution: true,
            supports_permissions: true,
            reports_background: true,
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            needs_whole_session_id: false,
            late_results_follow_the_screen: false,
            tui_has_server: false,
            closing_check: true,
            default_cache_lifetime_secs: None,
            min_version: "2.6.7",
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let cli = self.name();
        let unsupported = |setting| Err(LaunchError::SettingUnsupported { cli, setting });
        match &request.model {
            None if request.effort.is_some() => return unsupported("an effort without a model"),
            Some(model) if provider_and_model(model).is_none() => {
                return unsupported("a model without its provider: provider/model");
            }
            _ => {}
        }
        let args = ["serve", "--stdio", "--port", "0"].map(OsString::from);
        let mut plan = LaunchPlan::new(self, request, "opencode", args.into(), None)?;
        if request.lockdown {
            if plan.env.iter().any(|(name, _)| name == CONFIG_VARIABLE) {
                return unsupported("OPENCODE_CONFIG_CONTENT together with a lockdown");
            }
            plan.env.push((CONFIG_VARIABLE.into(), ASK_FIRST.into()));
            // Its policies would come before this one, and a repository could so allow itself everything.
            plan.env
                .push((NO_PROJECT_CONFIG_VARIABLE.into(), "true".into()));
        }
        // OpenCode sets them in what it runs, which may be the host.
        let nested = [
            "OPENCODE",
            "OPENCODE_SESSION_ID",
            "OPENCODE_TERMINAL",
            PASSWORD_VARIABLE,
        ];
        plan.env_remove.extend(nested.map(OsString::from));
        plan.connection = Connection::Http(HttpServer {
            user: "opencode",
            password_variable: PASSWORD_VARIABLE,
            events: "/api/event",
        });
        Ok(plan)
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        Box::new(OpenCodeAdapter::new(request))
    }
}

fn provider_and_model(model: &str) -> Option<(&str, &str)> {
    let (provider, model) = model.split_once('/')?;
    (!provider.is_empty() && !model.is_empty()).then_some((provider, model))
}

struct OpenCodeAdapter {
    request: LaunchRequest,
    link: Link,
    /// Whether the stream is open, and why not if it was lost.
    connected: bool,
    lost: Option<String>,
    session_id: String,
    directory: String,
    model: Model,
    sending: Option<Sending>,
    execution: Option<Execution>,
    /// The newest of the transcript from before this process.
    before: Option<String>,
    /// The end of the last execution that is told, by its event's ID without `evt_`. Those of one process ascend, and the
    /// execution's own marker in the transcript has the same with `msg_`.
    ended: Option<String>,
    /// The last event couldn't be read.
    is_unreadable: bool,
    look: Option<Look>,
    looks: u64,
    /// The sessions of its subagents, and theirs.
    subagents: BTreeSet<String>,
    asks: BTreeMap<String, Ask>,
    answered: BTreeSet<String>,
    /// Jobs of an earlier process, which read as running for good.
    stale_jobs: BTreeSet<String>,
    jobs: BTreeSet<String>,
    /// Results of jobs that wait for an execution.
    job_results: BTreeSet<String>,
    background_reported: bool,
    phase: Phase,
    /// The requests without a reply.
    unanswered: BTreeSet<String>,
    owed: Owed,
}

enum Link {
    /// The first message opens the session, once the stream is open.
    New,
    /// The message waits, and the stream isn't open.
    Awaited,
    Opening,
    Ready,
    /// Why this process can't be used any more.
    Broken(String),
}

/// The model of the next execution, where the launch names one. Set ahead of each message that starts one.
enum Model {
    Unset,
    Setting,
    Set,
    /// Why OpenCode won't have it.
    Refused(String),
}

/// The one message that is written and no execution carries yet.
struct Sending {
    id: String,
    stage: Stage,
    withdrawal: Option<Withdrawal>,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Posted,
    /// Its request failed in a way that says nothing.
    Doubtful,
    /// In the inbox.
    Waiting,
}

/// OpenCode keeps a message that an interrupted or failed execution didn't take, and would run it with the
/// next one.
#[derive(Clone)]
enum Withdrawal {
    SendAgain,
    /// It is what failed the execution.
    Fail(String),
}

#[derive(Default)]
struct Execution {
    /// The core knows of it. Not before it is clear whether it carries the message being sent.
    announced: bool,
    interrupting: bool,
    /// By assistant message, whether it is reasoning, and its place among the parts of that kind.
    parts: BTreeMap<(String, bool, u64), Part>,
    /// By assistant message and call.
    tools: BTreeMap<(String, String), Tool>,
    counted: BTreeSet<String>,
    /// The assistant messages that a transcript told.
    looked_at: BTreeSet<String>,
    /// The texts of the last assistant message that had any.
    answer: (String, BTreeMap<u64, String>),
    /// A part of the execution that couldn't be read.
    changed: Option<&'static str>,
}

#[derive(Default)]
struct Part {
    /// How much of it is told, in bytes.
    told: usize,
    /// How much this stream has brought. Absent when it was open before the stream was: a piece doesn't say
    /// where it belongs.
    heard: Option<usize>,
}

struct Tool {
    name: String,
    ended: bool,
}

struct Ask {
    session_id: String,
    /// Of a form, its fields.
    fields: Option<Vec<Value>>,
}

/// How things stand, read piece by piece after the stream was lost or a request failed.
struct Look {
    /// Whether it can tell what became of the message being sent. Not while its request is under way.
    settles: bool,
    /// What is asked for now, and from where on.
    part: LookPart,
    cursor: Option<String>,
    /// Why the request for it failed. It is asked again at the next tick.
    failed: Option<String>,
    active: bool,
    inbox: Vec<Value>,
    jobs: Vec<Value>,
    permissions: Vec<Value>,
    forms: Vec<Value>,
    /// The transcript, newest first.
    transcript: Vec<Value>,
    /// What came meanwhile.
    held: Vec<Value>,
}

/// In this order: an execution that isn't active any more has ended in the transcript read after.
#[derive(Clone, Copy, PartialEq)]
enum LookPart {
    Active,
    Inbox,
    Jobs,
    Permissions,
    Forms,
    Transcript,
}

impl LookPart {
    fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Inbox => "inbox",
            Self::Jobs => "jobs",
            Self::Permissions => "permissions",
            Self::Forms => "forms",
            Self::Transcript => "transcript",
        }
    }
}

enum Outcome {
    Succeeded,
    Interrupted,
    Failed(String, Option<String>),
}

/// What a request came to.
enum Reply {
    Status(u16, Value),
    Failed(HttpFailure, String),
}

impl Reply {
    fn data(&self) -> Option<&Value> {
        match self {
            Self::Status(200, body) => body.get("data"),
            _ => None,
        }
    }

    /// Whether the server understood the request and won't do it. After a 408 it may have it.
    fn is_refusal(&self) -> bool {
        matches!(self, Self::Status(400..=407 | 409..=499, _))
    }

    fn describe(&self) -> String {
        match self {
            Self::Failed(_, detail) => detail.clone(),
            Self::Status(status, body) => {
                let why = text(body, "/message").or(text(body, "/_tag"));
                let why = why.unwrap_or(if body.is_string() {
                    "not JSON"
                } else {
                    "not what was expected"
                });
                format!("{why} (HTTP {status})")
            }
        }
    }
}

impl OpenCodeAdapter {
    fn new(request: &LaunchRequest) -> Self {
        Self {
            request: request.clone(),
            link: Link::New,
            connected: false,
            lost: None,
            session_id: String::new(),
            directory: String::new(),
            model: Model::Unset,
            sending: None,
            execution: None,
            before: None,
            ended: None,
            is_unreadable: false,
            look: None,
            looks: 0,
            subagents: BTreeSet::new(),
            asks: BTreeMap::new(),
            answered: BTreeSet::new(),
            stale_jobs: BTreeSet::new(),
            jobs: BTreeSet::new(),
            job_results: BTreeSet::new(),
            background_reported: false,
            phase: Phase::default(),
            unanswered: BTreeSet::new(),
            owed: Owed::default(),
        }
    }

    fn call(
        &mut self,
        id: impl Into<String>,
        method: &str,
        path: impl Into<String>,
        body: Option<Value>,
        out: &mut AdapterStep,
    ) {
        let id = id.into();
        self.unanswered.insert(id.clone());
        out.write(json!(HttpRequest {
            id,
            method: method.into(),
            path: path.into(),
            body,
        }));
    }

    /// Below our session.
    fn path(&self, rest: &str) -> String {
        format!("/api/session/{}{rest}", encoded(&self.session_id))
    }

    fn on_line(&mut self, line: HttpLine, out: &mut AdapterStep) {
        match line {
            HttpLine::Reply {
                reply,
                status,
                body,
            } => self.on_reply(&reply, &Reply::Status(status, body), out),
            HttpLine::Failed {
                reply,
                failed,
                detail,
            } => self.on_reply(&reply, &Reply::Failed(failed, detail), out),
            HttpLine::Stream(it) => match it.stream {
                StreamState::Lost => self.on_lost(it.detail.unwrap_or_default()),
                // `server.connected` follows.
                StreamState::Open => {}
            },
            HttpLine::Event { event } if text(&event, "/type").is_none() => {
                // Whatever it was won't come again, as after a lost stream.
                out.report("unreadable", &event);
                if std::mem::replace(&mut self.is_unreadable, true) {
                    let why = "it says nothing that can be read";
                    return self.give_up("protocol_changed", why, out);
                }
                self.on_gap();
                if let Link::Ready = self.link {
                    self.look(out);
                }
            }
            HttpLine::Event { event } if text(&event, "/type") == Some("server.connected") => {
                self.connected = true;
                self.lost = None;
                match self.link {
                    Link::Ready => self.look(out),
                    Link::Awaited => self.open(out),
                    _ => {}
                }
            }
            HttpLine::Event { event } => {
                self.is_unreadable = false;
                match &mut self.look {
                    Some(look) => look.held.push(event),
                    None => self.on_event(&event, out),
                }
            }
        }
    }

    fn on_lost(&mut self, why: String) {
        self.connected = false;
        self.lost = Some(why);
        self.on_gap();
    }

    /// Something of the stream is missing. A look that is under way may be from before it.
    fn on_gap(&mut self) {
        self.look = None;
        if let Some(execution) = &mut self.execution {
            for part in execution.parts.values_mut() {
                part.heard = None;
            }
        }
    }

    /// The stream is open, and nothing of it is held for a look.
    fn hears_all(&self) -> bool {
        self.connected && self.look.is_none()
    }

    fn set_model(&mut self, message: &str, out: &mut AdapterStep) {
        let named = self.request.model.as_deref();
        let Some((provider, model)) = named.and_then(provider_and_model) else {
            return;
        };
        let mut model = json!({ "providerID": provider, "id": model });
        if let Some(effort) = &self.request.effort {
            model["variant"] = json!(effort);
        }
        self.model = Model::Setting;
        let (request, path) = (format!("{MODEL}{message}"), self.path("/model"));
        self.call(request, "POST", path, Some(json!({ "model": model })), out);
    }

    fn open(&mut self, out: &mut AdapterStep) {
        self.link = Link::Opening;
        // A `POST` for a session that isn't there would create it.
        let (method, path, body) = match &self.request.mode {
            SessionMode::Fresh => {
                let directory = self.request.cwd.to_string_lossy();
                let body = json!({ "location": { "directory": directory } });
                ("POST", "/api/session".into(), Some(body))
            }
            SessionMode::Resume(id) => ("GET", format!("/api/session/{}", encoded(id)), None),
            SessionMode::Fork(id) => {
                let path = format!("/api/session/{}/fork", encoded(id));
                ("POST", path, Some(json!({})))
            }
        };
        self.call(OPEN, method, path, body, out);
    }

    fn on_reply(&mut self, id: &str, reply: &Reply, out: &mut AdapterStep) {
        self.unanswered.remove(id);
        if id.starts_with(OPEN) {
            return self.on_opening(id, reply, out);
        }
        if id.starts_with(MODEL) {
            return self.on_model_set(reply, out);
        }
        if let Some(message) = id.strip_prefix(PROMPT) {
            return self.on_posted(message, reply, out);
        }
        if let Some(looked) = id.strip_prefix(LOOK) {
            return self.on_looked(looked, reply, out);
        }
        if let Some(path) = id.strip_prefix(ANSWER) {
            // Only a form has answers that OpenCode finds wrong. It waits on until it gets one or is dismissed.
            if path.contains("/form/") && matches!(reply, Reply::Status(400, _)) {
                let path = path.trim_end_matches("/reply").to_owned();
                return self.call(format!("{DISMISS}{path}"), "DELETE", path, None, out);
            }
        } else if !id.starts_with(DISMISS) {
            return;
        }
        // It may be closed already.
        if !matches!(reply, Reply::Status(200 | 204 | 404 | 409, body) if !body.is_string()) {
            let why = format!("an answer wasn't taken: {}", reply.describe());
            self.give_up("protocol_changed", &why, out);
        }
    }

    fn on_opening(&mut self, id: &str, reply: &Reply, out: &mut AdapterStep) {
        if id == OPEN {
            return self.on_session(reply, out);
        }
        if id == INSTRUCTIONS {
            return match reply {
                Reply::Status(204, _) => self.ready(out),
                _ => {
                    let why = format!("the system prompt wasn't taken: {}", reply.describe());
                    self.give_up("handshake_failed", &why, out);
                }
            };
        }
        let items = reply.data().and_then(Value::as_array);
        let readable = |items: &&Vec<Value>| items.iter().all(|it| text(it, "/id").is_some());
        let Some(items) = items.filter(readable) else {
            let why = format!("{id}: {}", reply.describe());
            return self.give_up(self.request.mode.failure(), &why, out);
        };
        match id {
            LEFTOVERS | LEFTOVERS_AGAIN => {
                let ids = items.iter().filter_map(|item| text(item, "/id"));
                let ours: Vec<_> = ids.filter(|id| id.starts_with(MESSAGE_PREFIX)).collect();
                if ours.is_empty() {
                    let path = self.jobs_path();
                    return self.call(STALE_JOBS, "GET", path, None, out);
                }
                if id == LEFTOVERS_AGAIN {
                    let why = "a message of an earlier process can't be withdrawn";
                    return self.give_up(self.request.mode.failure(), why, out);
                }
                for left in ours {
                    self.withdraw_native(left, out);
                }
                let path = self.path("/inbox");
                self.call(LEFTOVERS_AGAIN, "GET", path, None, out);
            }
            STALE_JOBS => {
                let running = items.iter().filter(|job| is_running(job));
                let ids = running.filter_map(|job| text(job, "/id"));
                self.stale_jobs = ids.map(str::to_owned).collect();
                self.call(NEWEST, "GET", self.path("/message?limit=1"), None, out);
            }
            NEWEST => {
                let newest = items.first().and_then(|it| text(it, "/id"));
                self.before = newest.map(str::to_owned);
                self.ready(out);
            }
            _ => {}
        }
    }

    fn on_session(&mut self, reply: &Reply, out: &mut AdapterStep) {
        let failure = self.request.mode.failure();
        let Some(id) = reply.data().and_then(|data| text(data, "/id")) else {
            let reason = match reply {
                Reply::Status(200, _) => "protocol_changed",
                _ => failure,
            };
            return self.give_up(reason, &reply.describe(), out);
        };
        if let Some(why) = self.request.mode.rejects(id) {
            return self.give_up(failure, why, out);
        }
        self.session_id = id.into();
        let asked = self.request.cwd.to_string_lossy().into_owned();
        let directory = reply.data().and_then(|it| text(it, "/location/directory"));
        self.directory = directory.unwrap_or(&asked).into();
        if self.directory != asked {
            // A session keeps its own, whatever the server was started in.
            let shown = json!({ "session": self.directory, "asked": asked });
            out.report("session in another directory", &shown);
        }
        match (&self.request.mode, &self.request.system_prompt) {
            (SessionMode::Fresh, Some(prompt)) => {
                let body = json!({ "value": prompt });
                let path = format!(
                    "/api/experimental/session/{}/instructions/entries/meridian",
                    encoded(id)
                );
                self.call(INSTRUCTIONS, "PUT", path, Some(body), out);
            }
            (SessionMode::Fresh, None) => self.ready(out),
            _ => self.call(LEFTOVERS, "GET", self.path("/inbox"), None, out),
        }
    }

    fn ready(&mut self, out: &mut AdapterStep) {
        self.link = Link::Ready;
        let native_id = self.session_id.clone();
        out.events.push(HarnessEvent::NativeBound { native_id });
    }

    fn on_model_set(&mut self, reply: &Reply, out: &mut AdapterStep) {
        if let Reply::Status(204, _) = reply {
            self.model = Model::Set;
            return;
        }
        let why = format!("the model can't be set: {}", reply.describe());
        match reply.is_refusal() {
            true => self.model = Model::Refused(why),
            false => self.give_up("protocol_changed", &why, out),
        }
    }

    fn on_posted(&mut self, message: &str, reply: &Reply, out: &mut AdapterStep) {
        // An event may have told before that it was delivered.
        let Some(Sending {
            id,
            stage: stage @ Stage::Posted,
            withdrawal,
        }) = &mut self.sending
        else {
            return;
        };
        if id != message {
            return;
        }
        let id = id.clone();
        if reply.data().and_then(|it| text(it, "/id")) == Some(&native_message(&id)) {
            *stage = Stage::Waiting;
            if withdrawal.is_some() {
                self.withdraw_native(&native_message(&id), out);
            }
            return;
        }
        match reply {
            Reply::Failed(HttpFailure::Unsent, _) => {
                let reason = format!("it couldn't be sent: {}", reply.describe());
                self.sending = None;
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            }
            _ if reply.is_refusal() => {
                self.sending = None;
                let reason = reply.describe();
                out.events.push(HarnessEvent::MessageFailed { id, reason });
            }
            Reply::Status(200..=299, _) => {
                let why = format!("a message's reply is {}", reply.describe());
                self.give_up("protocol_changed", &why, out);
            }
            _ => {
                *stage = Stage::Doubtful;
                self.look(out);
            }
        }
    }

    /// Its 204 says nothing, not even that the message was there. An event does, or a look.
    fn withdraw_native(&mut self, native_id: &str, out: &mut AdapterStep) {
        let path = self.path(&format!("/inbox/{}", encoded(native_id)));
        self.call(format!("{NOTED}withdraw"), "DELETE", path, None, out);
    }

    /// The execution that could have taken the message being sent is over without it.
    fn withdraw_sent(&mut self, why: Withdrawal, out: &mut AdapterStep) {
        if let Some(Sending {
            id,
            stage,
            withdrawal,
        }) = &mut self.sending
        {
            withdrawal.get_or_insert(why);
            if *stage == Stage::Waiting {
                let id = native_message(id);
                self.withdraw_native(&id, out);
            }
        }
    }

    /// The message is out of the inbox, and no execution carries it.
    fn withdrawn(&mut self, out: &mut AdapterStep) {
        let Some(Sending { id, withdrawal, .. }) = self.sending.take() else {
            return;
        };
        out.events.push(match withdrawal {
            Some(Withdrawal::SendAgain) => HarnessEvent::MessageRefused { id },
            Some(Withdrawal::Fail(reason)) => HarnessEvent::MessageFailed { id, reason },
            None => HarnessEvent::MessageFailed {
                id,
                reason: "it was withdrawn in OpenCode".into(),
            },
        });
    }

    fn is_sent_message(&self, native_id: &str) -> bool {
        let sending = self.sending.as_ref();
        sending.is_some_and(|it| native_message(&it.id) == native_id)
    }

    fn is_family(&self, session_id: &str) -> bool {
        session_id == self.session_id || self.subagents.contains(session_id)
    }

    fn on_event(&mut self, event: &Value, out: &mut AdapterStep) {
        let kind = text(event, "/type").unwrap_or("untyped");
        let data = &event["data"];
        let id = text(event, "/id").and_then(|id| id.strip_prefix("evt_"));
        let of = text(data, "/sessionID").or(text(data, "/form/sessionID"));
        // A look told the ending that came after it. A subagent may go on after that.
        if of.is_some_and(|of| of == self.session_id || of == "global")
            && id.is_some()
            && id <= self.ended.as_deref()
        {
            return;
        }
        match kind {
            "permission.asked" => return self.on_ask(data, false, out),
            "form.created" => return self.on_ask(&data["form"], true, out),
            "permission.replied" => return self.withdraw_ask(text(data, "/requestID"), out),
            "form.replied" | "form.cancelled" => return self.withdraw_ask(text(data, "/id"), out),
            "experimental.job.updated" => return self.on_job(&data["info"]),
            "session.created" => {
                if let (Some(id), Some(parent)) =
                    (text(data, "/sessionID"), text(data, "/parentID"))
                    && self.is_family(parent)
                {
                    self.subagents.insert(id.into());
                }
                return;
            }
            _ => {}
        }
        let session_id = text(data, "/sessionID");
        let of_execution = kind.starts_with("session.execution.");
        if session_id.is_some_and(|id| id != self.session_id) || self.session_id.is_empty() {
            if let Some(id) = session_id
                && of_execution
                && kind != "session.execution.started"
            {
                let id = id.to_owned();
                self.withdraw_asks(|ask| ask.session_id == id, out);
            }
            if session_id.is_none() || !kind.starts_with("session.") {
                out.report_unless(IGNORED, kind, event);
            }
            return;
        }
        if of_execution && session_id.is_none() {
            out.report(kind, event);
            return self.look(out);
        }
        let marker = id.map(|id| format!("msg_{id}"));
        match kind {
            "session.execution.started" => self.enter(out),
            "session.execution.succeeded" => self.on_end(marker, Outcome::Succeeded, out),
            "session.execution.interrupted" => {
                let outcome = match text(data, "/reason") {
                    None | Some("user" | "superseded") => Outcome::Interrupted,
                    Some(reason) => Outcome::Failed(reason.into(), None),
                };
                self.on_end(marker, outcome, out);
            }
            "session.execution.failed" => self.on_end(marker, failure(&data["error"]), out),
            // It may be an ending under a new name.
            _ if of_execution => {
                out.report(kind, event);
                self.look(out);
            }
            "session.inbox.enqueued" => self.on_inbox_item(
                text(data, "/inboxID"),
                text(data, "/item/payload/text"),
                &data["item"],
            ),
            "session.inbox.delivered" => self.on_delivered(text(data, "/inboxID"), out),
            "session.inbox.cancelled" => {
                let id = text(data, "/inboxID").unwrap_or_default();
                self.job_results.remove(id);
                let withdraws = |it: &Sending| it.withdrawal.is_some();
                if !self.is_sent_message(id) {
                    return;
                }
                match self.sending.as_ref().is_some_and(withdraws) {
                    true => self.withdrawn(out),
                    // It may be about the first time that this message was sent.
                    false => self.look(out),
                }
            }
            "session.compaction.started" => self.phase.compacting = true,
            "session.compaction.ended" | "session.compaction.failed" => {
                self.phase.compacting = false;
            }
            _ => self.on_step_event(kind, event, out),
        }
    }

    /// Of an assistant message, which is one call of the model.
    fn on_step_event(&mut self, kind: &str, event: &Value, out: &mut AdapterStep) {
        let data = &event["data"];
        let message = text(data, "/assistantMessageID").unwrap_or_default();
        let place = data["ordinal"].as_u64();
        let reasoning = kind.starts_with("session.reasoning.");
        match kind {
            "session.step.started" => {
                self.announce(out);
                if let Some(execution) = &mut self.execution
                    && !execution.looked_at.contains(message)
                {
                    // Tried again after a failed call, under the same ID.
                    execution.parts.retain(|(of, ..), _| of != message);
                    execution.tools.retain(|(of, _), _| of != message);
                    execution.counted.remove(message);
                }
            }
            "session.step.ended" | "session.step.failed" => {
                self.count(message, &data["tokens"], out);
            }
            "session.text.started" | "session.reasoning.started" => {
                if let (Some(place), Some(execution)) = (place, &mut self.execution) {
                    let part = (message.into(), reasoning, place);
                    execution.parts.entry(part).or_default().heard = Some(0);
                }
            }
            "session.text.delta" | "session.reasoning.delta" => {
                let piece = text(data, "/delta").unwrap_or_default();
                if let (Some(place), Some(execution)) = (place, &mut self.execution)
                    && let Some(part) = execution.parts.get_mut(&(message.into(), reasoning, place))
                    && let Some(heard) = &mut part.heard
                {
                    let new = piece.get(part.told.saturating_sub(*heard)..);
                    out.stream(new, reasoning);
                    *heard += piece.len();
                    part.told = part.told.max(*heard);
                }
            }
            "session.text.ended" | "session.reasoning.ended" => {
                match (place, text(data, "/text")) {
                    (Some(place), Some(whole)) if !message.is_empty() => {
                        self.tell(message, reasoning, place, whole, out)
                    }
                    _ if reasoning => {}
                    _ => self.changed("a text without its words"),
                }
            }
            "session.tool.input.started" => {
                self.tool_started(message, data, out);
            }
            "session.tool.success" => self.tool_ended(message, data, false, out),
            "session.tool.failed" => self.tool_ended(message, data, true, out),
            _ => out.report_unless(IGNORED, kind, event),
        }
    }

    fn changed(&mut self, what: &'static str) {
        if let Some(execution) = &mut self.execution {
            execution.changed = Some(what);
        }
    }

    /// An execution runs. It may carry the message being sent, and only that message's delivery says so.
    fn enter(&mut self, out: &mut AdapterStep) {
        if self.execution.is_none() {
            self.execution = Some(Execution::default());
            if self.sending.is_none() {
                self.announce(out);
            }
        }
    }

    /// It runs, and without the message being sent.
    fn announce(&mut self, out: &mut AdapterStep) {
        self.enter(out);
        if let Some(execution) = &mut self.execution
            && !std::mem::replace(&mut execution.announced, true)
        {
            let message_ids = Vec::new();
            out.events
                .push(HarnessEvent::ExecutionStarted { message_ids });
        }
    }

    fn on_delivered(&mut self, native_id: Option<&str>, out: &mut AdapterStep) {
        let Some(native_id) = native_id else {
            return self.give_up("protocol_changed", "a delivery without its message", out);
        };
        self.job_results.remove(native_id);
        self.enter(out);
        if !self.is_sent_message(native_id) {
            return;
        }
        if let (Some(Sending { id, .. }), Some(execution)) =
            (self.sending.take(), &mut self.execution)
        {
            let message_ids = vec![id];
            let joins = std::mem::replace(&mut execution.announced, true);
            out.events.push(match joins {
                true => HarnessEvent::ExecutionJoined { message_ids },
                false => HarnessEvent::ExecutionStarted { message_ids },
            });
        }
    }

    /// The whole text of a part, or as much as there is.
    fn tell(
        &mut self,
        message: &str,
        reasoning: bool,
        place: u64,
        whole: &str,
        out: &mut AdapterStep,
    ) {
        let Some(execution) = &mut self.execution else {
            return;
        };
        let part = (message.into(), reasoning, place);
        let part = execution.parts.entry(part).or_default();
        out.stream(whole.get(part.told..), reasoning);
        part.told = part.told.max(whole.len());
        if !reasoning && !whole.is_empty() {
            let (of, texts) = &mut execution.answer;
            if of != message {
                *of = message.into();
                texts.clear();
            }
            texts.insert(place, whole.into());
        }
    }

    fn tool_started(&mut self, message: &str, call: &Value, out: &mut AdapterStep) {
        let Some(execution) = &mut self.execution else {
            return;
        };
        let id = text(call, "/id").unwrap_or_default().to_owned();
        let known = execution.tools.entry((message.into(), id.clone()));
        known.or_insert_with(|| {
            let name = text(call, "/name").unwrap_or("tool").to_owned();
            let ended = false;
            out.events.push(HarnessEvent::ToolStart {
                id,
                name: name.clone(),
            });
            Tool { name, ended }
        });
    }

    fn tool_ended(&mut self, message: &str, call: &Value, is_error: bool, out: &mut AdapterStep) {
        self.tool_started(message, call, out);
        let id = text(call, "/id").unwrap_or_default().to_owned();
        if let Some(execution) = &mut self.execution
            && let Some(tool) = execution.tools.get_mut(&(message.into(), id.clone()))
            && !std::mem::replace(&mut tool.ended, true)
        {
            let name = tool.name.clone();
            out.events
                .push(HarnessEvent::ToolEnd { id, name, is_error });
        }
    }

    fn count(&mut self, message: &str, tokens: &Value, out: &mut AdapterStep) {
        if let Some(execution) = &mut self.execution
            && tokens.is_object()
            && execution.counted.insert(message.into())
        {
            let count = |pointer| {
                let count = tokens.pointer(pointer).and_then(Value::as_u64);
                count.unwrap_or_default()
            };
            out.respond(Usage {
                input: count("/input"),
                output: count("/output") + count("/reasoning"),
                cache_read: count("/cache/read"),
                cache_write: count("/cache/write"),
            });
        }
    }

    /// `marker` is its ID in the transcript.
    fn on_end(&mut self, marker: Option<String>, outcome: Outcome, out: &mut AdapterStep) {
        let Some(id) = marker.as_deref().and_then(|it| it.strip_prefix("msg_")) else {
            let why = "an ending without its ID";
            return self.give_up("protocol_changed", why, out);
        };
        self.ended = Some(id.into());
        let execution = self.execution.take().filter(|it| it.announced);
        if !matches!(outcome, Outcome::Succeeded) {
            let why = match &outcome {
                // It never got as far as taking the message.
                Outcome::Failed(reason, detail) if execution.is_none() => {
                    let detail = detail.as_deref().unwrap_or("OpenCode doesn't say why");
                    Withdrawal::Fail(format!("{reason}: {detail}"))
                }
                _ => Withdrawal::SendAgain,
            };
            self.withdraw_sent(why, out);
            // They stay in the inbox until the next message.
            self.job_results.clear();
        }
        let session_id = self.session_id.clone();
        self.withdraw_asks(
            |ask| ask.session_id == session_id || ask.session_id == "global",
            out,
        );
        let Some(execution) = execution else {
            return;
        };
        // An ending without it before would be the last of its work.
        if self.has_background() {
            self.report_background(out);
        }
        out.events.push(match (outcome, execution.changed) {
            (Outcome::Succeeded, None) => {
                let texts: Vec<_> = execution.answer.1.into_values().collect();
                let text = texts.join("\n\n");
                HarnessEvent::ExecutionCompleted { text }
            }
            (Outcome::Succeeded, Some(what)) => {
                failed("protocol_changed", Some(format!("OpenCode: {what}")))
            }
            (Outcome::Interrupted, _) => cancelled(),
            (Outcome::Failed(reason, detail), _) => failed(&reason, detail),
        });
    }

    fn on_inbox_item(&mut self, id: Option<&str>, words: Option<&str>, item: &Value) {
        if let (Some(id), Some("synthetic"), Some(words)) = (id, text(item, "/type"), words)
            && words.trim_start().starts_with(JOB_RESULT)
        {
            self.job_results.insert(id.into());
        }
    }

    fn on_job(&mut self, job: &Value) {
        let Some(id) = text(job, "/id") else {
            return;
        };
        if !text(job, "/sessionID").is_some_and(|session_id| self.is_family(session_id))
            || self.stale_jobs.contains(id)
        {
            return;
        }
        if let Some(child) = text(job, "/childSessionID") {
            self.subagents.insert(child.into());
        }
        if is_running(job) {
            self.jobs.insert(id.into());
        } else {
            self.jobs.remove(id);
        }
    }

    /// An MCP server's form belongs to no session.
    fn on_ask(&mut self, asked: &Value, is_form: bool, out: &mut AdapterStep) {
        let (Some(id), Some(session_id)) = (text(asked, "/id"), text(asked, "/sessionID")) else {
            let why = "a permission request without its ID or session";
            return self.give_up("protocol_changed", why, out);
        };
        if !(self.is_family(session_id) || session_id == "global")
            || self.asks.contains_key(id)
            || self.answered.contains(id)
        {
            return;
        }
        let tool = match is_form {
            true => text(asked, "/metadata/kind").unwrap_or("form"),
            false => text(asked, "/action").unwrap_or("permission"),
        };
        out.events.push(HarnessEvent::PermissionOpened {
            id: id.into(),
            tool: tool.into(),
            detail: asked.clone(),
        });
        let fields = asked["fields"].as_array().cloned().unwrap_or_default();
        let ask = Ask {
            session_id: session_id.into(),
            fields: is_form.then_some(fields),
        };
        self.asks.insert(id.into(), ask);
    }

    fn withdraw_ask(&mut self, id: Option<&str>, out: &mut AdapterStep) {
        if let Some(id) = id
            && self.asks.remove(id).is_some()
        {
            out.events.push(withdrawn(id));
        }
    }

    fn withdraw_asks(&mut self, gone: impl Fn(&Ask) -> bool, out: &mut AdapterStep) {
        self.asks.retain(|id, ask| {
            let gone = gone(ask);
            if gone {
                out.events.push(withdrawn(id));
            }
            !gone
        });
    }

    fn jobs_path(&self) -> String {
        let session_id = encoded(&self.session_id);
        format!("/api/experimental/job?sessionID={session_id}&descendants=true")
    }

    /// Find out how things stand. Without the stream it would be out of date at once, so it waits for that.
    fn look(&mut self, out: &mut AdapterStep) {
        if !self.hears_all() {
            return;
        }
        self.looks += 1;
        let sending = self.sending.as_ref();
        self.look = Some(Look {
            settles: sending.is_none_or(|it| it.stage != Stage::Posted),
            part: LookPart::Active,
            cursor: None,
            failed: None,
            active: false,
            inbox: Vec::new(),
            jobs: Vec::new(),
            permissions: Vec::new(),
            forms: Vec::new(),
            transcript: Vec::new(),
            held: Vec::new(),
        });
        self.look_at(LookPart::Active, None, out);
    }

    fn look_at(&mut self, part: LookPart, cursor: Option<String>, out: &mut AdapterStep) {
        if let Some(look) = &mut self.look {
            (look.part, look.cursor, look.failed) = (part, cursor.clone(), None);
        }
        let in_directory = format!("location%5Bdirectory%5D={}", encoded(&self.directory));
        let path = match part {
            LookPart::Active => "/api/session/active".into(),
            LookPart::Inbox => self.path("/inbox"),
            LookPart::Jobs => self.jobs_path(),
            // Those of subagents too.
            LookPart::Permissions => format!("/api/permission/request?{in_directory}"),
            LookPart::Forms => format!("/api/form?{in_directory}"),
            LookPart::Transcript => {
                let cursor = cursor.map(|cursor| format!("&cursor={}", encoded(&cursor)));
                let cursor = cursor.unwrap_or_default();
                self.path(&format!("/message?limit={PAGE}{cursor}"))
            }
        };
        let id = format!("{LOOK}{}:{}", self.looks, part.name());
        self.call(id, "GET", path, None, out);
    }

    fn on_looked(&mut self, looked: &str, reply: &Reply, out: &mut AdapterStep) {
        let Some(look) = &mut self.look else {
            return;
        };
        let part = look.part;
        if looked != format!("{}:{}", self.looks, part.name()) {
            return;
        }
        if let Reply::Failed(..) | Reply::Status(408 | 429 | 500..=599, _) = reply {
            look.failed = Some(reply.describe());
            return;
        }
        let expected = |data: &&Value| match part {
            LookPart::Active => data.is_object(),
            _ => data.is_array(),
        };
        let Some(data) = reply.data().filter(expected) else {
            let why = format!("{}: {}", part.name(), reply.describe());
            return self.give_up("protocol_changed", &why, out);
        };
        let items = data.as_array().cloned().unwrap_or_default();
        // What can't be read isn't the same as what isn't there.
        let readable = |item: &Value| {
            text(item, "/id").is_some()
                && (part != LookPart::Transcript || text(item, "/type").is_some())
        };
        if !items.iter().all(readable) {
            let why = format!("an item of the {} without its ID or type", part.name());
            return self.give_up("protocol_changed", &why, out);
        }
        let next = match part {
            LookPart::Active => {
                look.active = data.get(&self.session_id).is_some();
                LookPart::Inbox
            }
            LookPart::Inbox => {
                look.inbox = items;
                LookPart::Jobs
            }
            LookPart::Jobs => {
                look.jobs = items;
                LookPart::Permissions
            }
            LookPart::Permissions => {
                look.permissions = items;
                LookPart::Forms
            }
            LookPart::Forms => {
                look.forms = items;
                LookPart::Transcript
            }
            LookPart::Transcript => return self.on_page(items, reply, out),
        };
        self.look_at(next, None, out);
    }

    /// A page of the transcript.
    fn on_page(&mut self, page: Vec<Value>, reply: &Reply, out: &mut AdapterStep) {
        let Some(look) = &mut self.look else {
            return;
        };
        let all = page.len();
        let ended = self.ended.as_ref().map(|id| format!("msg_{id}"));
        let old = ended.as_deref().or(self.before.as_deref());
        let new = page.into_iter();
        let new: Vec<_> = new
            .take_while(|it| old.is_none() || text(it, "/id") != old)
            .collect();
        let is_all_new = new.len() == all;
        look.transcript.extend(new);
        if is_all_new && all == PAGE {
            let next = match reply {
                Reply::Status(_, body) => text(body, "/cursor/next").map(str::to_owned),
                Reply::Failed(..) => None,
            };
            if next.is_some() {
                return self.look_at(LookPart::Transcript, next, out);
            }
        }
        if is_all_new && old.is_some() {
            let why = "the transcript doesn't have what was told of it before";
            return self.give_up("protocol_changed", why, out);
        }
        self.settle(out);
    }

    /// Tell what the look found, and then what came meanwhile.
    fn settle(&mut self, out: &mut AdapterStep) {
        let Some(look) = self.look.take() else {
            return;
        };
        let ran = self.execution.is_some();

        self.job_results.clear();
        for item in &look.inbox {
            self.on_inbox_item(text(item, "/id"), text(item, "/payload/text"), item);
        }
        self.jobs.clear();
        for job in &look.jobs {
            self.on_job(job);
        }
        let open = look.permissions.iter().chain(&look.forms);
        let open: BTreeSet<_> = open.filter_map(|it| text(it, "/id")).collect();
        for id in self.asks.keys().cloned().collect::<Vec<_>>() {
            if !open.contains(id.as_str()) {
                self.withdraw_ask(Some(&id), out);
            }
        }

        let ended = self.ended.clone();
        for message in look.transcript.iter().rev() {
            self.on_transcript(message, out);
        }
        // It ran before OpenCode was asked what does, so its ending would be there by now.
        if ran && !look.active && self.ended == ended {
            let why = "an execution ended without a sign of it";
            return self.give_up("protocol_changed", why, out);
        }
        if !look.active && self.execution.is_none() {
            // In an idle session nothing takes them before the next message.
            self.job_results.clear();
        }
        // After the transcript, whose endings close what was asked before them.
        for asked in &look.permissions {
            self.on_ask(asked, false, out);
        }
        for asked in &look.forms {
            self.on_ask(asked, true, out);
        }

        for event in &look.held {
            self.on_event(event, out);
        }
        if let Link::Broken(_) = self.link {
            return;
        }
        if let Some(Sending {
            id,
            stage,
            withdrawal,
        }) = &mut self.sending
            && look.settles
        {
            let native_id = native_message(id);
            let waits = look
                .inbox
                .iter()
                .any(|item| text(item, "/id") == Some(&native_id));
            if waits {
                *stage = Stage::Waiting;
                if withdrawal.is_some() {
                    self.withdraw_native(&native_id, out);
                }
            } else if withdrawal.is_some() && *stage == Stage::Waiting {
                self.withdrawn(out);
            } else {
                // A request that failed may even arrive later.
                let id = id.clone();
                self.sending = None;
                out.events.push(HarnessEvent::MessageUnknown { id });
            }
        } else if let Some(Sending {
            stage: Stage::Doubtful,
            ..
        }) = self.sending
        {
            self.look(out);
        }
    }

    fn on_transcript(&mut self, message: &Value, out: &mut AdapterStep) {
        let id = text(message, "/id").unwrap_or_default();
        match text(message, "/type").unwrap_or("untyped") {
            "user" | "synthetic" => self.on_delivered(Some(id), out),
            "assistant" => {
                self.announce(out);
                if let Some(execution) = &mut self.execution {
                    execution.looked_at.insert(id.into());
                }
                let mut places = [0, 0];
                let parts = message["content"].as_array();
                if parts.is_none() {
                    self.changed("an answer without its content");
                }
                for part in parts.into_iter().flatten() {
                    match text(part, "/type").unwrap_or_default() {
                        "" => self.changed("a part of an answer without its type"),
                        kind @ ("text" | "reasoning") => {
                            let reasoning = kind == "reasoning";
                            let place = &mut places[usize::from(reasoning)];
                            let whole = text(part, "/text");
                            if whole.is_none() && !reasoning {
                                self.changed("a text without its words");
                            }
                            let whole = whole.unwrap_or_default();
                            self.tell(id, reasoning, *place, whole, out);
                            *place += 1;
                        }
                        "tool" => match text(part, "/state/status") {
                            Some("completed") => self.tool_ended(id, part, false, out),
                            Some("error") => self.tool_ended(id, part, true, out),
                            _ => self.tool_started(id, part, out),
                        },
                        _ => {}
                    }
                }
                self.count(id, &message["tokens"], out);
            }
            "compaction" => self.phase.compacting = text(message, "/status") == Some("running"),
            "idle" => {
                let outcome = match text(message, "/outcome") {
                    Some("succeeded") => Outcome::Succeeded,
                    Some("interrupted") => Outcome::Interrupted,
                    Some("failed") => failure(&message["error"]),
                    _ => {
                        let detail = Some("OpenCode: an execution's unknown outcome".into());
                        Outcome::Failed("protocol_changed".into(), detail)
                    }
                };
                self.on_end(Some(id.into()), outcome, out);
            }
            _ => {}
        }
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        let broken = format!("{reason}: {detail}");
        if let Some(Sending { id, .. }) = self.sending.take() {
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
        self.withdraw_asks(|_| true, out);
        if self.execution.take().is_some_and(|it| it.announced) {
            let ending = failed(reason, Some(format!("OpenCode: {detail}")));
            out.events.push(ending);
        }
        self.look = None;
        self.model = Model::Unset;
        self.jobs.clear();
        self.job_results.clear();
        self.link = Link::Broken(broken);
        out.request_signal_interrupt = true;
    }

    fn has_background(&self) -> bool {
        !self.jobs.is_empty() || !self.job_results.is_empty()
    }

    fn report_background(&mut self, out: &mut AdapterStep) {
        let running = self.has_background();
        if std::mem::replace(&mut self.background_reported, running) != running {
            out.events.push(HarnessEvent::BackgroundChanged { running });
        }
    }

    fn owes(&self) -> Vec<(String, u64)> {
        let mut owed = Vec::new();
        if let Link::Broken(_) = self.link {
            return owed;
        }
        for request in &self.unanswered {
            owed.push((format!("the reply to {request}"), REPLY_LIMIT_MS));
        }
        // It runs from when the stream was lost, however often it is lost again before all is told.
        let is_behind = match self.link {
            Link::Awaited => true,
            Link::Ready => !self.hears_all(),
            _ => false,
        };
        if is_behind {
            owed.push(("word of how things stand".into(), REPLY_LIMIT_MS));
        }
        if let Some(sending) = &self.sending {
            let id = &sending.id;
            if sending.withdrawal.is_some() {
                owed.push((format!("the withdrawal of message {id}"), REPLY_LIMIT_MS));
            } else if sending.stage == Stage::Waiting && self.execution.is_none() {
                // One that runs takes it in its own time.
                owed.push((format!("the execution of message {id}"), REPLY_LIMIT_MS));
            }
        }
        if self.execution.as_ref().is_some_and(|it| it.interrupting) {
            owed.push((
                "the end of an interrupted execution".into(),
                INTERRUPT_LIMIT_MS,
            ));
        }
        owed
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        self.owed.update(self.owes());
        // Over only once the execution that a job's result starts has ended.
        if self.has_background() || self.execution.is_none() {
            self.report_background(&mut out);
        }
        let announced = self.execution.as_ref().is_some_and(|it| it.announced);
        self.phase
            .update(announced, !self.asks.is_empty(), &mut out);
        out
    }
}

impl CliAdapter for OpenCodeAdapter {
    fn capabilities(&self) -> HarnessCapabilities {
        OpenCode.capabilities()
    }

    fn readiness(&self) -> Readiness {
        // The running execution has its model.
        let has_model = self.request.model.is_none()
            || self.execution.is_some()
            || matches!(self.model, Model::Set);
        match &self.link {
            Link::Broken(reason) => Readiness::Never(reason.clone()),
            Link::Ready if self.hears_all() && has_model => Readiness::Ready,
            _ => Readiness::NotYet,
        }
    }

    fn on_message_waiting(&mut self, id: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        match self.link {
            Link::New if self.connected => self.open(&mut out),
            Link::New => self.link = Link::Awaited,
            Link::Ready if self.hears_all() => match &self.model {
                Model::Unset => self.set_model(id, &mut out),
                Model::Refused(reason) => {
                    let (id, reason) = (id.into(), reason.clone());
                    out.events.push(HarnessEvent::MessageFailed { id, reason });
                    // It may be there for the next.
                    self.model = Model::Unset;
                }
                Model::Setting | Model::Set => {}
            },
            _ => {}
        }
        self.finish(out)
    }

    fn on_stdout_line(&mut self, line: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        if !matches!(self.link, Link::Broken(_))
            && let Some(line) = out.parse(line)
        {
            match serde_json::from_value(line.clone()) {
                Ok(line) => self.on_line(line, &mut out),
                Err(_) => out.report("untyped", &line),
            }
        }
        self.finish(out)
    }

    fn on_send_message(&mut self, id: &str, text: &str, join_active: bool) -> AdapterStep {
        let mut out = AdapterStep::default();
        if !join_active {
            self.model = Model::Unset;
        }
        let body = json!({ "id": native_message(id), "text": text });
        self.sending = Some(Sending {
            id: id.into(),
            stage: Stage::Posted,
            withdrawal: None,
        });
        let request = format!("{PROMPT}{id}");
        self.call(request, "POST", self.path("/prompt"), Some(body), &mut out);
        self.finish(out)
    }

    fn on_answer_permission(
        &mut self,
        id: &str,
        allow: bool,
        message: Option<&str>,
    ) -> AdapterStep {
        let mut out = AdapterStep::default();
        let Some(ask) = self.asks.remove(id) else {
            return out;
        };
        self.answered.insert(id.into());
        // Without a message a refusal ends the whole execution.
        let refusal = message.unwrap_or("The request was declined.");
        let below = format!("/api/session/{}", encoded(&ask.session_id));
        match (&ask.fields, allow) {
            // Never the answer that holds for longer than this one request.
            (None, _) => {
                let path = format!("{below}/permission/{}/reply", encoded(id));
                let body = match allow {
                    true => json!({ "decision": "once" }),
                    false => json!({ "decision": "reject", "message": refusal }),
                };
                let request = format!("{ANSWER}{path}");
                self.call(request, "POST", path, Some(body), &mut out);
            }
            (Some(fields), true) => {
                let path = format!("{below}/form/{}/reply", encoded(id));
                let body = json!({ "answer": form_answer(fields, message) });
                let request = format!("{ANSWER}{path}");
                self.call(request, "POST", path, Some(body), &mut out);
            }
            (Some(_), false) => {
                let path = format!("{below}/form/{}", encoded(id));
                let request = format!("{DISMISS}{path}");
                let path = format!("{path}?message={}", encoded(refusal));
                self.call(request, "DELETE", path, None, &mut out);
            }
        }
        out.events.push(HarnessEvent::PermissionClosed {
            id: id.into(),
            decision: if allow { "allow" } else { "deny" }.into(),
        });
        self.finish(out)
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let (Some(execution), Link::Ready) = (&mut self.execution, &self.link) {
            execution.interrupting = true;
            let path = self.path("/interrupt");
            self.call(format!("{NOTED}interrupt"), "POST", path, None, &mut out);
        }
        self.finish(out)
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let Some(owed) = self.owed.overdue(now_ms) {
            let failed = self.look.as_ref().and_then(|look| look.failed.as_ref());
            let why = match (&self.lost, failed) {
                (Some(lost), _) => format!("its events are lost: {lost}"),
                (None, Some(failed)) => format!("{owed} never came: {failed}"),
                (None, None) => format!("{owed} never came"),
            };
            self.give_up("protocol_changed", &why, &mut out);
        } else if let Some(look) = self.look.take_if(|look| look.failed.is_some()) {
            let (part, cursor) = (look.part, look.cursor.clone());
            self.look = Some(look);
            self.look_at(part, cursor, &mut out);
        }
        self.finish(out)
    }
}

fn native_message(id: &str) -> String {
    format!("{MESSAGE_PREFIX}{id}")
}

fn is_running(job: &Value) -> bool {
    text(job, "/status") == Some("running")
}

fn failure(error: &Value) -> Outcome {
    let kind = text(error, "/type").unwrap_or("unknown");
    let spent = QUOTA.split_whitespace().any(|quota| quota == kind);
    let reason = if spent { "out_of_quota" } else { kind };
    let detail = text(error, "/message").map(str::to_owned);
    Outcome::Failed(reason.into(), detail)
}

/// The message answers every question that takes words. One left out counts as unanswered.
fn form_answer(fields: &[Value], message: Option<&str>) -> Map<String, Value> {
    let Some(message) = message else {
        return Map::new();
    };
    let answer = |field: &Value| {
        let value = match text(field, "/type")? {
            "string" => json!(message),
            "multiselect" => json!([message]),
            _ => return None,
        };
        Some((text(field, "/key")?.to_owned(), value))
    };
    fields.iter().filter_map(answer).collect()
}

/// For one segment of a path, or a value in a query.
fn encoded(text: &str) -> String {
    let encode = |byte: u8| match byte {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
            char::from(byte).to_string()
        }
        _ => format!("%{byte:02X}"),
    };
    text.bytes().map(encode).collect()
}
