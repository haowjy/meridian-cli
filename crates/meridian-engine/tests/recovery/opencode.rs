//! OpenCode's server, as it was seen and as its source has it (2.6.7). Its events and its replies travel apart, and it
//! takes in one request at a time, as `http.rs` gives them.

use crate::host::{Checked, Host, Op, Outcome, Ran, compare, config, ops};
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode, adapter};
use meridian_engine::core::MessageState;
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};

struct Item {
    id: String,
    ours: bool,
}

impl Item {
    fn row(&self) -> Value {
        let (kind, text) = match self.ours {
            true => ("user", "words"),
            false => ("synthetic", "<background-result kind=\"shell\">"),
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
    tool: Option<String>,
}

struct Job {
    id: String,
    child: Option<String>,
    runs: bool,
}

#[derive(Clone, Copy, PartialEq)]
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
    ChildAsks,
    AnswerElsewhere,
}

struct World {
    host: Host,
    clock: u64,
    rows: Vec<Value>,
    inbox: Vec<Item>,
    rung: bool,
    execution: Option<Execution>,
    /// The last one's end is written, and it still counts as active.
    settles: bool,
    asks: Vec<Ask>,
    jobs: Vec<Job>,
    ran: Vec<Ran>,
    /// By message, how often an execution took it.
    taken: Vec<String>,

    is_lost: bool,
    subscribed: bool,
    events: VecDeque<Value>,
    replies: VecDeque<Value>,
    garbled: bool,

    /// The engine hears the stream since it last looked.
    hears: bool,
    /// A request of the look whose reply isn't here, or was no good.
    looks: Option<String>,
    /// Requests that went wrong, or time that passed: it may give up.
    may_give_up: bool,
    interrupt_went_wrong: bool,
    doubtful: BTreeSet<String>,
}

const PERMITS: &str = "The request was declined.";

impl World {
    fn new() -> Self {
        let request = LaunchRequest::new(HarnessKind::OpenCode, SessionMode::Fresh, "/work".into());
        Self {
            host: Host::new(adapter(&request)),
            clock: 0,
            rows: Vec::new(),
            inbox: Vec::new(),
            rung: false,
            execution: None,
            settles: false,
            asks: Vec::new(),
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
            may_give_up: false,
            interrupt_went_wrong: false,
            doubtful: BTreeSet::new(),
        }
    }

    fn id(&mut self) -> String {
        self.clock += 1;
        format!("{:08}", self.clock)
    }

    /// Its ID, without a prefix.
    fn say(&mut self, kind: &str, mut data: Value) -> String {
        let id = self.id();
        if data["sessionID"].is_null() {
            data["sessionID"] = json!("s");
        }
        if self.subscribed {
            let event = json!({ "id": format!("evt_{id}"), "type": kind, "data": data });
            self.events.push_back(event);
        }
        id
    }

    fn row(&mut self, id: &str) -> &mut Value {
        self.rows.iter_mut().find(|it| it["id"] == id).unwrap()
    }

    // ---- What the server does by itself ----

    fn acts(&self) -> Vec<Act> {
        let mut acts = Vec::new();
        if self.jobs.iter().any(|it| it.runs) {
            acts.push(Act::EndJob);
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
            if execution.steps > 0 {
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
                let state = json!({ "status": "running" });
                content
                    .push(json!({ "type": "tool", "id": call, "name": "shell", "state": state }));
                let at = self.execution.as_ref().unwrap().at;
                self.ran[at].tools.insert(call.clone(), false);
                let data = json!({ "id": call, "name": "shell" });
                self.step_event("tool.input.started", data);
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
                self.ask(child, None);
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
                let job = self.jobs.iter_mut().find(|it| it.runs).unwrap();
                job.runs = false;
                let (id, child) = (job.id.clone(), job.child.clone());
                if let Some(child) = &child {
                    self.asks.retain(|it| it.session != *child);
                    let data = json!({ "sessionID": child, "reason": "user" });
                    self.say("session.execution.interrupted", data);
                }
                let item = Item {
                    id: format!("msg_{}", self.id()),
                    ours: false,
                };
                self.enqueue(item);
                self.say_job(&id);
            }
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
                self.say_answered(&ask);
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
        let number = self.id();
        // Every third is a form.
        let is_form = self.clock.is_multiple_of(3);
        let id = format!("ask_{number}");
        let ask = Ask {
            id,
            session,
            is_form,
            tool,
        };
        let asked = ask.shown();
        match is_form {
            true => {
                let event = json!({ "form": asked, "sessionID": ask.session });
                self.say("form.created", event)
            }
            false => self.say("permission.asked", asked),
        };
        self.asks.push(ask);
    }

    fn say_answered(&mut self, ask: &Ask) {
        let (kind, name) = match ask.is_form {
            true => ("form.replied", "id"),
            false => ("permission.replied", "requestID"),
        };
        self.say(kind, json!({ "sessionID": ask.session, name: ask.id }));
    }

    fn start_job(&mut self, child: Option<String>) {
        let id = format!("job_{}", self.id());
        let runs = true;
        self.jobs.push(Job {
            id: id.clone(),
            child,
            runs,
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

    /// Status and body.
    fn serve(&mut self, request: &Value) -> (u16, Value) {
        let (method, path) = (
            request["method"].as_str().unwrap(),
            request["path"].as_str().unwrap(),
        );
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let parts: Vec<_> = path.split('/').skip(2).collect();
        let data = |data: Value| (200, json!({ "data": data }));
        match (method, parts.as_slice()) {
            ("POST", ["session"]) => data(json!({ "id": "s" })),
            ("GET", ["session", "active"]) => {
                data(match self.execution.is_some() || self.settles {
                    true => json!({ "s": {} }),
                    false => json!({}),
                })
            }
            ("GET", ["session", "s", "inbox"]) => data(self.inbox.iter().map(Item::row).collect()),
            ("GET", ["experimental", "job"]) => data(self.jobs.iter().map(Job::shown).collect()),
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
                    let ours = true;
                    self.enqueue(Item {
                        id: id.clone(),
                        ours,
                    });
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
            (_, ["session", _, "permission" | "form", id, ..]) => {
                let Some(at) = self.asks.iter().position(|it| it.id == *id) else {
                    return (404, json!({ "_tag": "NotFound" }));
                };
                let ask = self.asks.remove(at);
                self.say_answered(&ask);
                let declined = method == "DELETE" || request["body"]["message"] == PERMITS;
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
            self.interrupt_went_wrong |= request["path"].as_str().unwrap().ends_with("/interrupt");
            if let Some(message) = id.strip_prefix("prompt:") {
                self.doubtful.insert(message.into());
            }
        }
        let reply = match badly {
            Some(0) => failed("unsent"),
            Some(1) => failed("unanswered"),
            Some(2) => json!({ "reply": id, "status": 500, "body": { "message": "broke" } }),
            _ => {
                let (status, body) = self.serve(&request);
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
        self.feed(reply)
    }

    fn deliver_event(&mut self, garbled: bool) -> Checked {
        let Some(event) = self.events.pop_front() else {
            return Ok(());
        };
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

    fn run(&mut self, op: &Op) -> Checked {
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
            Op::Cut(_) => {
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
            self.deliver_reply()?;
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
        }
        prop_assert!(false, "it never comes to rest");
        Ok(())
    }

    fn check_now(&mut self) -> Checked {
        let asks: BTreeSet<_> = self.asks.iter().map(|it| it.id.clone()).collect();
        prop_assert_eq!(&self.host.engine.core.permissions, &asks, "open requests");
        prop_assert!(
            self.interrupt_went_wrong || !self.host.wants_it_over(),
            "an interrupt never went out"
        );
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
        json!({ "id": self.id, "sessionID": self.session, "action": "shell", "fields": [] })
    }
}

impl Job {
    fn shown(&self) -> Value {
        let status = if self.runs { "running" } else { "completed" };
        json!({ "id": self.id, "sessionID": "s", "childSessionID": self.child, "status": status })
    }
}
