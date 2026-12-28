//! The host of an engine: what it was told, what it asked for, and what has to be true of both whatever the server is.

use meridian_engine::adapter::{AdapterStep, CliAdapter, HarnessCapabilities, Readiness};
use meridian_engine::core::{Engine, EngineStep, Input, MessageState};
use meridian_engine::events::HarnessEvent as Event;
use proptest::prelude::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub type Checked = Result<(), TestCaseError>;

/// How long anything may take that a host waits for: to catch up, and then for the interrupt itself.
const INTERRUPT_LIMIT_MS: u64 = 120_000 + 30_000;

#[derive(Debug, Clone)]
pub enum Op {
    /// The server does one of the things that it could do now.
    Act(u8),
    /// It takes in the next of the engine's requests.
    Serve,
    /// The next request goes wrong, in one of the ways there are.
    ServeBadly(u8),
    /// The next event arrives, and where the server says nothing by another way, the next line.
    Event,
    Reply,
    /// The next event can't be read.
    Garble,
    Cut(u8),
    Connect,
    Message {
        may_join: bool,
    },
    /// Of the execution that runs, as far as the host knows.
    Interrupt,
    /// Of the latest message, whatever became of it.
    InterruptLatest,
    Answer {
        allow: bool,
    },
    /// A second.
    Tick,
    /// All requests get their replies. Where events come over a connection of their own, they are slower.
    Replies,
    /// Nothing happens for so many tens of seconds.
    Silence(u8),
}

pub fn ops() -> impl Strategy<Value = Vec<Op>> {
    let op = prop_oneof![
        30 => any::<u8>().prop_map(Op::Act),
        16 => Just(Op::Serve),
        2 => any::<u8>().prop_map(Op::ServeBadly),
        20 => Just(Op::Event),
        14 => Just(Op::Reply),
        1 => Just(Op::Garble),
        4 => any::<u8>().prop_map(Op::Cut),
        8 => Just(Op::Connect),
        8 => any::<bool>().prop_map(|may_join| Op::Message { may_join }),
        3 => Just(Op::Interrupt),
        1 => Just(Op::InterruptLatest),
        3 => any::<bool>().prop_map(|allow| Op::Answer { allow }),
        4 => Just(Op::Tick),
        6 => Just(Op::Replies),
        1 => (1..4_u8).prop_map(Op::Silence),
    ];
    prop::collection::vec(op, 1..120)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Completed,
    Cancelled,
    Failed(String),
}

/// An execution, as the server ran it or as the engine told it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ran {
    /// Ours, in order.
    pub messages: Vec<String>,
    /// It began without one.
    pub alone: bool,
    pub text: String,
    /// With whether each is over.
    pub tools: BTreeMap<String, bool>,
    /// How often a model call was counted.
    pub calls: usize,
    pub outcome: Option<Outcome>,
    /// What it completed with.
    pub answer: String,
}

pub struct Host {
    pub engine: Engine,
    /// Not taken in by the server.
    pub written: Vec<Value>,
    pub told: Vec<Ran>,
    pub now_ms: u64,
    pub messages: u32,
    /// The messages whose execution is to be interrupted, and since when.
    pub interrupted: BTreeMap<String, u64>,
    /// Since when an execution without a message is.
    pub interrupted_alone: Option<u64>,
    pub answered: BTreeSet<String>,
    pub gave_up: Option<String>,
    pub exited: bool,
    /// As the core last asked for it.
    readiness: Arc<Mutex<Readiness>>,
    /// The requests that were ever told as open. None opens twice.
    pub opened: BTreeSet<String>,
}

/// An adapter whose readiness is known outside of the engine too.
struct Watched {
    adapter: Box<dyn CliAdapter>,
    last: Arc<Mutex<Readiness>>,
}

impl CliAdapter for Watched {
    fn capabilities(&self) -> HarnessCapabilities {
        self.adapter.capabilities()
    }
    fn is_shared(&self) -> bool {
        self.adapter.is_shared()
    }
    fn readiness(&self) -> Readiness {
        let readiness = self.adapter.readiness();
        *self.last.lock().unwrap() = readiness.clone();
        readiness
    }
    fn on_message_waiting(&mut self, id: &str) -> AdapterStep {
        self.adapter.on_message_waiting(id)
    }
    fn on_stdout_line(&mut self, line: &str) -> AdapterStep {
        self.adapter.on_stdout_line(line)
    }
    fn on_send_message(&mut self, id: &str, text: &str, join_active: bool) -> AdapterStep {
        self.adapter.on_send_message(id, text, join_active)
    }
    fn on_answer_permission(&mut self, id: &str, allow: bool, words: Option<&str>) -> AdapterStep {
        self.adapter.on_answer_permission(id, allow, words)
    }
    fn on_interrupt(&mut self) -> AdapterStep {
        self.adapter.on_interrupt()
    }
    fn on_tick(&mut self, now_ms: u64) -> AdapterStep {
        self.adapter.on_tick(now_ms)
    }
    fn on_process_exit(&mut self, code: Option<i32>, signal: Option<i32>) -> AdapterStep {
        self.adapter.on_process_exit(code, signal)
    }
}

/// What the server has open and still has to do, by its own time, to compare at every step with what the engine was told
/// by then.
#[derive(Default)]
pub struct Ledger {
    /// Moves with everything that the server says or does.
    pub now: u64,
    /// By request, when it opened and when it was over.
    asks: BTreeMap<String, (u64, Option<u64>)>,
    /// Since when it has something to do that ends in an execution, or runs one.
    busy_since: Option<u64>,
    /// What it says that is this old has arrived.
    pub heard: u64,
}

impl Ledger {
    /// How things stand after something that it did.
    pub fn note(&mut self, open: BTreeSet<String>, is_busy: bool) {
        for (id, (_, closed)) in &mut self.asks {
            if closed.is_none() && !open.contains(id) {
                *closed = Some(self.now);
            }
        }
        for id in open {
            self.asks.entry(id).or_insert((self.now, None));
        }
        self.busy_since = is_busy.then(|| self.busy_since.unwrap_or(self.now));
    }

    /// `closing` are those that are over for one of the two, and the word of it is on its way to the other.
    pub fn check(&self, host: &Host, closing: &BTreeSet<String>) -> Checked {
        if host.is_behind() || host.gave_up.is_some() {
            return Ok(());
        }
        let core = &host.engine.core;
        for id in &core.permissions {
            let closed = self.asks.get(id).map(|it| it.1);
            let is_known = matches!(closed, Some(Some(at)) if at <= self.heard);
            let is_over = is_known && !closing.contains(id);
            prop_assert!(closed.is_some() && !is_over, "{} is still open", id);
        }
        for (id, (opened, closed)) in &self.asks {
            let is_known = *opened <= self.heard && closed.is_none() && !closing.contains(id);
            let is_told = core.permissions.contains(id);
            prop_assert!(is_told || !is_known, "{} isn't open any more", id);
        }
        let is_known = self.busy_since.is_some_and(|since| since <= self.heard);
        prop_assert!(
            !(is_known && core.is_idle()),
            "idle, and the server isn't done"
        );
        Ok(())
    }
}

impl Host {
    pub fn new(adapter: Box<dyn CliAdapter>) -> Self {
        let readiness = Arc::new(Mutex::new(Readiness::NotYet));
        let adapter = Box::new(Watched {
            adapter,
            last: readiness.clone(),
        });
        let mut host = Self {
            engine: Engine::new(adapter, None),
            written: Vec::new(),
            told: Vec::new(),
            now_ms: 0,
            messages: 0,
            interrupted: BTreeMap::new(),
            interrupted_alone: None,
            answered: BTreeSet::new(),
            gave_up: None,
            exited: false,
            readiness,
            opened: BTreeSet::new(),
        };
        host.engine.input(Input::Opened);
        host
    }

    pub fn is_behind(&self) -> bool {
        *self.readiness.lock().unwrap() == Readiness::Behind
    }

    pub fn running(&mut self) -> Option<&mut Ran> {
        self.told.last_mut().filter(|it| it.outcome.is_none())
    }

    /// The lines that it writes.
    pub fn take(&mut self, step: EngineStep) -> Result<Vec<Value>, TestCaseError> {
        for event in step.events {
            self.on_event(event)?;
        }
        let runs = self.running().is_some();
        prop_assert_eq!(runs, self.engine.core.execution.is_some());
        if step.request_signal_interrupt {
            let why = format!("{:?}", self.readiness.lock().unwrap());
            self.gave_up.get_or_insert(why);
        }
        let lines = step.lines_to_write.iter();
        let lines: Vec<Value> = lines.map(|it| serde_json::from_str(it).unwrap()).collect();
        self.written.extend(lines.iter().cloned());
        Ok(lines)
    }

    fn on_event(&mut self, event: Event) -> Checked {
        let mut ends = None;
        match event {
            Event::ExecutionStarted { message_ids } => {
                prop_assert!(self.running().is_none(), "one starts while another runs");
                self.told.push(Ran {
                    alone: message_ids.is_empty(),
                    messages: message_ids,
                    ..Ran::default()
                });
            }
            Event::ExecutionJoined { message_ids } => {
                let running = self.running();
                prop_assert!(running.is_some(), "joins nothing");
                running.unwrap().messages.extend(message_ids);
            }
            Event::Stream {
                text,
                reasoning: false,
            } => {
                let running = self.running();
                prop_assert!(running.is_some(), "a text of nothing: {}", text);
                running.unwrap().text += &text;
            }
            Event::ToolStart { id, .. } => {
                let running = self.running();
                prop_assert!(running.is_some(), "a tool of nothing");
                let before = running.unwrap().tools.insert(id, false);
                prop_assert_eq!(before, None, "a tool starts twice");
            }
            Event::ToolEnd { id, .. } => {
                let running = self.running();
                prop_assert!(running.is_some(), "a tool of nothing");
                let before = running.unwrap().tools.insert(id, true);
                prop_assert_eq!(before, Some(false), "a tool ends twice, or never began");
            }
            Event::ResponseCompleted { .. } => {
                if let Some(running) = self.running() {
                    running.calls += 1;
                }
            }
            Event::PermissionOpened { id, .. } => {
                prop_assert!(self.opened.insert(id.clone()), "{} opens twice", id);
            }
            Event::ExecutionCompleted { text } => ends = Some((Outcome::Completed, text)),
            Event::ExecutionCancelled { .. } => ends = Some((Outcome::Cancelled, String::new())),
            Event::ExecutionError { reason, .. } => {
                ends = Some((Outcome::Failed(reason), String::new()));
            }
            Event::HarnessExited { error, .. } => {
                self.exited = true;
                self.gave_up.get_or_insert(error.unwrap_or_default());
            }
            _ => {}
        }
        if let Some((outcome, answer)) = ends {
            let running = self.running();
            prop_assert!(running.is_some(), "nothing ends");
            let running = running.unwrap();
            (running.outcome, running.answer) = (Some(outcome), answer);
            if running.alone {
                self.interrupted_alone = None;
            }
        }
        Ok(())
    }

    pub fn message(&mut self, may_join: bool) -> Input {
        self.messages += 1;
        let id = format!("m{}", self.messages);
        let text = format!("text of {id}");
        Input::Message { id, text, may_join }
    }

    /// Remembers what it is for.
    pub fn interrupt(&mut self, latest: bool) -> Option<Input> {
        let core = &self.engine.core;
        let target_message_id = match (&core.execution, latest) {
            (_, true) => Some(core.messages.last()?.id.clone()),
            (Some(execution), false) => execution.message_ids.first().cloned(),
            (None, false) => return None,
        };
        let is_the_persons =
            core.is_shared && core.execution.as_ref().is_some_and(|it| it.began_alone);
        match &target_message_id {
            Some(id) => {
                let state = core.message(id).unwrap().state;
                if state == MessageState::Sending
                    || state == MessageState::Started && !is_the_persons
                {
                    self.interrupted.entry(id.clone()).or_insert(self.now_ms);
                }
            }
            None if !is_the_persons => {
                self.interrupted_alone.get_or_insert(self.now_ms);
            }
            None => {}
        }
        Some(Input::Interrupt {
            interrupt_id: "the-interrupt".into(),
            target_message_id,
        })
    }

    pub fn answer(&mut self, allow: bool) -> Option<Input> {
        let open = self.engine.core.permissions.iter();
        let id = open.clone().find(|it| !self.answered.contains(*it));
        let id = id.or(open.clone().next())?.clone();
        self.answered.insert(id.clone());
        Some(Input::Answer {
            id,
            allow,
            message: None,
        })
    }

    pub fn state(&self, id: &str) -> MessageState {
        self.engine.core.message(id).unwrap().state
    }

    /// Whether the execution that runs is one that a host wants to be over.
    pub fn wants_it_over(&self) -> bool {
        let Some(execution) = &self.engine.core.execution else {
            return false;
        };
        if self.engine.core.is_shared && execution.began_alone {
            return false;
        }
        let mut ids = execution.message_ids.iter();
        ids.any(|id| self.interrupted.contains_key(id)) || self.interrupted_alone.is_some()
    }

    pub fn check_deadlines(&self) -> Checked {
        if self.exited || self.gave_up.is_some() {
            return Ok(());
        }
        let Some(execution) = &self.engine.core.execution else {
            return Ok(());
        };
        if self.engine.core.is_shared && execution.began_alone {
            return Ok(());
        }
        let since = execution.message_ids.iter();
        let since = since.filter_map(|id| self.interrupted.get(id));
        for since in since.chain(self.interrupted_alone.iter()) {
            let waited = self.now_ms - since;
            // It was to be interrupted before it began, and the time runs from its start. A tick may be late.
            prop_assert!(
                waited <= 3 * INTERRUPT_LIMIT_MS,
                "an interrupt waits for {} ms",
                waited
            );
        }
        Ok(())
    }
}

/// Whether what was told is what ran, in the same order. One that may be missing may also be told as far as it was known,
/// and as gone.
pub fn compare(told: &[Ran], ran: &[Ran], may_miss: impl Fn(usize) -> bool) -> Checked {
    let gone = Some(Outcome::Failed("protocol_changed".into()));
    // How much of what was told may be of those before. Two that did nothing look the same.
    let mut upto = BTreeSet::from([0]);
    for (at, it) in ran.iter().enumerate() {
        let mut next = BTreeSet::new();
        for from in upto {
            let as_gone = |known: &Ran| {
                known.outcome == gone
                    && it.messages.starts_with(&known.messages)
                    && it.text.starts_with(&known.text)
            };
            let missing = may_miss(at);
            if missing {
                next.insert(from);
            }
            if told
                .get(from)
                .is_some_and(|known| known == it || missing && as_gone(known))
            {
                next.insert(from + 1);
            }
        }
        upto = next;
    }
    prop_assert!(
        upto.contains(&told.len()),
        "told {:#?}\nran {:#?}",
        told,
        ran
    );
    Ok(())
}

/// Few by default, and more with `PROPTEST_CASES`.
pub fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let is_asked = std::env::var_os("PROPTEST_CASES").is_some();
    ProptestConfig {
        cases: if is_asked { default.cases } else { 500 },
        failure_persistence: None,
        max_shrink_iters: 20_000,
        ..default
    }
}
