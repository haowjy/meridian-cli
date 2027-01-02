//! OpenCode's server, as it was seen and as its source has it (2.6.7). Its events and its replies travel apart, and it
//! takes in one request at a time, as `http.rs` gives them.

use crate::host::{Checked, Host, Ledger, Op, Outcome, Ran, compare, config, ops};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::core::{Engine, MessageState};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};

struct Item {
    id: String,
    /// Of a result, whose.
    job: Option<String>,
}

impl Item {
    fn row(&self) -> Value {
        let (kind, text) = match &self.job {
            None => ("user", "words".to_owned()),
            Some(job) => ("synthetic", format!("<background-result id=\"{job}\">")),
        };
        json!({ "id": self.id, "type": kind, "payload": { "text": text } })
    }
}

struct Execution {
    /// Its place in `ran`.
    at: usize,
    /// Its first event is out. It counts as active before.
    started: bool,
    stopping: bool,
    /// It took something from the inbox.
    fed: bool,
    step: Option<Step>,
    steps: usize,
}

struct Step {
    id: String,
    /// The text that is being written.
    writes: Option<String>,
    texts: usize,
    /// The calls that run.
    tools: Vec<String>,
    /// Without any, it may be tried again under its ID.
    output: bool,
    waits_to_retry: bool,
}

struct Ask {
    id: String,
    session: String,
    is_form: bool,
    /// It has to be filled in, which no answer of the host's does.
    is_strict: bool,
    tool: Option<String>,
}

struct Job {
    id: String,
    child: Option<String>,
    /// Its end, the word of it and its result come one by one, the last two in either order.
    runs: bool,
    is_told: bool,
    /// A result is still to come. Some are cancelled without one.
    owes: bool,
    /// It is in the list, for as long as it runs or owes.
    is_listed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    Begin,
    Start,
    Deliver,
    FailEarly,
    Step,
    StartText,
    WriteText,
    EndText,
    StartTool,
    Ask,
    EndTool,
    StartJob,
    StartChild,
    EndStep,
    Retry,
    TryAgain,
    FailStep,
    Fail,
    Succeed,
    Stop,
    /// Nobody asked for it.
    Supersede,
    Release,
    EndJob,
    TellJob,
    Report,
    /// The result is in the inbox, and so the job goes.
    Unlist,
    ChildAsks,
    /// An MCP server's, which belongs to the place.
    PlaceAsks,
    /// Its server gives it up.
    CancelForm,
    AnswerElsewhere,
    /// Another client interrupts a session in which nothing runs.
    Silence,
    /// The machine's clock goes back.
    TurnBack,
}

struct World {
    host: Host,
    ledger: Ledger,
    /// IDs begin with it, and go on with what is only different.
    clock: u64,
    ids: u64,
    has_turned: bool,
    /// Of what the session's log has.
    seq: u64,
    rows: Vec<Value>,
    inbox: Vec<Item>,
    rung: bool,
    execution: Option<Execution>,
    /// The last one's end is written, and it still counts as active.
    settles: bool,
    asks: Vec<Ask>,
    /// By subagent, all that it ever asked. Its end closes them without another word.
    child_asks: Vec<(String, String)>,
    jobs: Vec<Job>,
    ran: Vec<Ran>,
    /// By message, how often an execution took it.
    taken: Vec<String>,

    is_lost: bool,
    subscribed: bool,
    /// With the time of each.
    events: VecDeque<(u64, Value)>,
    replies: VecDeque<Value>,
    garbled: bool,

    /// The engine hears the stream since it last looked.
    hears: bool,
    /// A request of the look whose reply isn't here, or was no good.
    looks: Option<String>,
    /// The number of the last look that the server heard of, and since when.
    look: (String, u64),
    /// What waited for the server itself when an earlier look asked for it. By the next, it has moved on.
    waited: bool,
    /// By each interrupt without its reply, and by those that were confirmed, which of the executions told it was for.
    interrupts: VecDeque<usize>,
    confirmed: BTreeSet<usize>,
    /// Requests that went wrong, or time that passed: it may give up.
    may_give_up: bool,
    doubtful: BTreeSet<String>,
}

const PERMITS: &str = "The request was declined.";

impl World {
    fn new() -> Self {
        let request = LaunchRequest::new(HarnessKind::OpenCode, SessionMode::Fresh, "/work".into());
        Self {
            host: Host::new(Engine::new(&request, None)),
            ledger: Ledger::default(),
            clock: 0,
            ids: 0,
            has_turned: false,
            seq: 0,
            rows: Vec::new(),
            inbox: Vec::new(),
            rung: false,
            execution: None,
            settles: false,
            asks: Vec::new(),
            child_asks: Vec::new(),
            jobs: Vec::new(),
            ran: Vec::new(),
            taken: Vec::new(),
            is_lost: true,
            subscribed: false,
            events: VecDeque::new(),
            replies: VecDeque::new(),
            garbled: false,
            hears: false,
            looks: None,
            look: (String::new(), 0),
            waited: false,
            interrupts: VecDeque::new(),
            confirmed: BTreeSet::new(),
            may_give_up: false,
            doubtful: BTreeSet::new(),
        }
    }

    fn id(&mut self) -> String {
        self.clock += 1;
        self.ids += 1;
        format!("{:06}x{:06}", self.clock, self.ids)
    }

    /// Its ID, without a prefix.
    fn say(&mut self, kind: &str, mut data: Value) -> String {
        let id = self.id();
        if data["sessionID"].is_null() {
            data["sessionID"] = json!("s");
        }
        self.ledger.now += 1;
        let mut event = json!({ "id": format!("evt_{id}"), "type": kind, "data": data });
        if kind.starts_with("session.") && !kind.ends_with(".delta") {
            // A subagent has its own.
            let seq = match event["data"]["sessionID"] == "s" {
                true => {
                    // Some of the log are never said.
                    self.seq += 1 + u64::from(self.ids.is_multiple_of(7));
                    self.seq
                }
                false => self.ids % 5,
            };
            event["durable"] = json!({ "aggregateID": event["data"]["sessionID"], "seq": seq });
        }
        if self.subscribed {
            self.events.push_back((self.ledger.now, event));
        }
        id
    }

    fn row(&mut self, id: &str) -> &mut Value {
        self.rows.iter_mut().find(|it| it["id"] == id).unwrap()
    }

    /// To call after all that it does.
    fn note(&mut self, before: u64) {
        // What it did without a word nobody can know yet.
        self.ledger.now += u64::from(self.ledger.now == before);
        let open = self.asks.iter().map(|it| it.id.clone()).collect();
        self.ledger.note(open, self.is_busy());
    }

    /// Whether an execution runs or is to come, but for one of a message.
    fn is_busy(&self) -> bool {
        let running = self.execution.as_ref();
        let wakes = self.rung || running.is_some_and(|it| !it.stopping);
        running.is_some_and(|it| it.started)
            || self.jobs.iter().any(|it| it.runs || it.owes)
            || wakes && self.inbox.iter().any(|it| it.job.is_some())
    }

    // ---- What the server does by itself ----

    fn acts(&self) -> Vec<Act> {
        let mut acts = Vec::new();
        if !self.has_turned && self.ids > 12 {
            acts.push(Act::TurnBack);
        }
        if self.jobs.iter().any(|it| !it.runs && !it.is_told) {
            acts.push(Act::TellJob);
        }
        if self.jobs.iter().any(|it| !it.runs && it.owes) {
            acts.push(Act::Report);
        }
        if self.jobs.iter().any(Job::is_done) {
            acts.push(Act::Unlist);
        }
        if self.asks.iter().any(|it| it.session == "global") {
            acts.push(Act::CancelForm);
        }
        if self.jobs.iter().any(|it| it.runs) {
            acts.extend([Act::EndJob, Act::PlaceAsks]);
            if self.jobs.iter().any(|it| it.runs && it.child.is_some()) {
                acts.push(Act::ChildAsks);
            }
        }
        if !self.asks.is_empty() {
            acts.push(Act::AnswerElsewhere);
            let running = self.execution.as_ref();
            if running.is_some_and(|it| !it.stopping) {
                acts.push(Act::Supersede);
            }
        }
        let Some(execution) = &self.execution else {
            if self.settles {
                acts.push(Act::Release);
            } else if self.rung && !self.inbox.is_empty() {
                acts.push(Act::Begin);
                if self.inbox.iter().all(|it| it.job.is_some()) {
                    acts.push(Act::Silence);
                }
            }
            return acts;
        };
        if !execution.started {
            acts.push(Act::Start);
        } else if execution.stopping {
            acts.push(Act::Stop);
        } else if let Some(step) = &execution.step {
            if step.waits_to_retry {
                acts.push(Act::TryAgain);
                return acts;
            }
            if !step.output {
                acts.push(Act::Retry);
            }
            if step.writes.is_some() {
                acts.extend([Act::WriteText, Act::EndText]);
            } else {
                acts.extend([Act::StartText, Act::StartTool]);
                if step.output && step.tools.is_empty() {
                    acts.push(Act::EndStep);
                }
            }
            if step.tools.is_empty() {
                acts.extend([Act::FailStep, Act::Fail]);
            }
            if !step.tools.is_empty() {
                acts.extend([Act::Ask, Act::Ask, Act::StartJob, Act::StartChild]);
                acts.push(Act::PlaceAsks);
                if step.tools.iter().any(|it| !self.is_asked(it)) {
                    acts.push(Act::EndTool);
                }
            }
        } else {
            if !self.inbox.is_empty() {
                acts.push(Act::Deliver);
                if !execution.fed {
                    acts.push(Act::FailEarly);
                }
            }
            if execution.fed {
                acts.push(Act::Step);
            }
            // Or what it was to take is gone.
            if execution.steps > 0 || !execution.fed && self.inbox.is_empty() {
                acts.push(Act::Succeed);
            }
        }
        acts
    }

    fn is_asked(&self, tool: &str) -> bool {
        self.asks.iter().any(|it| it.tool.as_deref() == Some(tool))
    }

    fn step_event(&mut self, kind: &str, mut data: Value) {
        let step = self.execution.as_ref().and_then(|it| it.step.as_ref());
        data["assistantMessageID"] = json!(step.unwrap().id);
        self.say(&format!("session.{kind}"), data);
    }

    fn act(&mut self, act: Act) {
        let before = self.ledger.now;
        self.do_act(act);
        self.note(before);
    }

    fn do_act(&mut self, act: Act) {
        match act {
            Act::Begin => {
                self.rung = false;
                self.ran.push(Ran {
                    alone: true,
                    ..Ran::default()
                });
                self.execution = Some(Execution {
                    at: self.ran.len() - 1,
                    started: false,
                    stopping: false,
                    fed: false,
                    step: None,
                    steps: 0,
                });
            }
            Act::Start => {
                self.say("session.execution.started", json!({}));
                self.execution.as_mut().unwrap().started = true;
            }
            Act::Deliver => {
                for item in std::mem::take(&mut self.inbox) {
                    self.rows.push(item.row());
                    self.say("session.inbox.delivered", json!({ "inboxID": item.id }));
                    let execution = self.execution.as_mut().unwrap();
                    execution.fed = true;
                    if let Some(id) = item.id.strip_prefix("msg_meridian_") {
                        let ran = &mut self.ran[execution.at];
                        ran.alone &= !ran.messages.is_empty() || execution.steps > 0;
                        ran.messages.push(id.into());
                        self.taken.push(id.into());
                    }
                }
            }
            Act::Step => {
                let id = format!("msg_{}", self.id());
                self.rows
                    .push(json!({ "id": id, "type": "assistant", "content": [] }));
                let execution = self.execution.as_mut().unwrap();
                execution.steps += 1;
                execution.step = Some(Step {
                    id,
                    writes: None,
                    texts: 0,
                    tools: Vec::new(),
                    output: false,
                    waits_to_retry: false,
                });
                self.step_event("step.started", json!({}));
            }
            Act::Retry => {
                self.step().waits_to_retry = true;
                self.step_event("retry.scheduled", json!({ "attempt": 2 }));
            }
            Act::TryAgain => {
                self.step().waits_to_retry = false;
                self.step_event("step.started", json!({}));
            }
            Act::StartText => {
                let step = self.step();
                (step.writes, step.output) = (Some(String::new()), true);
                let (id, place) = (step.id.clone(), step.texts);
                step.texts += 1;
                let content = self.row(&id)["content"].as_array_mut().unwrap();
                content.push(json!({ "type": "text", "text": "" }));
                self.step_event("text.started", json!({ "ordinal": place }));
            }
            Act::WriteText => {
                let piece = format!("[{}]", self.id());
                let step = self.step();
                let whole = step.writes.as_mut().unwrap();
                whole.push_str(&piece);
                let (id, whole, place) = (step.id.clone(), whole.clone(), step.texts - 1);
                *self.last_text(&id) = json!(whole);
                let at = self.execution.as_ref().unwrap().at;
                self.ran[at].text += &piece;
                self.step_event("text.delta", json!({ "ordinal": place, "delta": piece }));
            }
            Act::EndText => self.end_text(),
            Act::StartTool => {
                let call = format!("call_{}", self.id());
                let step = self.step();
                step.output = true;
                step.tools.push(call.clone());
                let id = step.id.clone();
                let content = self.row(&id)["content"].as_array_mut().unwrap();
                let input = json!({ "command": "probe" });
                let state = json!({ "status": "running", "input": input });
                content
                    .push(json!({ "type": "tool", "id": call, "name": "shell", "state": state }));
                let at = self.execution.as_ref().unwrap().at;
                self.ran[at].tools.insert(call.clone(), false);
                let data = json!({ "id": call, "name": "shell" });
                self.step_event("tool.input.started", data);
                self.step_event("tool.called", json!({ "id": call, "input": input }));
            }
            Act::Ask => {
                let tool = self.step().tools.last().unwrap().clone();
                if !self.is_asked(&tool) {
                    self.ask("s".into(), Some(tool));
                }
            }
            Act::ChildAsks => {
                let child = self.jobs.iter().filter(|it| it.runs);
                let child = child.filter_map(|it| it.child.clone()).next().unwrap();
                self.ask(child.clone(), None);
                let id = self.asks.last().unwrap().id.clone();
                self.child_asks.push((child, id));
            }
            Act::EndTool => {
                let tools = self.step().tools.clone();
                let tool = tools.iter().find(|it| !self.is_asked(it)).unwrap();
                self.end_tool(tool, "success");
            }
            Act::StartJob => self.start_job(None),
            Act::StartChild => {
                let child = format!("child_{}", self.id());
                let data = json!({ "sessionID": child, "parentID": "s" });
                self.say("session.created", data);
                self.start_job(Some(child));
            }
            Act::EndJob => {
                // Every fourth is cancelled by who has no use for its result.
                let owes = !self.ids.is_multiple_of(4);
                let job = self.jobs.iter_mut().find(|it| it.runs).unwrap();
                (job.runs, job.owes, job.is_listed) = (false, owes, owes);
                if let Some(child) = job.child.clone() {
                    self.asks.retain(|it| it.session != child);
                    let data = json!({ "sessionID": child, "reason": "user" });
                    self.say("session.execution.interrupted", data);
                }
            }
            Act::TellJob => {
                let mut ended = self.jobs.iter_mut().filter(|it| !it.runs && !it.is_told);
                let job = ended.next().unwrap();
                job.is_told = true;
                let id = job.id.clone();
                self.say_job(&id);
            }
            Act::Report => {
                let id = format!("msg_{}", self.id());
                let mut ended = self.jobs.iter_mut().filter(|it| !it.runs && it.owes);
                let job = ended.next().unwrap();
                job.owes = false;
                let job = Some(job.id.clone());
                self.enqueue(Item { id, job });
            }
            Act::Unlist => {
                let mut done = self.jobs.iter_mut().filter(|it| it.is_done());
                done.next().unwrap().is_listed = false;
            }
            Act::PlaceAsks => self.ask("global".into(), None),
            Act::CancelForm => {
                let at = self.asks.iter().position(|it| it.session == "global");
                let ask = self.asks.remove(at.unwrap());
                self.say_closed(&ask, true);
            }
            Act::Silence => self.rung = false,
            Act::TurnBack => (self.clock, self.has_turned) = (self.clock / 2, true),
            Act::EndStep => {
                self.step_event(
                    "step.ended",
                    json!({ "tokens": { "input": 1, "output": 1 } }),
                );
                let id = self.step().id.clone();
                self.row(&id)["tokens"] = json!({ "input": 1, "output": 1 });
                let execution = self.execution.as_mut().unwrap();
                self.ran[execution.at].calls += 1;
                execution.step = None;
            }
            // Tried again as another message.
            Act::FailStep => {
                self.break_off();
                let failed = self.rows.last().unwrap()["id"].clone();
                let data = json!({ "assistantMessageID": failed, "attempt": 2 });
                self.say("session.retry.scheduled", data);
            }
            Act::FailEarly | Act::Fail => {
                self.break_off();
                let error = json!({ "type": "provider.auth", "message": "no" });
                let outcome = Outcome::Failed("provider.auth".into());
                self.end("failed", json!({ "error": error }), outcome);
            }
            Act::Succeed => self.end("succeeded", json!({}), Outcome::Completed),
            Act::Stop => {
                self.break_off();
                self.end(
                    "interrupted",
                    json!({ "reason": "user" }),
                    Outcome::Cancelled,
                );
            }
            Act::Supersede => self.execution.as_mut().unwrap().stopping = true,
            Act::Release => self.settles = false,
            Act::AnswerElsewhere => {
                let ask = self.asks.remove(0);
                self.say_closed(&ask, false);
            }
        }
    }

    fn step(&mut self) -> &mut Step {
        self.execution.as_mut().unwrap().step.as_mut().unwrap()
    }

    fn last_text(&mut self, id: &str) -> &mut Value {
        let content = self.row(id)["content"].as_array_mut().unwrap();
        let text = content.iter_mut().rfind(|it| it["type"] == "text");
        &mut text.unwrap()["text"]
    }

    fn end_text(&mut self) {
        let step = self.step();
        let (whole, place) = (step.writes.take().unwrap(), step.texts - 1);
        self.step_event("text.ended", json!({ "ordinal": place, "text": whole }));
    }

    fn end_tool(&mut self, tool: &str, how: &str) {
        let step = self.step();
        step.tools.retain(|it| it != tool);
        let id = step.id.clone();
        let content = self.row(&id)["content"].as_array_mut().unwrap();
        let part = content.iter_mut().find(|it| it["id"] == tool).unwrap();
        part["state"]["status"] = json!(if how == "success" {
            "completed"
        } else {
            "error"
        });
        let at = self.execution.as_ref().unwrap().at;
        self.ran[at].tools.insert(tool.into(), true);
        self.step_event(&format!("tool.{how}"), json!({ "id": tool }));
    }

    /// The running step, if there is one, ends without having ended well.
    fn break_off(&mut self) {
        let Some(step) = &self.execution.as_ref().unwrap().step else {
            return;
        };
        let tools = step.tools.clone();
        if step.writes.is_some() {
            self.end_text();
        }
        for tool in tools {
            self.asks.retain(|it| it.tool.as_ref() != Some(&tool));
            self.end_tool(&tool, "failed");
        }
        self.step_event("step.failed", json!({}));
        self.execution.as_mut().unwrap().step = None;
    }

    fn end(&mut self, how: &str, data: Value, outcome: Outcome) {
        let error = data["error"].clone();
        let id = self.say(&format!("session.execution.{how}"), data);
        let id = format!("msg_{id}");
        self.rows
            .push(json!({ "id": id, "type": "idle", "outcome": how, "error": error }));
        let execution = self.execution.take().unwrap();
        self.asks.retain(|it| it.session != "s");
        self.settles = true;
        if outcome == Outcome::Completed {
            // The last message with a text.
            let before = self.rows.iter().rev().skip(1);
            let own = before.take_while(|it| it["type"] != "idle");
            let texts = own.filter_map(|row| {
                let parts = row["content"].as_array()?.iter();
                let parts = parts.filter_map(|it| it["text"].as_str());
                let parts: Vec<_> = parts.filter(|it| !it.is_empty()).collect();
                (!parts.is_empty()).then(|| parts.join("\n\n"))
            });
            self.ran[execution.at].answer = texts.into_iter().next().unwrap_or_default();
        }
        self.ran[execution.at].outcome = Some(outcome);
    }

    fn ask(&mut self, session: String, tool: Option<String>) {
        let id = format!("ask_{}", self.id());
        let ask = Ask {
            id,
            is_form: session == "global" || self.ids.is_multiple_of(3),
            is_strict: self.ids.is_multiple_of(2),
            session,
            tool,
        };
        let asked = ask.shown();
        match ask.is_form {
            true => {
                let event = json!({ "form": asked, "sessionID": ask.session });
                self.say("form.created", event)
            }
            false => self.say("permission.asked", asked),
        };
        self.asks.push(ask);
    }

    fn say_closed(&mut self, ask: &Ask, is_cancelled: bool) {
        let (kind, name) = match (ask.is_form, is_cancelled) {
            (true, true) => ("form.cancelled", "id"),
            (true, false) => ("form.replied", "id"),
            (false, _) => ("permission.replied", "requestID"),
        };
        self.say(kind, json!({ "sessionID": ask.session, name: ask.id }));
    }

    fn start_job(&mut self, child: Option<String>) {
        let id = format!("job_{}", self.id());
        self.jobs.push(Job {
            id: id.clone(),
            child,
            runs: true,
            is_told: false,
            owes: true,
            is_listed: true,
        });
        self.say_job(&id);
    }

    fn say_job(&mut self, id: &str) {
        let job = self.jobs.iter().find(|it| it.id == id).unwrap();
        let info = job.shown();
        self.say("experimental.job.updated", json!({ "info": info }));
    }

    fn enqueue(&mut self, item: Item) {
        let shown = json!({ "inboxID": item.id, "item": item.row() });
        self.inbox.push(item);
        self.rung = true;
        self.say("session.inbox.enqueued", shown);
    }

    // ---- What it is asked ----

    /// What the server does by itself takes it less than an adapter needs from one look to the next.
    fn on_look(&mut self, look: &str) {
        if self.look.0 == look {
            return;
        }
        if std::mem::take(&mut self.waited) {
            while self.jobs.iter().any(|it| !it.runs && it.owes) {
                self.act(Act::Report);
            }
            while self.jobs.iter().any(Job::is_done) {
                self.act(Act::Unlist);
            }
            for act in [Act::Release, Act::Begin, Act::Start] {
                if self.acts().contains(&act) {
                    self.act(act);
                }
            }
        }
        self.look = (look.into(), self.ledger.now);
    }

    /// Status and body.
    fn serve(&mut self, request: &Value) -> (u16, Value) {
        let part = |name: &str| request[name].as_str().unwrap();
        let (id, method, path) = (part("id"), part("method"), part("path"));
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let parts: Vec<_> = path.split('/').skip(2).collect();
        let data = |data: Value| (200, json!({ "data": data }));
        if let Some((look, _)) = id.strip_prefix("look:").and_then(|it| it.split_once(':')) {
            self.on_look(look);
            let results = self.inbox.iter().any(|it| it.job.is_some());
            self.waited |= match parts.as_slice() {
                ["experimental", "job"] => self.jobs.iter().any(|it| !it.runs && it.owes),
                [.., "inbox"] => self.rung && results,
                ["session", "active"] => {
                    self.settles || self.execution.as_ref().is_some_and(|it| !it.started)
                }
                _ => false,
            };
        }
        match (method, parts.as_slice()) {
            ("POST", ["session"]) => data(json!({ "id": "s" })),
            ("GET", ["session", "active"]) => {
                data(match self.execution.is_some() || self.settles {
                    true => json!({ "s": {} }),
                    false => json!({}),
                })
            }
            ("GET", ["session", "s", "inbox"]) => data(self.inbox.iter().map(Item::row).collect()),
            ("GET", ["experimental", "job"]) => {
                let listed = self.jobs.iter().filter(|it| it.is_listed);
                data(listed.map(Job::shown).collect())
            }
            ("GET", ["experimental", "session", "s", "log"]) => {
                let synced = json!({ "type": "log.synced", "aggregateID": "s", "seq": self.seq });
                (200, json!([synced]))
            }
            ("GET", ["permission", "request"] | ["form"]) => {
                let asks = self
                    .asks
                    .iter()
                    .filter(|it| it.is_form == (parts[0] == "form"));
                data(asks.map(Ask::shown).collect())
            }
            ("GET", ["session", "s", "message"]) => {
                let cursor = query.split_once("cursor=").map(|it| it.1.parse().unwrap());
                let all = cursor.unwrap_or(self.rows.len());
                let from = all.saturating_sub(50);
                let page: Vec<_> = self.rows[from..all].iter().rev().cloned().collect();
                let next = (from > 0).then(|| from.to_string());
                (200, json!({ "data": page, "cursor": { "next": next } }))
            }
            ("POST", ["session", "s", "prompt"]) => {
                let id = request["body"]["id"].as_str().unwrap().to_owned();
                let known = self.inbox.iter().any(|it| it.id == id)
                    || self.rows.iter().any(|it| it["id"] == id.as_str());
                if !known {
                    let (id, job) = (id.clone(), None);
                    self.enqueue(Item { id, job });
                }
                data(json!({ "id": id }))
            }
            ("DELETE", ["session", "s", "inbox", id]) => {
                let before = self.inbox.len();
                self.inbox.retain(|it| it.id != *id);
                if self.inbox.len() < before {
                    self.say("session.inbox.cancelled", json!({ "inboxID": id }));
                }
                (204, Value::Null)
            }
            ("POST", ["session", "s", "interrupt"]) => {
                self.rung = false;
                let running = self.execution.as_mut();
                let stops = running.is_some_and(|it| !std::mem::replace(&mut it.stopping, true));
                (200, json!({ "interrupted": stops }))
            }
            (_, ["session", _, kind @ ("permission" | "form"), id, ..]) => {
                let Some(at) = self.asks.iter().position(|it| it.id == *id) else {
                    let status = if *kind == "form" { 409 } else { 404 };
                    return (status, json!({ "_tag": "Settled" }));
                };
                let is_cancelled = method == "DELETE";
                if self.asks[at].is_form && self.asks[at].is_strict && !is_cancelled {
                    return (400, json!({ "_tag": "FormInvalidAnswerError" }));
                }
                let ask = self.asks.remove(at);
                self.say_closed(&ask, is_cancelled);
                let declined = is_cancelled || request["body"]["message"] == PERMITS;
                if let Some(tool) = ask.tool.filter(|_| declined) {
                    self.end_tool(&tool, "failed");
                }
                (204, Value::Null)
            }
            other => panic!("asks for {other:?}"),
        }
    }

    // ---- What travels ----

    /// All that it wrote, and whether it might.
    fn take(&mut self, step: meridian_engine::core::EngineStep) -> Checked {
        for line in self.host.take(step)? {
            let id = line["id"].as_str().unwrap();
            let path = line["path"].as_str().unwrap();
            let addresses = path.ends_with("/interrupt")
                || id.starts_with("answer:")
                || id.starts_with("dismiss:");
            if path.ends_with("/interrupt") {
                let of = self.host.told.len();
                prop_assert!(!self.confirmed.contains(&of), "it is interrupted again");
                self.interrupts.push_back(of);
            }
            if id.starts_with("look:") {
                self.looks = Some(id.into());
            } else if addresses {
                let is_level = !self.is_lost && self.hears && self.looks.is_none();
                prop_assert!(is_level, "{} while it is behind, at {:?}", path, self.looks);
            }
        }
        Ok(())
    }

    fn feed(&mut self, line: Value) -> Checked {
        let step = self.host.engine.stdout_line(&line.to_string());
        self.take(step)
    }

    fn input(&mut self, input: Option<meridian_engine::core::Input>) -> Checked {
        let Some(input) = input else { return Ok(()) };
        let step = self.host.engine.input(input);
        self.take(step)
    }

    fn serve_next(&mut self, badly: Option<u8>) {
        if self.host.written.is_empty() {
            return;
        }
        let request = self.host.written.remove(0);
        let id = request["id"].as_str().unwrap().to_owned();
        let failed = |how: &str| json!({ "reply": id, "failed": how, "detail": "cut" });
        let badly = badly.filter(|_| id != "open").map(|it| it % 4);
        if badly.is_some() && !id.starts_with("look:") {
            self.may_give_up = true;
            if let Some(message) = id.strip_prefix("prompt:") {
                self.doubtful.insert(message.into());
            }
        }
        let reply = match badly {
            Some(0) => failed("unsent"),
            Some(1) => failed("unanswered"),
            Some(2) => json!({ "reply": id, "status": 500, "body": { "message": "broke" } }),
            _ => {
                let before = self.ledger.now;
                let (status, body) = self.serve(&request);
                self.note(before);
                match badly {
                    Some(_) => failed("unanswered"),
                    None => json!({ "reply": id, "status": status, "body": body }),
                }
            }
        };
        self.replies.push_back(reply);
    }

    fn deliver_reply(&mut self) -> Checked {
        let Some(reply) = self.replies.pop_front() else {
            return Ok(());
        };
        if self.looks.as_deref() == reply["reply"].as_str() && reply["status"] == 200 {
            self.looks = None;
        }
        if reply["reply"].as_str().unwrap().starts_with("interrupt:") {
            let of = self.interrupts.pop_front().unwrap();
            if reply["status"] == 200 {
                self.confirmed.insert(of);
            }
        }
        self.feed(reply)
    }

    fn deliver_event(&mut self, garbled: bool) -> Checked {
        let Some((at, event)) = self.events.pop_front() else {
            return Ok(());
        };
        self.ledger.heard = at;
        if event["type"] == "server.connected" {
            self.hears = true;
        } else if garbled {
            self.may_give_up |= std::mem::replace(&mut self.garbled, true);
            return self.feed(json!({ "event": "10 bytes of broken JSON" }));
        } else {
            self.garbled = false;
        }
        self.feed(json!({ "event": event }))
    }

    fn connect(&mut self) -> Checked {
        if !std::mem::replace(&mut self.is_lost, false) {
            return Ok(());
        }
        self.feed(json!({ "stream": "open" }))?;
        self.subscribed = true;
        self.say("server.connected", json!({}));
        Ok(())
    }

    fn tick(&mut self, seconds: u64) -> Checked {
        self.host.now_ms += seconds * 1000;
        let step = self.host.engine.tick(self.host.now_ms);
        self.take(step)?;
        self.host.check_deadlines()
    }

    /// To call after every step.
    fn check_step(&mut self) -> Checked {
        if !self.host.is_behind() {
            self.ledger.heard = self.ledger.heard.max(self.look.1);
        }
        // Nothing tells that one is closed already whose opening comes only now, but its closing is right behind.
        let mut closings = BTreeSet::new();
        for (_, event) in &self.events {
            let ids = ["/data/requestID", "/data/id"].map(|it| event.pointer(it));
            let ids = ids.into_iter().flatten().filter_map(Value::as_str);
            closings.extend(ids.map(str::to_owned));
            if event["type"] == "session.execution.interrupted" {
                let of = self.child_asks.iter();
                let of = of.filter(|(child, _)| event["data"]["sessionID"] == child.as_str());
                closings.extend(of.map(|(_, id)| id.clone()));
            }
        }
        self.ledger.check(&self.host, &closings)
    }

    fn run(&mut self, op: &Op) -> Checked {
        self.do_op(op)?;
        self.check_step()
    }

    fn do_op(&mut self, op: &Op) -> Checked {
        match op {
            Op::Act(which) => {
                let acts = self.acts();
                if !acts.is_empty() {
                    self.act(acts[usize::from(*which) % acts.len()]);
                }
            }
            Op::Serve => self.serve_next(None),
            Op::ServeBadly(how) => self.serve_next(Some(*how)),
            Op::Event => self.deliver_event(false)?,
            Op::Garble => self.deliver_event(true)?,
            Op::Reply => self.deliver_reply()?,
            Op::Cut => {
                if !std::mem::replace(&mut self.is_lost, true) {
                    (self.subscribed, self.hears) = (false, false);
                    self.events.clear();
                    self.feed(json!({ "stream": "lost", "detail": "cut" }))?;
                }
            }
            Op::Connect => self.connect()?,
            Op::Message { may_join } => {
                let message = self.host.message(*may_join);
                self.input(Some(message))?;
            }
            Op::Interrupt | Op::InterruptLatest => {
                let interrupt = self.host.interrupt(matches!(op, Op::InterruptLatest));
                self.input(interrupt)?;
            }
            Op::Answer { allow } => {
                let answer = self.host.answer(*allow);
                self.input(answer)?;
            }
            Op::Tick => self.tick(1)?,
            Op::Replies => {
                while !(self.host.written.is_empty() && self.replies.is_empty()) {
                    self.serve_next(None);
                    self.deliver_reply()?;
                    self.check_step()?;
                }
            }
            Op::Silence(tens) => {
                self.may_give_up = true;
                for _ in 0..*tens {
                    self.tick(10)?;
                }
            }
        }
        Ok(())
    }

    fn is_over(&self) -> bool {
        self.host.gave_up.is_some()
    }

    /// Whether anything was on its way.
    fn pass_on(&mut self) -> Result<bool, TestCaseError> {
        let mut any = false;
        while !(self.host.written.is_empty() && self.events.is_empty() && self.replies.is_empty()) {
            any = true;
            self.serve_next(None);
            self.deliver_event(false)?;
            self.check_step()?;
            self.deliver_reply()?;
            self.check_step()?;
        }
        Ok(any)
    }

    /// Everything on its way arrives, and the server starts nothing new.
    fn calm_down(&mut self) -> Checked {
        self.connect()?;
        let mut quiet = 0;
        for _ in 0..1000 {
            if self.is_over() || quiet > 2 {
                return Ok(());
            }
            quiet += 1;
            if self.execution.as_ref().is_some_and(|it| it.stopping) {
                let started = self.execution.as_ref().unwrap().started;
                self.act(if started { Act::Stop } else { Act::Start });
            }
            if self.settles {
                self.act(Act::Release);
            }
            if self.pass_on()? {
                quiet = 0;
            }
            self.tick(1)?;
            self.check_step()?;
        }
        prop_assert!(false, "it never comes to rest");
        Ok(())
    }

    fn check_now(&mut self) -> Checked {
        let asks: BTreeSet<_> = self.asks.iter().map(|it| it.id.clone()).collect();
        let core = &self.host.engine.core;
        prop_assert_eq!(&core.permissions, &asks, "open requests");
        let is_told = self.jobs.iter().all(|it| it.is_told);
        prop_assert!(
            self.execution.is_some() || self.is_busy() || !is_told || !core.background_running,
            "it waits for what never comes"
        );
        prop_assert!(!self.host.wants_it_over(), "an interrupt never went out");
        Ok(())
    }

    fn finish(&mut self) -> Checked {
        for _ in 0..200 {
            self.calm_down()?;
            if self.is_over() {
                return self.check_end();
            }
            self.check_now()?;
            let ends = [
                Act::Start,
                Act::Deliver,
                Act::AnswerElsewhere,
                Act::TryAgain,
                Act::EndText,
                Act::EndTool,
                Act::EndStep,
                Act::EndJob,
                Act::TellJob,
                Act::Report,
                Act::Unlist,
                Act::Succeed,
                Act::Begin,
                Act::StartText,
                Act::Step,
            ];
            let acts = self.acts();
            match ends.iter().find(|it| acts.contains(it)) {
                Some(act) => self.act(*act),
                None => {
                    // Nobody can tell what became of it, and that has its time.
                    for _ in 0..13 {
                        self.tick(10)?;
                    }
                    return self.check_end();
                }
            }
        }
        prop_assert!(false, "it never ends");
        Ok(())
    }

    fn check_end(&mut self) -> Checked {
        for (at, id) in self.taken.iter().enumerate() {
            prop_assert!(!self.taken[..at].contains(id), "{} was taken twice", id);
        }
        let gave_up = self.host.gave_up.clone();
        prop_assert!(
            gave_up.is_none() || self.may_give_up,
            "gave up: {:?}",
            gave_up
        );
        if gave_up.is_some() {
            let step = self.host.engine.exited(None, Some(2), 0, None);
            self.take(step)?;
        }
        for number in 1..=self.host.messages {
            let id = format!("m{number}");
            let (state, taken) = (self.host.state(&id), self.taken.contains(&id));
            let fits = match state {
                MessageState::Ended => taken,
                MessageState::Failed | MessageState::Withdrawn => !taken,
                MessageState::Unknown => gave_up.is_some() || self.doubtful.contains(&id),
                _ => false,
            };
            prop_assert!(fits, "{} is {:?}, taken: {}", id, state, taken);
        }
        if gave_up.is_some() {
            return Ok(());
        }
        // A result that came first says nothing of who began it.
        for ran in self.ran.iter_mut().chain(&mut self.host.told) {
            ran.alone = ran.messages.is_empty();
        }
        // One that did nothing leaves nothing but its end.
        let empty = |ran: &Ran| {
            ran.messages.is_empty() && ran.tools.is_empty() && ran.text.is_empty() && ran.calls == 0
        };
        compare(&self.host.told, &self.ran, |at| empty(&self.ran[at]))
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn opencode_tells_what_its_server_did(runs in any::<bool>(), ops in ops()) {
        play(runs, &ops)?;
    }
}

/// From an execution with a tool that runs, or from a message on its way.
fn play(runs: bool, ops: &[Op]) -> Checked {
    let mut world = World::new();
    let first = world.host.message(true);
    world.input(Some(first))?;
    world.connect()?;
    world.deliver_event(false)?;
    world.serve_next(None);
    world.deliver_reply()?;
    if runs {
        world.pass_on()?;
        for act in [
            Act::Begin,
            Act::Start,
            Act::Deliver,
            Act::Step,
            Act::StartTool,
        ] {
            world.act(act);
        }
        world.pass_on()?;
    }
    for op in ops {
        world.run(op)?;
        if world.is_over() {
            break;
        }
    }
    world.finish()
}

impl Ask {
    fn shown(&self) -> Value {
        let field = json!({ "key": "q", "type": "string", "required": self.is_strict });
        json!({ "id": self.id, "sessionID": self.session, "action": "shell", "fields": [field] })
    }
}

impl Job {
    /// All of it is told, and it is still in the list.
    fn is_done(&self) -> bool {
        self.is_listed && !self.runs && !self.owes
    }

    fn shown(&self) -> Value {
        let status = if self.runs { "running" } else { "completed" };
        json!({ "id": self.id, "sessionID": "s", "childSessionID": self.child, "status": status })
    }
}
