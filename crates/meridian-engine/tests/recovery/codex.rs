//! Codex's server with a thread that a person has open too, as it was seen (0.180.0). All it says to a client comes in
//! one order, and it takes in one request at a time.

use crate::host::{Checked, Host, Ledger, Op, Outcome, Ran, compare, config, ops};
use meridian_engine::adapter::{HarnessKind, attach_to_tui};
use meridian_engine::core::MessageState;
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};

/// Less than Codex gives, so that a few turns are more than a page.
const PAGE: usize = 2;

struct Turn {
    id: String,
    /// In `ran`.
    at: usize,
    status: &'static str,
    error: Value,
    ended: bool,
    items: Vec<Value>,
}

impl Turn {
    fn shown(&self) -> Value {
        let ended = self.ended.then_some(5);
        json!({ "id": self.id, "status": self.status, "completedAt": ended, "error": self.error, "items": self.items })
    }
}

/// What the last turn does, while one runs.
struct Running {
    /// Its first event is out. It reads as interrupted before, without having ended.
    started: bool,
    stopping: bool,
    takes_messages: bool,
    /// By `clientId`, what no model has read yet.
    pending: Vec<String>,
    writes: bool,
    tools: Vec<String>,
}

struct Ask {
    rpc_id: u64,
    turn: String,
    tool: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    PersonBegins,
    PersonReviews,
    PersonSteers,
    PersonStops,
    TakeBack,
    Save,
    Repeat,
    ReplyLate,
    Start,
    Take,
    StartText,
    WriteText,
    EndText,
    StartTool,
    Ask,
    AnswerElsewhere,
    EndTool,
    Complete,
    Fail,
    Stop,
}

struct World {
    host: Host,
    ledger: Ledger,
    clock: u64,
    turns: Vec<Turn>,
    running: Option<Running>,
    asks: Vec<Ask>,
    is_saved: bool,
    ran: Vec<Ran>,
    /// It may be missing, or told as gone: the person took turns back, and it wasn't told to its end by then.
    may_miss: BTreeSet<usize>,
    /// Those whose end arrived.
    heard: BTreeSet<usize>,
    taken: Vec<String>,

    is_lost: bool,
    subscribed: bool,
    /// Once, by this connection or an earlier one.
    was_subscribed: bool,
    /// With the time of each.
    lines: VecDeque<(u64, Value)>,
    /// Requests of the CLI that a new subscriber still gets.
    repeats: Vec<Value>,
    /// Replies to messages that take their time.
    late: Vec<Value>,
    /// The person took turns back, and the last turn told may be one. So many had been there until then.
    took_back: Option<usize>,
    /// It knows how the thread stood once. Of what was over by then it tells nothing.
    is_attached: bool,
    /// It has read all since it was connected, and holds nothing back.
    is_level: bool,
    may_give_up: bool,
    /// It may have been taken, or be lost.
    doubtful: BTreeSet<String>,
}

impl World {
    fn new() -> Self {
        Self {
            host: Host::new(attach_to_tui(HarnessKind::Codex, "th").unwrap()),
            ledger: Ledger::default(),
            clock: 0,
            turns: Vec::new(),
            running: None,
            asks: Vec::new(),
            is_saved: false,
            ran: Vec::new(),
            may_miss: BTreeSet::new(),
            heard: BTreeSet::new(),
            taken: Vec::new(),
            is_lost: true,
            subscribed: false,
            was_subscribed: false,
            lines: VecDeque::new(),
            repeats: Vec::new(),
            late: Vec::new(),
            took_back: None,
            is_attached: false,
            is_level: false,
            may_give_up: false,
            doubtful: BTreeSet::new(),
        }
    }

    fn id(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn send(&mut self, line: Value) {
        self.ledger.now += 1;
        self.lines.push_back((self.ledger.now, line));
    }

    /// To those who subscribed.
    fn say(&mut self, method: &str, mut params: Value) {
        if self.subscribed {
            params["threadId"] = json!("th");
            self.send(json!({ "method": method, "params": params }));
        }
    }

    /// To every client.
    fn say_status(&mut self) {
        if !self.is_lost {
            let params = json!({ "threadId": "th", "status": { "type": "active" } });
            self.send(json!({ "method": "thread/status/changed", "params": params }));
        }
    }

    fn turn(&mut self) -> &mut Turn {
        self.turns.last_mut().unwrap()
    }

    fn ran(&mut self) -> &mut Ran {
        let at = self.turn().at;
        &mut self.ran[at]
    }

    // ---- What the server and the person do by themselves ----

    fn acts(&self) -> Vec<Act> {
        let mut acts = Vec::new();
        if !self.is_saved && !self.turns.is_empty() {
            acts.push(Act::Save);
        }
        if !self.repeats.is_empty() {
            acts.push(Act::Repeat);
        }
        if !self.late.is_empty() {
            acts.push(Act::ReplyLate);
        }
        let Some(running) = &self.running else {
            acts.extend([Act::PersonBegins, Act::PersonReviews]);
            if self.is_saved && !self.turns.is_empty() {
                acts.push(Act::TakeBack);
            }
            return acts;
        };
        if !running.started {
            acts.push(Act::Start);
            return acts;
        }
        if running.stopping {
            acts.push(Act::Stop);
            return acts;
        }
        acts.push(Act::PersonStops);
        if running.takes_messages {
            acts.push(Act::PersonSteers);
        }
        if running.writes {
            acts.extend([Act::WriteText, Act::EndText]);
            return acts;
        }
        if !running.pending.is_empty() {
            acts.extend([Act::Take, Act::Take]);
            if self.turns.last().unwrap().items.is_empty() {
                return acts;
            }
        }
        acts.extend([Act::StartText, Act::StartTool]);
        if running.tools.is_empty() {
            acts.push(Act::Fail);
            if running.pending.is_empty() {
                acts.push(Act::Complete);
            }
        } else {
            acts.extend([Act::Ask, Act::Ask, Act::Ask]);
            if running.tools.iter().any(|it| !self.is_asked(it)) {
                acts.push(Act::EndTool);
            }
        }
        if !self.asks.is_empty() {
            acts.extend([Act::AnswerElsewhere, Act::AnswerElsewhere]);
        }
        acts
    }

    fn is_asked(&self, tool: &str) -> bool {
        self.asks.iter().any(|it| it.tool == tool)
    }

    fn act(&mut self, act: Act) {
        let before = self.ledger.now;
        self.do_act(act);
        self.note(before);
    }

    /// To call after all that it does.
    fn note(&mut self, before: u64) {
        // What it did without a word nobody can know yet.
        self.ledger.now += u64::from(self.ledger.now == before);
        // Only a subscriber is told of a turn, and nobody can subscribe before the thread is saved.
        if self.was_subscribed {
            let runs = self.running.as_ref().is_some_and(|it| it.started);
            self.ledger.note(self.open_asks(), runs);
        }
    }

    /// Those of a person's turn are the person's.
    fn open_asks(&self) -> BTreeSet<String> {
        let ours = |ask: &&Ask| {
            let turn = self.turns.iter().find(|it| it.id == ask.turn).unwrap();
            !self.ran[turn.at].alone
        };
        self.asks.iter().filter(ours).map(Ask::key).collect()
    }

    fn do_act(&mut self, act: Act) {
        match act {
            Act::PersonBegins => self.begin(Some("x"), true),
            Act::PersonReviews => self.begin(None, false),
            Act::PersonSteers => self.running().pending.push("x".into()),
            Act::PersonStops => self.running().stopping = true,
            Act::TakeBack => {
                let some = 1 + usize::try_from(self.id()).unwrap() % 2;
                self.turns.truncate(self.turns.len().saturating_sub(some));
                self.took_back = Some(self.ran.len());
                let unheard = (0..self.ran.len()).filter(|it| !self.heard.contains(it));
                self.may_miss.extend(unheard);
                // A reply may still name a turn that nobody can look up any more.
                self.may_give_up |= !self.late.is_empty();
            }
            // At the latest the turn's end follows.
            Act::Save => {
                self.is_saved = true;
                self.say_status();
            }
            Act::Repeat => self.repeat(),
            Act::ReplyLate => {
                for reply in std::mem::take(&mut self.late) {
                    self.send(reply);
                }
            }
            Act::Start => {
                self.running().started = true;
                self.turn().status = "inProgress";
                let id = self.turn().id.clone();
                self.say("turn/started", json!({ "turn": { "id": id } }));
            }
            Act::Take => {
                for id in std::mem::take(&mut self.running().pending) {
                    self.take_in(id);
                }
            }
            Act::StartText => {
                self.running().writes = true;
                let id = format!("item_{}", self.id());
                self.say_item(json!({ "type": "agentMessage", "id": id, "text": "" }));
            }
            Act::WriteText => {
                let piece = format!("[{}]", self.id());
                self.ran().text += &piece;
                let item = self.turn().items.last_mut().unwrap();
                item["text"] = json!(item["text"].as_str().unwrap().to_owned() + &piece);
                let params =
                    json!({ "itemId": item["id"], "delta": piece, "turnId": self.turn().id });
                self.say("item/agentMessage/delta", params);
            }
            Act::EndText => {
                self.running().writes = false;
                let item = self.turn().items.last().unwrap();
                let (id, text) = (
                    item["id"].clone(),
                    item["text"].as_str().unwrap().to_owned(),
                );
                self.ran().answer = text;
                self.end_item(id.as_str().unwrap(), None);
            }
            Act::StartTool => {
                let id = format!("item_{}", self.id());
                self.running().tools.push(id.clone());
                self.ran().tools.insert(id.clone(), false);
                self.say_item(
                    json!({ "type": "commandExecution", "id": id, "status": "inProgress" }),
                );
            }
            Act::Ask => {
                let tool = self.running().tools.last().unwrap().clone();
                if !self.is_asked(&tool) {
                    let (rpc_id, turn) = (self.id(), self.turn().id.clone());
                    let ask = Ask { rpc_id, turn, tool };
                    if self.subscribed {
                        self.send(ask.shown());
                    }
                    self.asks.push(ask);
                }
            }
            Act::AnswerElsewhere => {
                let ask = self.asks.remove(0);
                self.say_resolved(&ask);
            }
            Act::EndTool => {
                let tools = self.running().tools.clone();
                let tool = tools.iter().find(|it| !self.is_asked(it)).unwrap();
                self.end_tool(tool, "completed");
            }
            Act::Complete => self.end("completed", Outcome::Completed),
            Act::Fail => {
                // What it can't answer any more is recorded.
                self.act(Act::Take);
                self.turn().error = json!({ "message": "no", "codexErrorInfo": "badRequest" });
                self.end("failed", Outcome::Failed("badRequest".into()));
            }
            Act::Stop => {
                let running = self.running();
                let (writes, tools) = (running.writes, running.tools.clone());
                let dropped = std::mem::take(&mut running.pending);
                self.doubtful.extend(dropped);
                if writes {
                    self.act(Act::EndText);
                }
                for tool in tools {
                    self.end_tool(&tool, "failed");
                }
                self.end("interrupted", Outcome::Cancelled);
            }
        }
    }

    fn running(&mut self) -> &mut Running {
        self.running.as_mut().unwrap()
    }

    fn begin(&mut self, by: Option<&str>, takes_messages: bool) {
        self.ran.push(Ran {
            alone: true,
            ..Ran::default()
        });
        let turn = Turn {
            id: format!("turn_{}", self.id()),
            at: self.ran.len() - 1,
            status: "interrupted",
            error: Value::Null,
            ended: false,
            items: Vec::new(),
        };
        self.turns.push(turn);
        self.running = Some(Running {
            started: false,
            stopping: false,
            takes_messages,
            pending: by.map(str::to_owned).into_iter().collect(),
            writes: false,
            tools: Vec::new(),
        });
        self.say_status();
    }

    fn take_in(&mut self, client_id: String) {
        let id = format!("item_{}", self.id());
        if client_id != "x" {
            let is_first = self.turn().items.is_empty();
            self.ran().alone &= !is_first;
            self.ran().messages.push(client_id.clone());
            self.taken.push(client_id.clone());
        }
        self.say_item(json!({ "type": "userMessage", "id": id, "clientId": client_id }));
        self.end_item(&id, None);
    }

    fn say_item(&mut self, item: Value) {
        self.turn().items.push(item.clone());
        let params = json!({ "turnId": self.turn().id, "item": item });
        self.say("item/started", params);
    }

    fn end_item(&mut self, id: &str, status: Option<&str>) {
        let turn = self.turn();
        let item = turn.items.iter_mut().find(|it| it["id"] == id).unwrap();
        item["completedAtMs"] = json!(1);
        if let Some(status) = status {
            item["status"] = json!(status);
        }
        let params = json!({ "item": item, "turnId": turn.id });
        self.say("item/completed", params);
    }

    fn end_tool(&mut self, tool: &str, status: &str) {
        self.asks.retain(|it| it.tool != tool);
        self.running().tools.retain(|it| it != tool);
        self.ran().tools.insert(tool.into(), true);
        self.end_item(tool, Some(status));
    }

    fn end(&mut self, status: &'static str, outcome: Outcome) {
        self.running = None;
        if outcome != Outcome::Completed {
            self.ran().answer = String::new();
        }
        self.ran().outcome = Some(outcome);
        let turn = self.turn();
        (turn.status, turn.ended) = (status, true);
        let (at, mut shown) = (turn.at, turn.shown());
        shown["items"] = json!([]);
        if self.took_back.is_some() || !self.is_attached {
            self.may_miss.insert(at);
        }
        self.say("turn/completed", json!({ "turn": shown }));
        self.say_status();
    }

    fn say_resolved(&mut self, ask: &Ask) {
        self.say("serverRequest/resolved", json!({ "requestId": ask.rpc_id }));
    }

    fn repeat(&mut self) {
        let repeats = std::mem::take(&mut self.repeats);
        for it in repeats {
            if self.asks.iter().any(|ask| it["id"] == ask.rpc_id) {
                self.send(it);
            }
        }
    }

    // ---- What it is asked ----

    /// From this turn on, going back.
    fn page(&self, before: usize) -> Value {
        let from = before.saturating_sub(PAGE);
        let page: Vec<_> = self.turns[from..before]
            .iter()
            .rev()
            .map(Turn::shown)
            .collect();
        let next = (from > 0).then(|| self.turns[from].id.clone());
        json!({ "data": page, "nextCursor": next })
    }

    /// Its reply, or its error's code and message. An answer has none.
    fn serve(&mut self, request: &Value) -> Result<Result<Value, (i64, String)>, TestCaseError> {
        let params = &request["params"];
        let refused = |why: &str| Ok(Err((-32600, why.to_owned())));
        Ok(match request["method"].as_str() {
            Some("thread/resume") => {
                if !self.is_saved {
                    return refused("no rollout found for thread id th");
                }
                (self.subscribed, self.was_subscribed) = (true, true);
                self.repeats = self.asks.iter().map(Ask::shown).collect();
                Ok(
                    json!({ "thread": { "id": "th" }, "initialTurnsPage": self.page(self.turns.len()) }),
                )
            }
            Some("thread/turns/list") => {
                let cursor = params["cursor"].as_str().unwrap();
                match self.turns.iter().position(|it| it.id == cursor) {
                    Some(at) => Ok(self.page(at)),
                    None => return refused("invalid cursor"),
                }
            }
            Some("turn/start") => {
                let id = params["clientUserMessageId"].as_str().unwrap();
                match &mut self.running {
                    Some(running) if !running.takes_messages => {
                        return refused("takes no message");
                    }
                    Some(running) => running.pending.push(id.into()),
                    None => self.begin(Some(id), true),
                }
                Ok(json!({ "turn": { "id": self.turn().id } }))
            }
            Some("turn/steer") => {
                let turn = self.turns.last().map(|it| it.id.clone());
                let is_expected = params["expectedTurnId"] == json!(turn);
                let running = self.running.as_mut().filter(|it| it.takes_messages);
                let Some(running) = running.filter(|_| is_expected) else {
                    return refused("no active turn to steer");
                };
                let id = params["clientUserMessageId"].as_str().unwrap();
                running.pending.push(id.into());
                Ok(json!({ "turnId": turn }))
            }
            Some("turn/interrupt") => {
                let Some(turn) = self.turns.last().filter(|_| self.running.is_some()) else {
                    return refused("no turn");
                };
                if params["turnId"] != turn.id.as_str() {
                    return refused("another turn");
                }
                let ran = &self.ran[turn.at];
                let mut ours = ran.messages.iter();
                let wanted = ours.any(|it| self.host.interrupted.contains_key(it));
                prop_assert!(
                    !ran.alone && wanted,
                    "an interrupt reaches {:?}, a turn that it wasn't meant for",
                    ran
                );
                self.running().stopping = true;
                Ok(json!({}))
            }
            Some("initialize" | "thread/read") => Ok(json!({})),
            None => {
                let rpc_id = request["id"].as_u64().unwrap();
                if let Some(at) = self.asks.iter().position(|it| it.rpc_id == rpc_id) {
                    let ask = self.asks.remove(at);
                    self.say_resolved(&ask);
                    if request["result"]["decision"] == "decline" {
                        self.end_tool(&ask.tool, "declined");
                    }
                }
                Ok(Value::Null)
            }
            other => panic!("asks for {other:?}"),
        })
    }

    fn serve_next(&mut self, badly: Option<u8>) -> Checked {
        let before = self.ledger.now;
        self.do_serve_next(badly)?;
        self.note(before);
        Ok(())
    }

    fn do_serve_next(&mut self, badly: Option<u8>) -> Checked {
        if self.host.written.is_empty() {
            return Ok(());
        }
        let request = self.host.written.remove(0);
        if request["method"] == "initialized" {
            return Ok(());
        }
        let is_message = matches!(
            request["method"].as_str(),
            Some("turn/start" | "turn/steer")
        );
        let badly = badly.filter(|_| is_message);
        let ran = self.ran.len();
        self.repeat();
        let served = match badly {
            Some(how) if how % 2 == 0 => Ok(Value::Null),
            _ => self.serve(&request)?,
        };
        let served = match badly {
            Some(_) => {
                // A steer is settled with its turn. Of a new turn nobody says that it won't come.
                self.may_give_up |= request["method"] == "turn/start";
                let id = request["params"]["clientUserMessageId"].as_str().unwrap();
                self.doubtful.insert(id.into());
                Err((-32603, "broke".into()))
            }
            None => served,
        };
        // Its turn's first event may come ahead of the reply.
        if self.ran.len() > ran && self.clock.is_multiple_of(3) {
            self.act(Act::Start);
        }
        if request["method"].is_string() {
            let reply = match served {
                Ok(result) => json!({ "id": request["id"], "result": result }),
                Err((code, message)) => {
                    let error = json!({ "code": code, "message": message });
                    json!({ "id": request["id"], "error": error })
                }
            };
            match is_message && self.clock.is_multiple_of(4) {
                true => self.late.push(reply),
                false => self.send(reply),
            }
        }
        Ok(())
    }

    // ---- What travels ----

    fn take(&mut self, step: meridian_engine::core::EngineStep) -> Checked {
        for line in self.host.take(step)? {
            let is_answer = line["method"].is_null();
            if is_answer || line["method"] == "turn/interrupt" {
                let is_level = self.is_level && !self.is_lost;
                prop_assert!(is_level, "{} while it is behind", line);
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

    fn deliver(&mut self) -> Checked {
        let Some((at, line)) = self.lines.pop_front() else {
            return Ok(());
        };
        self.ledger.heard = at;
        if line["method"] == "turn/completed" && self.is_level {
            let id = &line["params"]["turn"]["id"];
            // With a later one told to its end, there is again one to read back to.
            if let Some(turn) = self.turns.iter().find(|it| *id == it.id.as_str()) {
                self.heard.insert(turn.at);
                self.took_back = self.took_back.filter(|before| turn.at < *before);
            }
        }
        match line["id"].as_str() {
            Some("engine:thread") => (self.is_attached, self.is_level) = (true, false),
            Some("engine:settled") => self.is_level = true,
            _ => {}
        }
        self.feed(line)
    }

    fn connect(&mut self) -> Checked {
        if std::mem::replace(&mut self.is_lost, false) {
            self.feed(json!({ "stream": "open" }))?;
        }
        Ok(())
    }

    /// Of what was on its way, Codex still takes in this many.
    fn cut(&mut self, some: u8) -> Checked {
        if std::mem::replace(&mut self.is_lost, true) {
            return Ok(());
        }
        for _ in 0..usize::from(some) % (self.host.written.len() + 1) {
            self.serve_next(None)?;
        }
        (self.subscribed, self.is_level) = (false, false);
        self.lines.clear();
        self.repeats.clear();
        self.late.clear();
        self.host.written.clear();
        for number in 1..=self.host.messages {
            let id = format!("m{number}");
            if self.host.state(&id) == MessageState::Sending {
                // In a thread that isn't saved nothing can be looked for.
                self.may_give_up |= !self.is_saved;
                self.doubtful.insert(id);
            }
        }
        // Those whose answer didn't get there are asked again.
        for id in self.open_asks() {
            if !self.host.engine.core.permissions.contains(&id) {
                self.host.answered.remove(&id);
                self.host.opened.remove(&id);
            }
        }
        self.feed(json!({ "stream": "lost", "detail": "cut" }))
    }

    fn tick(&mut self, seconds: u64) -> Checked {
        self.host.now_ms += seconds * 1000;
        let step = self.host.engine.tick(self.host.now_ms);
        self.take(step)?;
        self.host.check_deadlines()
    }

    /// To call after every step.
    fn check_step(&self) -> Checked {
        // The engine tells its own as closed when it gives them.
        self.ledger.check(&self.host, &self.host.answered)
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
            Op::Serve => self.serve_next(None)?,
            Op::ServeBadly(how) => self.serve_next(Some(*how))?,
            Op::Event | Op::Reply | Op::Garble => self.deliver()?,
            Op::Cut(some) => self.cut(*some)?,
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
            Op::Replies => drop(self.pass_on()?),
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
        while !(self.host.written.is_empty() && self.lines.is_empty()) {
            any = true;
            self.serve_next(None)?;
            self.deliver()?;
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
            if self.running.as_ref().is_some_and(|it| it.stopping) {
                let started = self.running().started;
                self.act(if started { Act::Stop } else { Act::Start });
            }
            if !self.is_saved && !self.turns.is_empty() {
                self.act(Act::Save);
            }
            self.repeat();
            self.act(Act::ReplyLate);
            if self.pass_on()? {
                quiet = 0;
            }
            self.tick(1)?;
        }
        prop_assert!(false, "it never comes to rest");
        Ok(())
    }

    fn check_now(&mut self) -> Checked {
        let asks = self.open_asks();
        prop_assert_eq!(&self.host.engine.core.permissions, &asks, "open requests");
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
                Act::Take,
                Act::AnswerElsewhere,
                Act::EndText,
                Act::EndTool,
                Act::Complete,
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
        for number in 1..=self.host.messages {
            let id = format!("m{number}");
            let (state, taken) = (self.host.state(&id), self.taken.contains(&id));
            let missed = |at: &usize| self.ran[*at].messages.contains(&id);
            let fits = match state {
                MessageState::Ended => taken,
                MessageState::Failed | MessageState::Withdrawn => !taken,
                MessageState::Unknown if gave_up.is_some() => true,
                MessageState::Unknown if taken => self.may_miss.iter().any(missed),
                MessageState::Unknown => self.doubtful.contains(&id),
                _ => false,
            };
            prop_assert!(fits, "{} is {:?}, taken: {}", id, state, taken);
        }
        if gave_up.is_some() {
            return Ok(());
        }
        compare(&self.host.told, &self.ran, |at| self.may_miss.contains(&at))
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn codex_tells_what_its_thread_did(runs in any::<bool>(), ops in ops()) {
        play(runs, &ops)?;
    }
}

/// From a turn of ours that runs, or from an empty thread.
fn play(runs: bool, ops: &[Op]) -> Checked {
    let mut world = World::new();
    world.connect()?;
    if runs {
        let message = world.host.message(true);
        world.input(Some(message))?;
        world.pass_on()?;
        for act in [Act::Start, Act::Take, Act::StartTool, Act::Save] {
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
    fn key(&self) -> String {
        format!("{}:{}", self.turn, self.rpc_id)
    }

    fn shown(&self) -> Value {
        let params = json!({ "threadId": "th", "turnId": self.turn, "itemId": self.tool });
        json!({ "id": self.rpc_id, "method": "item/commandExecution/requestApproval", "params": params })
    }
}
