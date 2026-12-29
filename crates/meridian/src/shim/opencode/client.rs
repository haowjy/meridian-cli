//! OpenCode's side of the chat's client: it runs [`Talk`] beside the proxy, and gives its server what the daemon has for the chat.
//!
//! **Each conversation has a [`Gate`]**, through which all the person's requests to it go. Each waits there for [`LIMIT`] at most,
//! whatever it waits for. Only a post of ours that begins a turn may keep them for longer, up to [`POST_LIMIT`], but once that is
//! over no turn of ours starts any more, so this happens once in the life of a server.
//!
//! **A prompt is somebody's until OpenCode has taken it** ([`Theirs`]). However else it ends, the chat hears in one place that no
//! turn comes of it.

use super::server::{Server, said};
use crate::shim::chat::{Act, Chat, Given};
use crate::shim::client::{self, in_words};
use crate::transport::Home;
use crate::wire::{AsksPerson, Fate, HeldUp, ShimOf, now_ms};
use hyper::Response;
use hyper::body::Bytes;
use meridian_engine::adapter::opencode_tui::{
    Asks, Gate, Gift, Lack, News, Posted, Room, Said, Talk, ask_for_active, ask_for_inbox,
    ask_for_message, ask_for_session, give, is_there, notice, posted,
};
use meridian_engine::events::HarnessEvent;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::Path;
use std::pin::pin;
use std::rc::{Rc, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::spawn_local;
use tokio::time::{Instant, timeout, timeout_at};

/// How long a request of the person's waits here in all, for what came before it and for what is to go along. And after how long
/// without an answer the chat says that one is open.
const LIMIT: Duration = Duration::from_millis(500);
/// How long OpenCode has to answer a post.
const POST_LIMIT: Duration = Duration::from_secs(5);
/// It takes a box away by one that is over at once.
const NO_TIME: u64 = 1;

pub struct Client {
    server: Rc<Server>,
    chat: Rc<client::Client>,
    state: RefCell<State>,
    /// Something about a gate is different.
    moved: Notify,
    is_ending: Cell<bool>,
}

struct State {
    talk: Talk,
    gates: BTreeMap<String, Gate>,
    /// The prompts that the chat was told of and hasn't let go, in this order: their conversations and numbers.
    held: VecDeque<(String, u64)>,
    /// The ways into the TUIs' streams of events. Those that are closed go with the next box.
    streams: Vec<UnboundedSender<Bytes>>,
    /// Those of the tabs that the TUIs have, and of the chat itself.
    directories: BTreeSet<String>,
    /// What the person is asked to permit, if there is anything, and how many more wait after that.
    asks: Option<(Vec<AsksPerson>, usize)>,
}

/// A request of the person's that the gate has let through, and that has no answer yet.
pub struct Theirs {
    client: Rc<Client>,
    native_id: String,
    number: u64,
    /// It goes on by then.
    until: Instant,
    /// The person expects a turn of it, and OpenCode hasn't taken it.
    is_owed: Cell<bool>,
}

impl Theirs {
    fn gate<T>(&self, step: impl FnOnce(&mut Gate, u64) -> T) -> T {
        let number = self.number;
        self.client.gate(&self.native_id, |gate| step(gate, number))
    }

    async fn once(&self, is_so: impl Fn(&Gate, u64) -> bool) {
        while !self.gate(|gate, number| is_so(gate, number)) {
            self.client.moved.notified().await;
        }
    }

    /// Something for the agent. Returns when it may go on.
    pub async fn hold(&self, asks: Asks, body: &Value) {
        let native_id = &self.native_id;
        self.is_owed.set(asks.is_for_a_turn());
        if !(self.client).with(|talk| talk.on_request(native_id, asks, body)) {
            return;
        }
        if Instant::now() < self.until {
            self.gate(Gate::hold);
        }
        let held = (native_id.clone(), self.number);
        self.client.state.borrow_mut().held.push_back(held);
        self.client.chat.run(|chat| chat.prompt(native_id.clone()));
        let is_let_go = |gate: &Gate, number| !gate.is_held(number);
        let _ = timeout_at(self.until, self.once(is_let_go)).await;
        self.gate(Gate::let_go);
    }

    /// Its answer.
    pub async fn send<T>(
        &self,
        answer: impl Future<Output = io::Result<Response<T>>>,
    ) -> io::Result<Response<T>> {
        self.gate(Gate::sent);
        self.client.moved.notify_waiters();
        let mut answer = pin!(answer);
        let answer = match timeout(LIMIT, &mut answer).await {
            Ok(answer) => answer?,
            Err(_) => {
                self.gate(Gate::leave_open);
                self.client.has_moved(&self.native_id);
                answer.await?
            }
        };
        if answer.status().is_success() {
            self.is_owed.set(false);
        }
        Ok(answer)
    }
}

/// It is answered, or the TUI doesn't wait for that any more, or it couldn't be sent.
impl Drop for Theirs {
    fn drop(&mut self) {
        self.gate(Gate::answered);
        self.client.has_moved(&self.native_id);
        if self.is_owed.get() {
            self.client.with(|talk| talk.waits(&self.native_id));
        }
    }
}

impl Client {
    pub fn start(home: Home, shim: ShimOf, server: Rc<Server>, directory: &Path) -> Rc<Self> {
        let state = State {
            talk: Talk::default(),
            gates: BTreeMap::new(),
            held: VecDeque::new(),
            streams: Vec::new(),
            directories: BTreeSet::from([directory.to_string_lossy().into_owned()]),
            asks: None,
        };
        Rc::new_cyclic(|this: &Weak<Self>| {
            let this = this.clone();
            let hand_over = move |chat: &mut Chat, act| {
                if let Some(this) = this.upgrade() {
                    this.act(chat, act);
                }
            };
            Self {
                server,
                chat: client::Client::start(home, shim, hand_over),
                state: RefCell::new(state),
                moved: Notify::new(),
                is_ending: Cell::new(false),
            }
        })
    }

    fn gate<T>(&self, native_id: &str, step: impl FnOnce(&mut Gate) -> T) -> T {
        let gates = &mut self.state.borrow_mut().gates;
        step(gates.entry(native_id.to_owned()).or_default())
    }

    /// What `step` learns has its consequences once it returns.
    fn with<T>(&self, step: impl FnOnce(&mut Talk) -> T) -> T {
        let (done, news) = {
            let talk = &mut self.state.borrow_mut().talk;
            (step(talk), talk.news())
        };
        if !news.is_empty() {
            self.chat.run(|chat| {
                for it in news {
                    tell(chat, it);
                }
            });
        }
        done
    }

    /// Those who wait for it look again, and the chat hears whether something there takes long.
    fn has_moved(&self, native_id: &str) {
        self.moved.notify_waiters();
        let is_asked = self.gate(native_id, |gate| gate.has_open());
        self.with(|talk| talk.is_asked(native_id, is_asked));
    }

    /// A request that is here whole: until then it is before nothing. From here on nothing of ours gets between it and what it
    /// finds. Returns when it is its turn.
    pub async fn let_in(self: &Rc<Self>, native_id: &str, begins_a_turn: bool) -> Theirs {
        let number = self.gate(native_id, |gate| gate.came(begins_a_turn));
        // The one before may have been held.
        self.moved.notify_waiters();
        let mut theirs = Theirs {
            client: self.clone(),
            native_id: native_id.to_owned(),
            number,
            until: Instant::now(),
            is_owed: Cell::new(false),
        };
        // The gate shuts only while nothing of theirs is here, so not again before this one is through.
        theirs.once(|gate, _| !gate.is_shut()).await;
        theirs.until = Instant::now() + LIMIT;
        let is_answered = theirs.once(|gate, number| gate.may_pass(number, false));
        if timeout_at(theirs.until, is_answered).await.is_err() {
            theirs
                .once(|gate, number| gate.may_pass(number, true))
                .await;
        }
        theirs
    }

    /// Returns whether they were elsewhere before.
    pub fn show(&self, native_id: &str) -> bool {
        self.with(|talk| talk.show(native_id))
    }

    /// A TUI has a stream of events. It has nothing on its screen yet.
    pub fn link(&self, way: UnboundedSender<Bytes>) {
        let state = &mut *self.state.borrow_mut();
        state.streams.push(way);
        state.show_asks();
    }

    pub fn on_event(&self, event: &str) -> Option<HarnessEvent> {
        self.with(|talk| talk.on_event(event))
    }

    pub fn missed(&self) -> Option<HarnessEvent> {
        self.with(Talk::missed)
    }

    /// Returns what has changed.
    pub async fn look_at_what_runs(&self) -> io::Result<Vec<HarnessEvent>> {
        let active = self.server.ask(ask_for_active()).await?;
        match said(&active) {
            Said::Done(Value::Object(active)) => Ok(self.with(|talk| talk.on_active(active))),
            _ => Err(io::Error::other("OpenCode doesn't say what runs")),
        }
    }

    /// The TUI has a tab there.
    pub fn is_in(&self, directory: String) {
        let state = &mut *self.state.borrow_mut();
        if state.directories.insert(directory) {
            state.show_asks();
        }
    }

    /// OpenCode is given nothing more.
    pub fn end(&self) {
        self.is_ending.set(true);
    }

    /// Whether OpenCode may still begin something of ours.
    pub fn is_giving(&self) -> bool {
        self.state.borrow().gates.values().any(Gate::is_shut)
    }

    pub async fn settled(&self) {
        self.chat.settled().await;
    }

    fn act(self: &Rc<Self>, chat: &mut Chat, act: Act) {
        match act {
            Act::Start(given) => self.start_to_give(chat, given, None),
            Act::LetGo(given) => {
                let held = self.state.borrow_mut().held.pop_front();
                let (native_id, number) = held.expect("the chat was told of a prompt");
                match given {
                    Some(given) => self.start_to_give(chat, given, Some(number)),
                    None => self.let_go(&native_id, number),
                }
            }
            Act::Find { native_id, offer } => {
                let client = self.clone();
                spawn_local(async move {
                    let fate = client.look_for(&native_id, &offer).await;
                    client.chat.run(|chat| chat.settle(offer, fate));
                });
            }
            Act::Show { open, others } => {
                let state = &mut *self.state.borrow_mut();
                let was_shown = state.asks.take().is_some();
                if !open.is_empty() {
                    state.asks = Some((open, others));
                    state.show_asks();
                } else if was_shown {
                    state.put("[Meridian]", NO_TIME);
                }
            }
            Act::Say(_) | Act::End => {}
        }
    }

    fn let_go(&self, native_id: &str, prompt: u64) {
        self.gate(native_id, |gate| gate.let_go(prompt));
        self.moved.notify_waiters();
    }

    /// `along`: the prompt that it is to go along with.
    fn start_to_give(self: &Rc<Self>, chat: &mut Chat, given: Given, along: Option<u64>) {
        if !self.gate(&given.native_id, |gate| gate.ask(&given.offer, along)) {
            if let Some(prompt) = along {
                self.let_go(&given.native_id, prompt);
            }
            return chat.settle(given.offer, Fate::NotArrived);
        }
        let client = self.clone();
        spawn_local(async move {
            let fate = client.give(&given, along).await;
            client.is_over(&given);
            if let Some(prompt) = along {
                client.let_go(&given.native_id, prompt);
            }
            client.chat.run(|chat| chat.settle(given.offer, fate));
        });
    }

    fn is_over(&self, given: &Given) {
        self.gate(&given.native_id, |gate| gate.is_over(&given.offer));
        self.moved.notify_waiters();
    }

    async fn give(&self, given: &Given, along: Option<u64>) -> Fate {
        let Given {
            offer, native_id, ..
        } = given;
        let along = along.is_some();
        let stands = self.state.borrow().talk.boundary();
        match self.room(native_id, along).await {
            Some(Room::Free) => {}
            Some(Room::Waits) => {
                self.with(|talk| talk.waits(native_id));
                return Fate::NotArrived;
            }
            Some(Room::Unreadable) => {
                self.with(|talk| talk.takes_nothing(native_id));
                return Fate::NotArrived;
            }
            Some(Room::Busy) | None => return Fate::NotArrived,
        }
        // Nobody has stopped anything meanwhile, or gone elsewhere. The gate knows whether its prompt still waits.
        let is_wanted = along || self.state.borrow().talk.boundary() == stands;
        if self.is_ending.get() || !is_wanted || !self.gate(native_id, |gate| gate.post(offer)) {
            return Fate::NotArrived;
        }
        let gift = Gift {
            offer,
            native_id,
            text: &given.text,
            shown: given.shown.as_deref(),
        };
        let answer = self.server.ask_within(give(gift, along), POST_LIMIT).await;
        let answer = answer.as_ref().ok();
        match posted(offer, answer.map(|(status, body)| (status.as_u16(), body))) {
            Posted::Arrived => Fate::Arrived,
            Posted::Refused => {
                self.with(|talk| talk.takes_nothing(native_id));
                Fate::NotArrived
            }
            Posted::Unclear => {
                if !along {
                    // The person's requests wait no longer.
                    self.is_over(given);
                    self.with(Talk::lost_one);
                }
                self.look_for(native_id, offer).await
            }
        }
    }

    /// None if OpenCode didn't answer.
    async fn room(&self, native_id: &str, along: bool) -> Option<Room> {
        let ask = |ask| self.server.ask(ask);
        if along {
            let active = ask(ask_for_active()).await.ok()?;
            return Some(Room::by_active(native_id, said(&active)));
        }
        let (active, inbox, session) = tokio::try_join!(
            ask(ask_for_active()),
            ask(ask_for_inbox(native_id)),
            ask(ask_for_session(native_id)),
        )
        .ok()?;
        let room = Room::by_active(native_id, said(&active));
        Some(room.and_by(said(&inbox), said(&session)))
    }

    /// That it isn't there never proves that it wasn't.
    async fn look_for(&self, native_id: &str, offer: &str) -> Fate {
        let looks = async {
            let inbox = self.server.ask(ask_for_inbox(native_id)).await?;
            let message = self.server.ask(ask_for_message(native_id, offer)).await?;
            Ok::<_, io::Error>(is_there(offer, said(&inbox), said(&message)))
        };
        match looks.await {
            Ok(true) => Fate::Arrived,
            Ok(false) | Err(_) => Fate::Unknown,
        }
    }
}

impl State {
    /// In a corner of each TUI, until the first request is over. The one box takes the place of the other.
    fn show_asks(&mut self) {
        let Some((open, others)) = &self.asks else {
            return;
        };
        let now = now_ms();
        let last = open.len() - 1;
        let lines = open.iter().enumerate().flat_map(|(at, it)| {
            let others = if at == last { *others } else { 0 };
            in_words(it, now, others)
        });
        let lines: Vec<_> = lines.collect();
        let until = open.iter().map(|it| it.until_ms).min();
        let left = until.unwrap_or_default().saturating_sub(now);
        self.put(&lines.join("\n"), left.max(NO_TIME));
    }

    fn put(&mut self, lines: &str, for_ms: u64) {
        let now = now_ms();
        let events = self.directories.iter();
        let events = events.map(|it| format!("data: {}\n\n", notice(it, lines, now, for_ms)));
        let events = Bytes::from(events.collect::<String>());
        self.streams.retain(|way| way.send(events.clone()).is_ok());
    }
}

fn tell(chat: &mut Chat, news: News) {
    match news {
        News::Shown { native_id } => chat.switched(native_id),
        News::Began { native_id } => chat.turn_began(&native_id),
        News::Wrote { native_id } => chat.wrote(&native_id),
        News::Ended {
            native_id,
            is_by_itself,
            context_tokens,
        } => chat.turn_ended(native_id, is_by_itself, context_tokens),
        News::Waits { native_id } => chat.waits(&native_id),
        News::Lacks { native_id, lack } => {
            let what = lack.map(|it| match it {
                Lack::TakesNothing => HeldUp::NotWithThisCli,
                Lack::StartsNothing => HeldUp::OnlyWithPrompts,
                Lack::IsAsked => HeldUp::RequestOpen,
            });
            chat.lacks(&native_id, what);
        }
    }
}
