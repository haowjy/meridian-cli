//! OpenCode's side of the chat's client: it runs [`Talk`] beside the proxy, and gives its server what the daemon has for the chat.
//!
//! **Each conversation has a [`Gate`]**, through which all the person's requests to it go. They wait there only while OpenCode owes
//! the answer to a post of ours, and that for [`POST_LIMIT`] at most, once in the life of a server.

use super::server::{Server, said};
use crate::shim::chat::{Act, Chat, Given};
use crate::shim::client::{self, in_words};
use crate::transport::Home;
use crate::wire::{AsksPerson, Fate, ShimOf, now_ms};
use hyper::StatusCode;
use hyper::body::Bytes;
use meridian_engine::adapter::HttpRequest;
use meridian_engine::adapter::opencode_tui::{
    Asks, Gate, Gift, Heard, News, Posted, Room, Talk, ask_for_active, ask_for_inbox,
    ask_for_message, ask_for_session, give, is_there, notice, posted,
};
use meridian_engine::events::HarnessEvent;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, oneshot};
use tokio::task::spawn_local;
use tokio::time::timeout;

/// After this a prompt goes on, whatever became of what was to go along.
const PROMPT_LIMIT: Duration = Duration::from_millis(500);
/// How long OpenCode has to answer a post.
const POST_LIMIT: Duration = Duration::from_secs(5);
/// It takes a box away by one that is over at once.
const NO_TIME: u64 = 1;

pub struct Client {
    server: Rc<Server>,
    chat: Rc<client::Client>,
    state: RefCell<State>,
    /// The answer to a post is there, or nobody waits for it any more.
    opened: Notify,
    is_ending: Cell<bool>,
}

struct State {
    talk: Talk,
    gates: BTreeMap<String, Gate>,
    /// The prompts that may take something along, in the order in which the chat was told of them.
    held: VecDeque<oneshot::Sender<()>>,
    /// The ways into the TUIs' streams of events, by their numbers. A stream ends once its way is gone.
    streams: BTreeMap<u64, UnboundedSender<Bytes>>,
    /// Those of the tabs that the TUIs have, and of the chat itself.
    directories: BTreeSet<String>,
    /// What the person is asked to permit, if there is anything, and how many more wait after that.
    asks: Option<(Vec<AsksPerson>, usize)>,
}

/// A request of the person's that has no answer yet.
pub struct Theirs {
    client: Rc<Client>,
    native_id: String,
}

impl Drop for Theirs {
    fn drop(&mut self) {
        self.client.gate(&self.native_id, Gate::answered);
    }
}

impl Client {
    pub fn start(home: Home, shim: ShimOf, server: Rc<Server>, directory: &Path) -> Rc<Self> {
        let state = State {
            talk: Talk::default(),
            gates: BTreeMap::new(),
            held: VecDeque::new(),
            streams: BTreeMap::new(),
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
                opened: Notify::new(),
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

    /// From here on nothing of ours gets between it and what it finds.
    pub fn came(self: &Rc<Self>, native_id: &str) -> Theirs {
        self.gate(native_id, Gate::came);
        Theirs {
            client: self.clone(),
            native_id: native_id.to_owned(),
        }
    }

    /// Returns whether they were elsewhere before.
    pub fn show(&self, native_id: &str) -> bool {
        self.with(|talk| talk.show(native_id))
    }

    /// Returns when the request may go on.
    pub async fn hold(&self, native_id: &str, asks: Asks, body: &Value) {
        let takes_something = self.with(|talk| talk.on_request(native_id, asks, body));
        self.pass_gate(native_id).await;
        if takes_something {
            let (sender, may_go) = oneshot::channel();
            self.state.borrow_mut().held.push_back(sender);
            self.chat.run(|chat| chat.prompt(native_id.to_owned()));
            let _ = timeout(PROMPT_LIMIT, may_go).await;
        }
    }

    pub async fn pass_gate(&self, native_id: &str) {
        while self.gate(native_id, |gate| gate.is_shut()) {
            self.opened.notified().await;
        }
    }

    /// OpenCode didn't take what the person sent.
    pub fn refused(&self, native_id: &str) {
        self.with(|talk| talk.waits(native_id));
    }

    /// A TUI has a stream of events. Returns its number.
    pub fn link(&self, way: UnboundedSender<Bytes>) -> u64 {
        let state = &mut *self.state.borrow_mut();
        let number = state.talk.connected();
        state.streams.insert(number, way);
        number
    }

    pub fn unlink(&self, number: u64) {
        self.state.borrow_mut().streams.remove(&number);
        self.with(|talk| talk.disconnected(number));
    }

    pub fn on_event(self: &Rc<Self>, number: u64, event: &str) -> Heard {
        self.with(|talk| talk.on_event(number, event))
    }

    /// The TUI hears of it again if it can't be declined: it then connects anew and asks for what is open.
    pub fn decline(self: &Rc<Self>, number: u64, ask: HttpRequest) {
        let client = self.clone();
        spawn_local(async move {
            let answer = client.server.ask(ask).await;
            if !matches!(
                answer,
                Ok((StatusCode::NO_CONTENT | StatusCode::NOT_FOUND, _))
            ) {
                client.state.borrow_mut().streams.remove(&number);
            }
        });
    }

    /// A stream has begun. Returns what runs, as far as that has changed.
    pub async fn catch_up(&self, number: u64) -> Vec<HarnessEvent> {
        self.state.borrow().show_asks(Some(number));
        match self.server.ask(ask_for_active()).await {
            Ok((StatusCode::OK, body)) => self.with(|talk| talk.on_active(number, &body["data"])),
            _ => Vec::new(),
        }
    }

    /// The TUI has a tab there.
    pub fn is_in(&self, directory: String) {
        let state = &mut *self.state.borrow_mut();
        if state.directories.insert(directory) {
            state.show_asks(None);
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
                match (held, given) {
                    (held, Some(given)) => self.start_to_give(chat, given, held),
                    (Some(held), None) => drop(held.send(())),
                    (None, None) => {}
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
                    state.show_asks(None);
                } else if was_shown {
                    state.put(None, "[Meridian]", NO_TIME);
                }
            }
            Act::Say(_) | Act::End => {}
        }
    }

    /// `prompt`: what it is to go along with, which goes on once this is dropped.
    fn start_to_give(
        self: &Rc<Self>,
        chat: &mut Chat,
        given: Given,
        prompt: Option<oneshot::Sender<()>>,
    ) {
        let along = prompt.is_some();
        let is_wanted = prompt.as_ref().is_none_or(|it| !it.is_closed());
        if !is_wanted || !self.gate(&given.native_id, |gate| gate.ask(&given.offer, along)) {
            return chat.settle(given.offer, Fate::NotArrived);
        }
        let client = self.clone();
        spawn_local(async move {
            let fate = client.give(&given, prompt.as_ref()).await;
            client.gate(&given.native_id, |gate| gate.is_over(&given.offer));
            client.opened.notify_waiters();
            client.chat.run(|chat| chat.settle(given.offer, fate));
        });
    }

    async fn give(&self, given: &Given, prompt: Option<&oneshot::Sender<()>>) -> Fate {
        let Given {
            offer, native_id, ..
        } = given;
        let along = prompt.is_some();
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
        let is_wanted = match prompt {
            Some(prompt) => !prompt.is_closed(),
            // Nobody has stopped anything meanwhile, or gone elsewhere.
            None => self.state.borrow().talk.boundary() == stands,
        };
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
                // The person's requests wait no longer.
                self.gate(native_id, |gate| gate.is_over(offer));
                self.opened.notify_waiters();
                self.with(Talk::lost_one);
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
    /// In a corner of each TUI, or of this one, until the first request is over.
    fn show_asks(&self, only: Option<u64>) {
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
        self.put(only, &lines.join("\n"), left.max(NO_TIME));
    }

    fn put(&self, only: Option<u64>, lines: &str, for_ms: u64) {
        let now = now_ms();
        let events = self.directories.iter();
        let events = events.map(|it| format!("data: {}\n\n", notice(it, lines, now, for_ms)));
        let events = Bytes::from(events.collect::<String>());
        let streams = self.streams.iter();
        for (_, way) in streams.filter(|(number, _)| only.is_none_or(|it| it == **number)) {
            let _ = way.send(events.clone());
        }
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
        News::TakesNothing { native_id } => chat.takes_nothing(&native_id),
    }
}
