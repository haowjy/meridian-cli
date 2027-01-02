//! OpenCode, as `opencode serve --stdio`: HTTP requests, and one stream with the events of all its sessions.
//!
//! The stream repeats nothing after it was lost, so the engine then reads how things stand (`Look`), in several requests.
//! That counts only if no execution began or ended meanwhile, by an event or by the transcript, so that all replies are about
//! the same one. Otherwise it is thrown away and taken again. The transcript goes through the same functions as the
//! events, which tell everything by its ID, and so nothing twice.
//!
//! Events and replies come over two connections. Which came first is known by the session's log, whose numbers the events
//! carry and a look asks for, and never by OpenCode's IDs: they begin with a clock.

mod rest;
mod transcript;

pub use rest::{REST_LIMIT_MS, Rest, Said};

use crate::LaunchMode;
use crate::contract::{
    AdapterStep, ChatClient, CliAdapter, Connection, Harness, HarnessCapabilities, HttpFailure,
    HttpLine, HttpRequest, HttpServer, LaunchError, LaunchPlan, LaunchRequest, NewInstructions,
    Owed, Phase, Readiness, SessionMode, StreamState, Surroundings, Usage, cancelled,
    compaction_limit, failed, text, withdrawn,
};
use crate::events::{HarnessEvent, recorded_payload};
use crate::policy::{OpenCodeRule, Policy};
use crate::transcript::Conversations;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::PathBuf;

/// How long OpenCode may take over a request, over the start of a message's execution, and until it is known how things
/// stand.
const REPLY_LIMIT_MS: u64 = 120_000;
const INTERRUPT_LIMIT_MS: u64 = 30_000;

/// Our own requests' IDs. Those about a message end in its ID, and an answer's in the request's.
const OPEN: &str = "open";
const RULES: &str = "open:rules";
const INSTRUCTIONS: &str = "open:instructions";
const LEFTOVERS: &str = "open:leftovers";
const LEFTOVERS_AGAIN: &str = "open:leftovers-again";
const STALE_JOBS: &str = "open:jobs";
const NEWEST: &str = "open:newest";
const MODEL: &str = "model:";
const PROMPT: &str = "prompt:";
const ANSWER: &str = "answer:";
const INTERRUPT: &str = "interrupt:";
const LOOK: &str = "look:";
/// Of a request whose reply tells nothing: what it brings about is an event.
const NOTED: &str = "noted:";

/// Before the ID of every message of ours in OpenCode, so that a later process knows one left behind.
const MESSAGE_PREFIX: &str = "msg_meridian_";

/// What a finished job tells its conversation begins so.
const JOB_RESULT: &str = "<background-result";

/// It names a database in place of the usual one in the directory below that.
const DATABASE_VARIABLE: &str = "OPENCODE_DB";
const DATA_VARIABLE: &str = "XDG_DATA_HOME";
pub(crate) const PASSWORD_VARIABLE: &str = "OPENCODE_PASSWORD";
/// OpenCode sets them in what it runs, which may be the host.
pub(crate) const NESTED: [&str; 4] = [
    "OPENCODE",
    "OPENCODE_SESSION_ID",
    "OPENCODE_TERMINAL",
    PASSWORD_VARIABLE,
];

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
    session.moved session.permissions session.renamed session.revert.cleared session.revert.committed session.revert.staged session.shell.ended \
    session.shell.started session.skill.activated session.status session.step.first-token \
    session.step.streamed session.synthetic session.tool.durable \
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

    fn store(&self, cli: Surroundings) -> Option<PathBuf> {
        // Relative ones are to the directory below.
        let data = cli.set(DATA_VARIABLE);
        let data = data.unwrap_or_else(|| cli.home().join(".local").join("share"));
        let data = data.join("opencode");
        let own = Surroundings {
            directory: &data,
            ..cli
        };
        let set = own.set(DATABASE_VARIABLE);
        Some(set.unwrap_or_else(|| data.join("opencode.db")))
    }

    fn store_variables(&self) -> &'static [&'static str] {
        &[DATABASE_VARIABLE, DATA_VARIABLE]
    }

    fn conversations(&self) -> Option<&'static Conversations> {
        Some(&transcript::CONVERSATIONS)
    }

    fn session_variable(&self) -> Option<&'static str> {
        Some("OPENCODE_SESSION_ID")
    }

    fn capabilities(&self) -> HarnessCapabilities {
        HarnessCapabilities {
            forks_apart: false,
            can_join_mid_execution: true,
            supports_permissions: true,
            takes_skills: false,
            takes_extensions: false,
            needs_program: false,
            needs_whole_session_id: false,
            late_results_follow_the_screen: false,
            chat_client: ChatClient::ServersShim,
            closing_check: true,
            default_cache_lifetime_secs: None,
            new_instructions: NewInstructions::Added,
        }
    }

    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        let cli = self.name();
        let unsupported = |setting| Err(LaunchError::SettingUnsupported { cli, setting });
        match &request.model {
            None if request.policy.effort.is_some() => {
                return unsupported("an effort without a model");
            }
            Some(model) if provider_and_model(model).is_none() => {
                return unsupported("a model without its provider: provider/model");
            }
            _ => {}
        }
        let args = ["serve", "--stdio", "--port", "0"].map(OsString::from);
        let mut plan = LaunchPlan::new(self, request, "opencode", args.into(), None)?;
        plan.env_remove.extend(NESTED.map(OsString::from));
        plan.connection = Connection::Http(HttpServer {
            user: "opencode",
            password_variable: PASSWORD_VARIABLE,
            events: "/api/event",
        });
        Ok(plan)
    }

    fn asks(&self) -> bool {
        true
    }

    /// The TUI has no option for an effort.
    fn leaves_open(&self, policy: &Policy, mode: LaunchMode) -> Vec<String> {
        let effort = (mode == LaunchMode::NativeTui)
            .then(|| policy.effort.as_ref().map(|it| format!("the effort {it}")))
            .flatten();
        let any = |is_it: fn(&OpenCodeRule) -> bool| policy.opencode_rules.iter().any(is_it);
        let opened = any(|it| it.effect != "deny").then(|| {
            "what OpenCode's own settings deny, where the profile allows it or has it ask: the profile's rules count last"
                .to_owned()
        });
        let saved = any(|it| it.effect == "ask").then(|| {
            "a question of the profile's about what was saved as \"Always allow\" in this project"
                .to_owned()
        });
        let changed = any(|it| it.action == "shell" && it.resource != "*" && it.effect != "allow");
        let changed = changed.then(|| {
            "the profile's rules for single commands where a plugin changes the command first: OpenCode checks what the plugin made of it"
                .to_owned()
        });
        let limit = compaction_limit(policy);
        effort
            .into_iter()
            .chain(limit)
            .chain(opened)
            .chain(saved)
            .chain(changed)
            .collect()
    }

    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter> {
        Box::new(OpenCodeAdapter::new(request))
    }
}

/// Meridian's in a chat, as the model and the rules name it: the server (`tui/opencode/tool.rs`) and its one tool.
pub(crate) const TOOL: &str = "meridian-next-chat_meridian";

pub(crate) fn provider_and_model(model: &str) -> Option<(&str, &str)> {
    let (provider, model) = model.split_once('/')?;
    (!provider.is_empty() && !model.is_empty()).then_some((provider, model))
}

struct OpenCodeAdapter {
    request: LaunchRequest,
    link: Link,
    stream: Stream,
    session_id: String,
    directory: String,
    model: Model,
    sending: Option<Sending>,
    execution: Option<Execution>,
    /// The newest of the transcript from before this process.
    before: Option<String>,
    /// The end of the last execution that is told, by its ID in the transcript. Its event has the same with `evt_`.
    ended: Option<String>,
    /// The newest ending that a look found which was thrown away.
    found_ended: Option<String>,
    /// How far the log had come when the last look began, whose transcript then has all of that.
    looked: Option<u64>,
    /// How far the events that arrived have come in it.
    heard: Option<u64>,
    /// The last event couldn't be read.
    is_unreadable: bool,
    looks: u64,
    /// The sessions of its subagents, and theirs.
    subagents: BTreeSet<String>,
    subagent_tools: BTreeMap<String, Tools>,
    asks: BTreeMap<String, Ask>,
    /// The requests that are over. None opens again.
    closed: BTreeSet<String>,
    /// Jobs of an earlier process, which read as running for good.
    stale_jobs: BTreeSet<String>,
    jobs: BTreeSet<String>,
    /// What an execution is to come of: results in the inbox by their item there, and jobs that ended and whose result isn't
    /// there yet.
    results: BTreeSet<String>,
    /// What the last look found that may only have been passing.
    passing: Passing,
    /// Those that lay there for two looks. An interrupt took their wake-up back, and only the next message moves them.
    left: BTreeSet<String>,
    background_reported: bool,
    phase: Phase,
    interrupts: u64,
    /// The requests without a reply.
    unanswered: BTreeSet<String>,
    owed: Owed,
    /// How far the server is with ending all that runs in it, once that is asked.
    rest: Option<Rest>,
}

/// What of OpenCode's events the engine has.
enum Stream {
    /// None come, and why if they did before.
    Lost(Option<String>),
    /// All.
    Level,
    Looks(Look),
    /// Not all, and why. A look follows at the next tick.
    Missed(String),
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
    /// The last request to interrupt it, and whether the server has it.
    interrupt: Option<(String, bool)>,
    /// By assistant message, whether it is reasoning, and its place among the parts of that kind.
    parts: BTreeMap<(String, bool, u64), Part>,
    /// By assistant message and call.
    tools: Tools,
    counted: BTreeSet<String>,
    /// The texts of the last assistant message that had any.
    answer: (String, BTreeMap<u64, String>),
    /// A part of the execution that couldn't be read.
    changed: Option<&'static str>,
}

#[derive(Default)]
struct Part {
    told: String,
    /// The model is asked again, so it may begin once more. A look may have told that already, and only the whole says so.
    anew: bool,
    /// How much this stream has brought. Absent when it was open before the stream was: a piece doesn't say
    /// where it belongs.
    heard: Option<usize>,
}

struct Tool {
    name: String,
    started: bool,
    ended: bool,
}

type Tools = BTreeMap<(String, String), Tool>;

enum ToolStage {
    Reading,
    Called,
    Ended { is_error: bool },
}

impl ToolStage {
    fn of(kind: &str) -> Option<Self> {
        Some(match kind {
            "session.tool.input.started" => Self::Reading,
            "session.tool.called" => Self::Called,
            "session.tool.success" => Self::Ended { is_error: false },
            "session.tool.failed" => Self::Ended { is_error: true },
            _ => return None,
        })
    }
}

struct Ask {
    session_id: String,
    /// Of a form, its fields.
    fields: Option<Vec<Value>>,
    /// The answer that is on its way.
    given: Option<bool>,
    tool_id: Option<String>,
}

/// How the server is found between two of its own steps, or for good. The next look tells which.
#[derive(Default)]
struct Passing {
    /// Our session was active without a sign of an execution: one ends or begins, or runs.
    active: bool,
    /// It was idle, and these waited: an execution is about to come of them, or never will.
    results: BTreeSet<String>,
}

/// What a look asks for, in this order. All that the log had is in what is read after. A job's result goes from the jobs to
/// the inbox and on to an execution, so none is missed on its way. And an execution that isn't active any more has ended in
/// the transcript.
const LOOK_PARTS: [&str; 7] = [
    "log",
    "jobs",
    "inbox",
    "active",
    "permissions",
    "forms",
    "transcript",
];

/// How things stand, read piece by piece.
struct Look {
    /// How far the log had come at its start.
    since: Option<u64>,
    /// Our session is active.
    active: bool,
    active_children: BTreeSet<String>,
    /// By part, but for those two. The transcript is newest first.
    found: BTreeMap<&'static str, Vec<Value>>,
    /// What came meanwhile. In one that counts, that is only of the running execution and its requests.
    held: Vec<Value>,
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

    fn said(&self) -> Said<'_> {
        match self {
            Self::Status(status, body) => Said::of(*status, body),
            Self::Failed(..) => Said::Unknown,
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
            stream: Stream::Lost(None),
            session_id: String::new(),
            directory: String::new(),
            model: Model::Unset,
            sending: None,
            execution: None,
            before: None,
            ended: None,
            found_ended: None,
            looked: None,
            heard: None,
            is_unreadable: false,
            looks: 0,
            subagents: BTreeSet::new(),
            subagent_tools: BTreeMap::new(),
            asks: BTreeMap::new(),
            closed: BTreeSet::new(),
            stale_jobs: BTreeSet::new(),
            jobs: BTreeSet::new(),
            results: BTreeSet::new(),
            passing: Passing::default(),
            left: BTreeSet::new(),
            background_reported: false,
            phase: Phase::default(),
            interrupts: 0,
            unanswered: BTreeSet::new(),
            owed: Owed::default(),
            rest: None,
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
        let request = HttpRequest {
            id: id.into(),
            method: method.into(),
            path: path.into(),
            body,
        };
        self.send(vec![request], out);
    }

    fn send(&mut self, requests: Vec<HttpRequest>, out: &mut AdapterStep) {
        for request in requests {
            self.unanswered.insert(request.id.clone());
            out.write(json!(request));
        }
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
                StreamState::Lost => {
                    self.miss();
                    self.stream = Stream::Lost(Some(it.detail.unwrap_or_default()));
                }
                // `server.connected` follows.
                StreamState::Open => {}
            },
            HttpLine::Event { event } if text(&event, "/type").is_none() => {
                // Whatever it was won't come again, as after a lost stream.
                out.report("unreadable", &event);
                let why = "it says nothing that can be read";
                if std::mem::replace(&mut self.is_unreadable, true) {
                    self.give_up("protocol_changed", why, out);
                } else if let Link::Ready = self.link {
                    self.look_again(why);
                }
            }
            HttpLine::Event { event } => {
                if text(&event, "/type") != Some("server.connected") {
                    self.is_unreadable = false;
                    return self.on_heard(event, out);
                }
                self.stream = Stream::Level;
                match self.link {
                    Link::Ready => self.look(out),
                    Link::Awaited => self.open(out),
                    _ => {}
                }
            }
        }
    }

    fn on_heard(&mut self, event: Value, out: &mut AdapterStep) {
        match &mut self.stream {
            Stream::Looks(look) => look.held.push(event),
            Stream::Missed(_) if text(&event, "/type") != Some("session.created") => {
                self.pass(&event);
            }
            _ => self.on_event(&event, out),
        }
    }

    /// Where it is in the session's log. Not all events are in it, and a subagent's are in its own.
    fn place(&self, event: &Value) -> Option<u64> {
        let durable = &event["durable"];
        let is_ours = text(durable, "/aggregateID") == Some(&self.session_id);
        durable["seq"].as_u64().filter(|_| is_ours)
    }

    fn pass(&mut self, event: &Value) {
        self.heard = self.place(event).or(self.heard);
    }

    /// Something of the stream is missing.
    fn miss(&mut self) {
        if let Some(execution) = &mut self.execution {
            for part in execution.parts.values_mut() {
                part.heard = None;
            }
        }
    }

    /// Also instead of the look that is under way.
    fn look_again(&mut self, why: impl Into<String>) {
        self.miss();
        if let Stream::Looks(look) = &mut self.stream {
            for event in std::mem::take(&mut look.held) {
                self.pass(&event);
            }
        }
        self.stream = Stream::Missed(why.into());
    }

    fn is_level(&self) -> bool {
        matches!(self.stream, Stream::Level)
    }

    fn set_model(&mut self, message: &str, out: &mut AdapterStep) {
        let named = self.request.model.as_deref();
        let Some((provider, model)) = named.and_then(provider_and_model) else {
            return;
        };
        let mut model = json!({ "providerID": provider, "id": model });
        if let Some(effort) = &self.request.policy.effort {
            model["variant"] = json!(effort);
        }
        self.model = Model::Setting;
        let (request, path) = (format!("{MODEL}{message}"), self.path("/model"));
        self.call(request, "POST", path, Some(json!({ "model": model })), out);
    }

    fn open(&mut self, out: &mut AdapterStep) {
        self.link = Link::Opening;
        self.open_session(out);
    }

    fn open_session(&mut self, out: &mut AdapterStep) {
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
        if id.starts_with(rest::REST) {
            return self.on_rest(id, reply, out);
        }
        if let Link::Broken(_) = self.link {
            return;
        }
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
        if let Some(asked) = id.strip_prefix(ANSWER) {
            return self.on_answered(asked, reply, out);
        }
        if let Some(execution) = &mut self.execution
            && let Some((request, is_taken)) = &mut execution.interrupt
            && request == id
        {
            // Also where it says that it interrupted nothing: then the execution is ending already.
            *is_taken = matches!(reply, Reply::Status(200, _));
            if !*is_taken {
                self.look(out);
            }
        }
    }

    fn on_answered(&mut self, id: &str, reply: &Reply, out: &mut AdapterStep) {
        // An event may have told already that it is over.
        let Some(ask) = self.asks.get_mut(id) else {
            return;
        };
        match reply {
            Reply::Status(200 | 204, body) if !body.is_string() => self.close_ask(id, out),
            // Somebody else was first, or nothing waits for it any more.
            Reply::Status(404 | 409, body) if !body.is_string() => {
                ask.given = None;
                self.close_ask(id, out);
            }
            // Only a form has answers that OpenCode finds wrong. It waits on until it gets one or is dismissed.
            Reply::Status(400, _) if ask.fields.is_some() && ask.given == Some(true) => {
                ask.given = None;
                out.refused_answers.push(id.into());
            }
            _ => {
                let why = format!("an answer wasn't taken: {}", reply.describe());
                self.give_up("protocol_changed", &why, out);
            }
        }
    }

    fn on_opening(&mut self, id: &str, reply: &Reply, out: &mut AdapterStep) {
        if id == OPEN {
            return self.on_session(reply, out);
        }
        if id == RULES {
            if let Reply::Status(204, _) = reply {
                return self.go_on(out);
            }
            let why = format!(
                "the rules for its tools weren't taken: {}",
                reply.describe()
            );
            return self.give_up("handshake_failed", &why, out);
        }
        if id == INSTRUCTIONS {
            return match reply {
                Reply::Status(204, _) => {
                    self.ready(out);
                    if self.request.instructions_changed {
                        out.events.push(HarnessEvent::InstructionsHeld {
                            native_id: self.session_id.clone(),
                            name: self.request.instructions_name.clone(),
                            told_by: None,
                        });
                    }
                }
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
                    let path = jobs_path(&self.session_id);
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
                self.instruct(out);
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
        // A session keeps its rules, and a fork has its parent's.
        let held = reply.data().map(|data| &data["permissions"]);
        let policy = &self.request.policy;
        let Some(ask) = set_rules(&self.session_id, held, policy, RULES.into()) else {
            return self.go_on(out);
        };
        self.send(vec![ask], out);
    }

    fn go_on(&mut self, out: &mut AdapterStep) {
        match &self.request.mode {
            SessionMode::Fresh => self.instruct(out),
            _ => self.call(LEFTOVERS, "GET", self.path("/inbox"), None, out),
        }
    }

    /// Put our instructions into the session, unless it has them.
    fn instruct(&mut self, out: &mut AdapterStep) {
        let request = &self.request;
        let is_new = matches!(request.mode, SessionMode::Fresh);
        let ours = request.system_prompt.as_deref();
        if !(request.instructions_changed || is_new && ours.is_some()) {
            return self.ready(out);
        }
        let ask = instructions(&self.session_id, ours, INSTRUCTIONS.into());
        self.send(vec![ask], out);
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
                // The server may have it only now, after a part of the look that is under way.
                if let Stream::Looks(_) = self.stream {
                    self.look_again("what became of a message isn't known");
                }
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
        self.pass(event);
        if self.place(event).is_some_and(|it| Some(it) <= self.looked) {
            return;
        }
        let kind = text(event, "/type").unwrap_or("untyped");
        let data = &event["data"];
        match kind {
            "permission.asked" => return self.on_asked(data, false, out),
            "form.created" => return self.on_asked(&data["form"], true, out),
            "permission.replied" | "form.replied" | "form.cancelled" => {
                let id = text(data, "/requestID").or(text(data, "/id"));
                return self.close_ask(id.unwrap_or_default(), out);
            }
            "experimental.job.updated" => return self.on_job(&data["info"], false),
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
            if let Some(id) = session_id.filter(|id| self.subagents.contains(*id)) {
                if let Some(stage) = ToolStage::of(kind) {
                    let tools = self.subagent_tools.entry(id.into()).or_default();
                    Self::on_tool_event(tools, stage, data, Some(id), out);
                } else if of_execution {
                    self.subagent_tools.remove(id);
                }
            }
            if let Some(id) = session_id
                && of_execution
                && kind != "session.execution.started"
            {
                let id = id.to_owned();
                self.withdraw_asks(|_, ask| ask.session_id == id, out);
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
        let marker = event_id(event).map(|id| format!("msg_{id}"));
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
                self.results.remove(id);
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
            }
            "session.retry.scheduled" => {
                // Under the same ID, unless something came of it.
                if let Some(execution) = &mut self.execution {
                    let parts = execution.parts.iter_mut();
                    for (_, part) in parts.filter(|((of, ..), _)| of == message) {
                        part.anew = true;
                    }
                }
            }
            "session.step.ended" | "session.step.failed" => {
                self.count(message, &data["tokens"], out);
            }
            "session.text.started" | "session.reasoning.started" => {
                if let (Some(place), Some(execution)) = (place, &mut self.execution) {
                    let part = (message.into(), reasoning, place);
                    let part = execution.parts.entry(part).or_default();
                    part.heard = (!part.anew).then_some(0);
                }
            }
            "session.text.delta" | "session.reasoning.delta" => {
                let piece = text(data, "/delta").unwrap_or_default();
                if let (Some(place), Some(execution)) = (place, &mut self.execution)
                    && let Some(part) = execution.parts.get_mut(&(message.into(), reasoning, place))
                    && let Some(heard) = &mut part.heard
                {
                    let new = piece.get(part.told.len().saturating_sub(*heard)..);
                    out.stream(new, reasoning);
                    part.told += new.unwrap_or_default();
                    *heard += piece.len();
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
            kind if let Some(stage) = ToolStage::of(kind) => {
                if let Some(execution) = &mut self.execution {
                    Self::on_tool_event(&mut execution.tools, stage, data, None, out);
                }
            }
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
        self.results.remove(native_id);
        self.enter(out);
        if !self.is_sent_message(native_id) {
            return;
        }
        if let (Some(Sending { id, .. }), Some(execution)) =
            (self.sending.take(), &mut self.execution)
        {
            let message_ids = vec![id];
            let saved = message_ids.clone();
            let joins = std::mem::replace(&mut execution.announced, true);
            out.events.push(match joins {
                true => HarnessEvent::ExecutionJoined { message_ids },
                false => HarnessEvent::ExecutionStarted { message_ids },
            });
            out.saved(saved);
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
        if part.anew && !whole.starts_with(&part.told) {
            *part = Part::default();
        }
        let new = whole.get(part.told.len()..);
        out.stream(new, reasoning);
        part.told += new.unwrap_or_default();
        if !reasoning && !whole.is_empty() {
            let (of, texts) = &mut execution.answer;
            if of != message {
                *of = message.into();
                texts.clear();
            }
            texts.insert(place, whole.into());
        }
    }

    fn on_tool_event(
        tools: &mut Tools,
        stage: ToolStage,
        call: &Value,
        subagent: Option<&str>,
        out: &mut AdapterStep,
    ) {
        let Some(message) = text(call, "/assistantMessageID") else {
            return;
        };
        Self::report_tool(tools, message, call, call, stage, subagent, out);
    }

    fn report_tool(
        tools: &mut Tools,
        message: &str,
        call: &Value,
        payload: &Value,
        stage: ToolStage,
        subagent: Option<&str>,
        out: &mut AdapterStep,
    ) {
        let Some(id) = text(call, "/id") else {
            return;
        };
        let tool = tools
            .entry((message.into(), id.into()))
            .or_insert_with(|| Tool {
                name: text(call, "/name").unwrap_or("tool").into(),
                started: false,
                ended: false,
            });
        if !matches!(stage, ToolStage::Reading) && !std::mem::replace(&mut tool.started, true) {
            out.events.push(HarnessEvent::ToolStart {
                id: id.into(),
                name: tool.name.clone(),
                subagent: subagent.map(str::to_owned),
                input: payload.get("input").cloned(),
            });
        }
        if let ToolStage::Ended { is_error } = stage
            && !std::mem::replace(&mut tool.ended, true)
        {
            let result = if is_error {
                payload.get("error").cloned()
            } else {
                payload.get("content").map(recorded_payload)
            };
            let is_error = is_error
                || payload
                    .pointer("/metadata/exit")
                    .and_then(Value::as_i64)
                    .is_some_and(|code| code != 0);
            out.events.push(HarnessEvent::ToolEnd {
                id: id.into(),
                name: tool.name.clone(),
                is_error,
                subagent: subagent.map(str::to_owned),
                result,
            });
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
        if marker.is_none() {
            let why = "an ending without its ID";
            return self.give_up("protocol_changed", why, out);
        }
        self.ended = marker;
        self.end_execution(outcome, out);
    }

    fn end_execution(&mut self, outcome: Outcome, out: &mut AdapterStep) {
        let execution = self.execution.take().filter(|it| it.announced);
        // An interrupt keeps OpenCode from starting what waits, also where the execution was about to succeed.
        let is_interrupted = execution.as_ref().is_some_and(|it| it.interrupt.is_some());
        if is_interrupted || !matches!(outcome, Outcome::Succeeded) {
            let why = match &outcome {
                // It never got as far as taking the message.
                Outcome::Failed(reason, detail) if execution.is_none() => {
                    let detail = detail.as_deref().unwrap_or("OpenCode doesn't say why");
                    Withdrawal::Fail(format!("{reason}: {detail}"))
                }
                _ => Withdrawal::SendAgain,
            };
            self.withdraw_sent(why, out);
        }
        let session_id = self.session_id.clone();
        self.withdraw_asks(|_, ask| ask.session_id == session_id, out);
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
            // Its first tag names the job.
            let tag = words.split('>').next().unwrap_or_default();
            let is_other = |job: &String| !tag.contains(&format!("\"{job}\""));
            self.jobs.retain(is_other);
            self.results.retain(is_other);
            self.results.insert(id.into());
        }
    }

    /// One in the list that has ended is there until its result is in the inbox.
    fn on_job(&mut self, job: &Value, is_listed: bool) {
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
            // A subagent may run again as the same.
            self.results.remove(id);
            self.left.remove(id);
            self.jobs.insert(id.into());
        } else if self.jobs.remove(id) || is_listed {
            self.results.insert(id.into());
        }
    }

    /// A request that an event tells of.
    fn on_asked(&mut self, asked: &Value, is_form: bool, out: &mut AdapterStep) {
        let is_known = |id| self.asks.contains_key(id) || self.closed.contains(id);
        if self.heard < self.looked && !text(asked, "/id").is_some_and(is_known) {
            // The end of what asks may be in what the last look had already. No number says so, but its list will.
            return self.look(out);
        }
        self.on_ask(asked, is_form, out);
    }

    /// An MCP server's form belongs to no session.
    fn on_ask(&mut self, asked: &Value, is_form: bool, out: &mut AdapterStep) {
        let (Some(id), Some(session_id)) = (text(asked, "/id"), text(asked, "/sessionID")) else {
            let why = "a permission request without its ID or session";
            return self.give_up("protocol_changed", why, out);
        };
        if !(self.is_family(session_id) || session_id == "global")
            || self.asks.contains_key(id)
            || self.closed.contains(id)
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
            summary: asked_about(asked),
        });
        let fields = asked["fields"].as_array().cloned().unwrap_or_default();
        let ask = Ask {
            session_id: session_id.into(),
            fields: is_form.then_some(fields),
            given: None,
            tool_id: text(asked, "/source/id").map(str::to_owned),
        };
        self.asks.insert(id.into(), ask);
    }

    /// It has its answer: ours, if one is on its way.
    fn close_ask(&mut self, id: &str, out: &mut AdapterStep) {
        self.closed.insert(id.into());
        if let Some(ask) = self.asks.remove(id) {
            out.events.push(match ask.given {
                None => withdrawn(id),
                Some(allow) => HarnessEvent::PermissionClosed {
                    id: id.into(),
                    decision: if allow { "allow" } else { "deny" }.into(),
                    tool_id: ask.tool_id,
                },
            });
        }
    }

    fn withdraw_asks(&mut self, gone: impl Fn(&str, &Ask) -> bool, out: &mut AdapterStep) {
        let gone = self.asks.extract_if(.., |id, ask| gone(id, ask));
        for (id, _) in gone {
            out.events.push(withdrawn(&id));
            self.closed.insert(id);
        }
    }

    /// Find out how things stand. Without the stream it would be out of date at once, so it waits for that.
    fn look(&mut self, out: &mut AdapterStep) {
        if !matches!(self.stream, Stream::Level | Stream::Missed(_)) {
            return;
        }
        self.looks += 1;
        self.stream = Stream::Looks(Look {
            since: None,
            active: false,
            active_children: BTreeSet::new(),
            found: BTreeMap::new(),
            held: Vec::new(),
        });
        self.look_at(LOOK_PARTS[0], None, out);
    }

    fn look_at(&mut self, part: &str, cursor: Option<&str>, out: &mut AdapterStep) {
        let in_directory = format!("location%5Bdirectory%5D={}", encoded(&self.directory));
        let path = match part {
            // After more than there can be, since it is only asked how far it is.
            "log" => format!(
                "/api/experimental/session/{}/log?after={}",
                encoded(&self.session_id),
                (1_u64 << 53) - 1
            ),
            "active" => "/api/session/active".into(),
            "inbox" => self.path("/inbox"),
            "jobs" => jobs_path(&self.session_id),
            // Those of subagents too.
            "permissions" => format!("/api/permission/request?{in_directory}"),
            "forms" => format!("/api/form?{in_directory}"),
            _ => {
                let cursor = cursor.map(|cursor| format!("&cursor={}", encoded(cursor)));
                let cursor = cursor.unwrap_or_default();
                self.path(&format!("/message?limit={PAGE}{cursor}"))
            }
        };
        self.call(
            format!("{LOOK}{}:{part}", self.looks),
            "GET",
            path,
            None,
            out,
        );
    }

    fn on_looked(&mut self, looked: &str, reply: &Reply, out: &mut AdapterStep) {
        let part = looked.strip_prefix(&format!("{}:", self.looks));
        let at = LOOK_PARTS.iter().position(|it| Some(*it) == part);
        let (Stream::Looks(look), Some(at)) = (&mut self.stream, at) else {
            return;
        };
        let part = LOOK_PARTS[at];
        if let Reply::Failed(..) | Reply::Status(408 | 429 | 500..=599, _) = reply {
            return self.look_again(reply.describe());
        }
        let synced = |events: &Vec<Value>| {
            let mut synced = events.iter();
            let synced = synced.find(|it| text(it, "/type") == Some("log.synced"));
            synced.and_then(|it| it["seq"].as_u64())
        };
        let items = match (part, reply, reply.data()) {
            ("log", Reply::Status(200, Value::Array(events)), _) if synced(events).is_some() => {
                look.since = synced(events);
                &Vec::new()
            }
            ("active", _, Some(Value::Object(active))) => {
                look.active = active.contains_key(&self.session_id);
                look.active_children = self
                    .subagent_tools
                    .keys()
                    .filter(|id| active.contains_key(*id))
                    .cloned()
                    .collect();
                &Vec::new()
            }
            (_, _, Some(Value::Array(items))) if part != "active" => items,
            _ => {
                let why = format!("{part}: {}", reply.describe());
                return self.give_up("protocol_changed", &why, out);
            }
        };
        // What can't be read isn't the same as what isn't there.
        let readable = |item: &Value| {
            text(item, "/id").is_some() && (part != "transcript" || text(item, "/type").is_some())
        };
        if !items.iter().all(readable) {
            let why = format!("an item of the {part} without its ID or type");
            return self.give_up("protocol_changed", &why, out);
        }
        let Some(next) = LOOK_PARTS.get(at + 1) else {
            return self.on_page(items, reply, out);
        };
        look.found.insert(part, items.clone());
        self.look_at(next, None, out);
    }

    /// A page of the transcript.
    fn on_page(&mut self, page: &[Value], reply: &Reply, out: &mut AdapterStep) {
        let Stream::Looks(look) = &mut self.stream else {
            return;
        };
        let old = self.ended.as_deref().or(self.before.as_deref());
        let is_old = |it: &Value| old.is_some() && text(it, "/id") == old;
        let new = page.iter().position(is_old);
        let is_all_new = new.is_none();
        let transcript = look.found.entry("transcript").or_default();
        transcript.extend_from_slice(&page[..new.unwrap_or(page.len())]);
        if is_all_new && page.len() == PAGE {
            let next = match reply {
                Reply::Status(_, body) => text(body, "/cursor/next"),
                Reply::Failed(..) => None,
            };
            if next.is_some() {
                return self.look_at("transcript", next, out);
            }
        }
        if is_all_new && old.is_some() {
            let why = "the transcript doesn't have what was told of it before";
            return self.give_up("protocol_changed", why, out);
        }
        let Stream::Looks(look) = std::mem::replace(&mut self.stream, Stream::Level) else {
            return;
        };
        let before = std::mem::take(&mut self.passing);
        match self.is_outdated(&look) {
            true => self.look_again("an execution began or ended"),
            false => self.settle(look, &before, out),
        }
    }

    /// Whether an execution began or ended during the look, by the events or by the transcript.
    fn is_outdated(&mut self, look: &Look) -> bool {
        let is_turn = |event: &Value| {
            let kind = text(event, "/type").unwrap_or_default();
            let of = text(event, "/data/sessionID");
            kind.starts_with("session.execution.")
                && of.is_none_or(|of| of == self.session_id)
                && self.place(event).is_none_or(|it| Some(it) > look.since)
        };
        if look.held.iter().any(is_turn) {
            return true;
        }
        let is_ending = |it: &&Value| text(it, "/type") == Some("idle");
        let transcript = &look.found["transcript"];
        let ending = transcript.iter().find(is_ending);
        let ending = ending.and_then(|it| text(it, "/id")).map(str::to_owned);
        if ending.is_some() && ending != self.found_ended {
            // Nothing says when it was. If the next look finds the same, it was before that.
            self.found_ended = ending;
            return true;
        }
        let mut since = transcript.iter().take_while(|it| !is_ending(it));
        let runs = since.any(|it| self.is_of_execution(it));
        // Without an ending, those are of the execution that is known.
        runs && !look.active && (ending.is_some() || self.execution.is_none())
    }

    /// Whether only an execution puts this into the transcript.
    fn is_of_execution(&self, message: &Value) -> bool {
        let kind = text(message, "/type").unwrap_or_default();
        matches!(kind, "user" | "synthetic" | "assistant")
            || self.is_sent_message(text(message, "/id").unwrap_or_default())
    }

    /// Tell what a look found: first what became of the execution that is known, then the later ones, then what the last one
    /// asks for, and at the end what came meanwhile.
    fn settle(&mut self, look: Look, before: &Passing, out: &mut AdapterStep) {
        self.looked = look.since;
        self.subagent_tools
            .retain(|id, _| look.active_children.contains(id));
        self.results.clear();
        self.jobs.clear();
        for job in &look.found["jobs"] {
            self.on_job(job, true);
        }
        for item in &look.found["inbox"] {
            self.on_inbox_item(text(item, "/id"), text(item, "/payload/text"), item);
        }
        for message in look.found["transcript"].iter().rev() {
            self.on_transcript(message, out);
        }
        if !look.active && self.execution.is_some() {
            let detail = Some("OpenCode: an execution ended without a sign of it".into());
            self.end_execution(Outcome::Failed("protocol_changed".into(), detail), out);
        }
        let requests = [("permissions", false), ("forms", true)];
        let requests = requests.map(|(part, is_form)| (&look.found[part], is_form));
        let is_open = |id: &str| {
            let mut open = requests.iter().flat_map(|(asked, _)| *asked);
            open.any(|it| text(it, "/id") == Some(id))
        };
        self.withdraw_asks(|id, _| !is_open(id), out);
        for (asked, is_form) in requests {
            for asked in asked {
                self.on_ask(asked, is_form, out);
            }
        }
        for event in &look.held {
            self.on_event(event, out);
        }
        if let Link::Broken(_) = self.link {
            return;
        }
        self.settle_sent(&look.found["inbox"], out);
        if self.is_level() {
            self.settle_passing(look.active, before, out);
        }
    }

    fn settle_passing(&mut self, active: bool, before: &Passing, out: &mut AdapterStep) {
        if active && before.active {
            self.enter(out);
        }
        if self.execution.is_some() {
            return;
        }
        if !active {
            self.left
                .extend(self.results.intersection(&before.results).cloned());
            self.results.retain(|it| !self.left.contains(it));
        }
        if active || !self.results.is_empty() {
            let results = self.results.clone();
            self.passing = Passing { active, results };
            self.look_again("it is between two steps");
        }
    }

    /// No execution has taken the message being sent, and this is what waits for one.
    fn settle_sent(&mut self, inbox: &[Value], out: &mut AdapterStep) {
        let Some(Sending {
            id,
            stage,
            withdrawal,
        }) = &mut self.sending
        else {
            return;
        };
        let native_id = native_message(id);
        if inbox.iter().any(|it| text(it, "/id") == Some(&native_id)) {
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
    }

    fn on_transcript(&mut self, message: &Value, out: &mut AdapterStep) {
        let id = text(message, "/id").unwrap_or_default();
        if self.is_sent_message(id) {
            return self.on_delivered(Some(id), out);
        }
        match text(message, "/type").unwrap_or("untyped") {
            "user" | "synthetic" => self.on_delivered(Some(id), out),
            "assistant" => {
                self.announce(out);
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
                        "tool" => {
                            if let Some(execution) = &mut self.execution {
                                let state = &part["state"];
                                let stage = match text(state, "/status") {
                                    Some("pending") => ToolStage::Reading,
                                    Some("completed") => ToolStage::Ended { is_error: false },
                                    Some("error") => ToolStage::Ended { is_error: true },
                                    _ => ToolStage::Called,
                                };
                                Self::report_tool(
                                    &mut execution.tools,
                                    id,
                                    part,
                                    state,
                                    stage,
                                    None,
                                    out,
                                );
                            }
                        }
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

    /// Ends all that runs in this server, which is ours alone, before the server is ended.
    fn bring_to_rest(&mut self, out: &mut AdapterStep) {
        if self.rest.is_none() {
            self.withdraw_sent(Withdrawal::SendAgain, out);
            let (rest, asks) = Rest::begin(vec![self.session_id.clone()]);
            self.rest = Some(rest);
            self.send(asks, out);
        }
    }

    fn on_rest(&mut self, id: &str, reply: &Reply, out: &mut AdapterStep) {
        let Some(rest) = self.rest.as_mut().filter(|it| !it.is_over()) else {
            return;
        };
        let asks = rest.on_reply(id, reply.said(), self.sending.is_some());
        if rest.is_over() {
            self.at_rest(out);
        }
        self.send(asks, out);
    }

    fn at_rest(&mut self, out: &mut AdapterStep) {
        if let Some(rest) = &mut self.rest {
            rest.give_up();
        }
        // One that is being closed is ended by the host, once nothing holds it open.
        out.request_signal_interrupt |= matches!(self.link, Link::Broken(_));
    }

    /// End the execution as failed and take nothing more from this process.
    fn give_up(&mut self, reason: &str, detail: &str, out: &mut AdapterStep) {
        let broken = format!("{reason}: {detail}");
        if let Some(Sending { id, .. }) = self.sending.take() {
            out.events.push(HarnessEvent::MessageUnknown { id });
        }
        self.withdraw_asks(|_, _| true, out);
        if self.execution.take().is_some_and(|it| it.announced) {
            let ending = failed(reason, Some(format!("OpenCode: {detail}")));
            out.events.push(ending);
        }
        self.model = Model::Unset;
        self.jobs.clear();
        self.results.clear();
        let was_ready = matches!(self.link, Link::Ready);
        self.link = Link::Broken(broken);
        if self.rest.is_none() && was_ready {
            self.bring_to_rest(out);
        } else if !self.holds_open() {
            self.at_rest(out);
        }
    }

    fn has_background(&self) -> bool {
        !self.jobs.is_empty() || !self.results.is_empty()
    }

    fn report_background(&mut self, out: &mut AdapterStep) {
        let running = self.has_background();
        if std::mem::replace(&mut self.background_reported, running) != running {
            out.events.push(HarnessEvent::BackgroundChanged { running });
        }
    }

    fn owes(&self) -> Vec<(String, u64)> {
        if self.holds_open() {
            return vec![("the end of all that runs".into(), REST_LIMIT_MS)];
        }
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
            Link::Ready => !self.is_level(),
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
        if self
            .execution
            .as_ref()
            .is_some_and(|it| it.interrupt.is_some())
        {
            owed.push((
                "the end of an interrupted execution".into(),
                INTERRUPT_LIMIT_MS,
            ));
        }
        owed
    }

    fn finish(&mut self, mut out: AdapterStep) -> AdapterStep {
        if self.sending.is_none() && self.execution.is_some() {
            // Whether it carries that message was open only while there was one.
            self.announce(&mut out);
        }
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
            Link::Ready if !self.is_level() => Readiness::Behind,
            Link::Ready if has_model => Readiness::Ready,
            _ => Readiness::NotYet,
        }
    }

    fn on_message_waiting(&mut self, id: &str) -> AdapterStep {
        let mut out = AdapterStep::default();
        match self.link {
            Link::New if self.is_level() => self.open(&mut out),
            Link::New => self.link = Link::Awaited,
            Link::Ready if self.is_level() => match &self.model {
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
        let is_broken = matches!(self.link, Link::Broken(_));
        if (!is_broken || self.holds_open())
            && let Some(line) = out.parse(line)
        {
            match serde_json::from_value(line.clone()) {
                // Of a broken one only what tells whether it is at rest.
                Ok(HttpLine::Event { .. } | HttpLine::Stream(_)) if is_broken => {}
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
        let Some(ask) = self.asks.get_mut(id).filter(|it| it.given.is_none()) else {
            return out;
        };
        ask.given = Some(allow);
        // Without a message a refusal ends the whole execution.
        let refusal = message.unwrap_or("The request was declined.");
        let below = format!("/api/session/{}", encoded(&ask.session_id));
        let (method, path, body) = match (&ask.fields, allow) {
            // Never the answer that holds for longer than this one request.
            (None, _) => {
                let path = format!("{below}/permission/{}/reply", encoded(id));
                let body = match allow {
                    true => json!({ "decision": "once" }),
                    false => json!({ "decision": "reject", "message": refusal }),
                };
                ("POST", path, Some(body))
            }
            (Some(fields), true) => {
                let path = format!("{below}/form/{}/reply", encoded(id));
                let body = json!({ "answer": form_answer(fields, message) });
                ("POST", path, Some(body))
            }
            (Some(_), false) => {
                let (id, refusal) = (encoded(id), encoded(refusal));
                let path = format!("{below}/form/{id}?message={refusal}");
                ("DELETE", path, None)
            }
        };
        self.call(format!("{ANSWER}{id}"), method, path, body, &mut out);
        self.finish(out)
    }

    fn on_interrupt(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        if let (Some(execution), Link::Ready) = (&mut self.execution, &self.link)
            && !matches!(execution.interrupt, Some((_, true)))
        {
            self.interrupts += 1;
            let request = format!("{INTERRUPT}{}", self.interrupts);
            execution.interrupt = Some((request.clone(), false));
            self.call(request, "POST", self.path("/interrupt"), None, &mut out);
        }
        self.finish(out)
    }

    fn on_close(&mut self) -> AdapterStep {
        let mut out = AdapterStep::default();
        // Before it is ready no execution was asked for.
        if let Link::Ready = self.link {
            self.bring_to_rest(&mut out);
        }
        self.finish(out)
    }

    fn holds_open(&self) -> bool {
        self.rest.as_ref().is_some_and(|it| !it.is_over())
    }

    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        let mut out = AdapterStep::default();
        let overdue = self.owed.overdue(now_ms);
        if self.holds_open() {
            if let Some(owed) = overdue {
                let why = format!("{owed} never came, so a bare OpenCode may run it on");
                out.report("session.interrupt", &json!(why));
                self.at_rest(&mut out);
            } else if let Some(rest) = &mut self.rest {
                let asks = rest.tick();
                self.send(asks, &mut out);
            }
        } else if let Some(owed) = overdue {
            let why = match &self.stream {
                Stream::Lost(Some(lost)) => format!("its events are lost: {lost}"),
                Stream::Missed(why) => format!("{owed} never came: {why}"),
                _ => format!("{owed} never came"),
            };
            self.give_up("protocol_changed", &why, &mut out);
        } else if let Stream::Missed(_) = self.stream {
            self.look(&mut out);
        } else if self.execution.is_none() && !self.results.is_empty() {
            // Mostly the execution begins before the next tick.
            self.look(&mut out);
        }
        self.finish(out)
    }
}

/// Without its prefix.
fn event_id(event: &Value) -> Option<&str> {
    text(event, "/id")?.strip_prefix("evt_")
}

fn native_message(id: &str) -> String {
    format!("{MESSAGE_PREFIX}{id}")
}

/// The commands, files or addresses that a permission is asked for. A form has none.
fn asked_about(asked: &Value) -> Option<String> {
    let resources = asked["resources"].as_array()?.iter();
    let resources: Vec<_> = resources.filter_map(Value::as_str).collect();
    Some(resources.join(", ")).filter(|it| !it.is_empty())
}

/// Put the policy's rules into the session, unless it already has them. OpenCode answers 204.
///
/// **A profile that denies all it doesn't name still leaves its agent Meridian's tool in a chat.** What it says behind that rule,
/// of the tool too, counts as ever.
pub(crate) fn set_rules(
    session_id: &str,
    held: Option<&Value>,
    policy: &Policy,
    id: String,
) -> Option<HttpRequest> {
    let mut ours = policy.opencode_rules.clone();
    let is_rest = |it: &OpenCodeRule| it.action == "*" && it.effect == "deny";
    if let Some(at) = ours.iter().rposition(is_rest) {
        let tool = OpenCodeRule {
            action: TOOL.into(),
            resource: "*".into(),
            effect: "allow".into(),
        };
        ours.insert(at + 1, tool);
    }
    let ours = json!(ours);
    let none = json!([]);
    if *held.filter(|it| !it.is_null()).unwrap_or(&none) == ours {
        return None;
    }
    Some(HttpRequest {
        id,
        method: "PATCH".into(),
        path: format!("/api/session/{}", encoded(session_id)),
        body: Some(json!({ "permissions": ours })),
    })
}

/// Put ours into the session, or take away what an earlier process put there. OpenCode answers 204, also where there is none.
pub(crate) fn instructions(session_id: &str, ours: Option<&str>, id: String) -> HttpRequest {
    let session_id = encoded(session_id);
    HttpRequest {
        id,
        method: if ours.is_some() { "PUT" } else { "DELETE" }.into(),
        path: format!("/api/experimental/session/{session_id}/instructions/entries/meridian"),
        body: ours.map(|ours| json!({ "value": ours })),
    }
}

/// Of a session and its subagents.
fn jobs_path(session_id: &str) -> String {
    let session_id = encoded(session_id);
    format!("/api/experimental/job?sessionID={session_id}&descendants=true")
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
pub(crate) fn encoded(text: &str) -> String {
    let encode = |byte: u8| match byte {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
            char::from(byte).to_string()
        }
        _ => format!("%{byte:02X}"),
    };
    text.bytes().map(encode).collect()
}
