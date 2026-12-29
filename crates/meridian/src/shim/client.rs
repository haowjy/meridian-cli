//! The client of a person's chat whose CLI has a server: it runs [`Chat`] and [`Talk`] beside the proxy, and stays for as long
//! as the server does, over every connection of the TUI's and every daemon.
//!
//! The proxy tells it of each message before that goes on. It reads the thread's files on threads of their own, so a message
//! waits for nothing but a prompt of the person's, and that for `chat::PROMPT_LIMIT` at most.

use super::chat::{Act, Chat, Given};
use crate::transport::Home;
use crate::wire::{
    AsksPerson, ChatAnswer, ChatWord, ClientResponse, Fate, HeldUp, Opening, ShimOf, duration,
    now_ms, utc,
};
use meridian_engine::ExitOutcome;
use meridian_engine::adapter::codex_tui::{Gift, Look, News, Prompt, Seen, Talk};
use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::{sleep, timeout};

/// Between two looks into the files while it is open what became of an offer.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Between two tries to reach a daemon. The shim itself starts one if there is none.
const FIRST_WAIT: Duration = Duration::from_millis(250);
const LONGEST_WAIT: Duration = Duration::from_secs(8);
/// How long the daemon has to take down what became of the last offers, once the server has ended.
const LAST_WORD_LIMIT: Duration = Duration::from_secs(1);

pub struct Client {
    state: RefCell<State>,
    /// The time at which it has to be woken may be another one.
    changed: Notify,
    look: Notify,
    /// The daemon has said something, or is gone.
    heard: Notify,
    looking: Mutex<()>,
}

struct State {
    chat: Chat,
    talk: Talk,
    /// The TUI's connections so far.
    links: u64,
    link: Option<Ends>,
    daemon: Option<UnboundedSender<ChatWord>>,
    held: VecDeque<(Prompt, oneshot::Sender<String>)>,
    /// Conversations and offers to look for there. The daemon may ask before the TUI has opened the one that it goes on with.
    finds: Vec<(String, String)>,
    /// What the TUI was told to show of what the person is asked to permit, since the conversation came on the screen. It can't
    /// take that back.
    were_shown: BTreeSet<String>,
    is_over: bool,
}

/// The ways to both ends of a connection of the TUI's.
pub struct Ends {
    pub server: UnboundedSender<String>,
    pub tui: UnboundedSender<String>,
}

impl Client {
    pub fn start(home: Home, shim: ShimOf) -> Rc<Self> {
        let state = State {
            chat: Chat::new(format!("{}.{}", std::process::id(), now_ms())),
            talk: Talk::default(),
            links: 0,
            link: None,
            daemon: None,
            held: VecDeque::new(),
            finds: Vec::new(),
            were_shown: BTreeSet::new(),
            is_over: false,
        };
        let client = Rc::new(Self {
            state: RefCell::new(state),
            changed: Notify::new(),
            look: Notify::new(),
            heard: Notify::new(),
            looking: Mutex::new(()),
        });
        spawn_local(client.clone().keep_time());
        spawn_local(client.clone().keep_looking());
        spawn_local(client.clone().follow(home, shim));
        client
    }

    /// Returns its number.
    pub fn link(self: &Rc<Self>, ends: Ends) -> u64 {
        let state = &mut *self.state.borrow_mut();
        state.links += 1;
        state.link = Some(ends);
        state.links
    }

    pub fn unlink(self: &Rc<Self>, number: u64) {
        if self.state.borrow().links != number {
            return;
        }
        self.run(|state| {
            state.link = None;
            state.talk.disconnected();
            // No turn of ours can start, and nobody hears how one ends.
            state.chat.waits();
        });
    }

    /// What `look` learns of a message has its consequences once it returns.
    pub fn with<T>(self: &Rc<Self>, look: impl FnOnce(&mut Talk) -> T) -> T {
        self.run(|state| look(&mut state.talk))
    }

    /// The request that goes to the server for it, which comes in time in any case.
    pub fn prompt(self: &Rc<Self>, prompt: Prompt) -> oneshot::Receiver<String> {
        let (sender, request) = oneshot::channel();
        self.run(|state| {
            let native_id = prompt.native_id.clone();
            state.held.push_back((prompt, sender));
            state.chat.prompt(native_id);
        });
        request
    }

    /// Looks a last time at what the server has written, and tells the daemon. Without the server's end that proves only what is
    /// there.
    pub async fn leave(self: &Rc<Self>, ended: Option<&ExitOutcome>) {
        self.look_now(ended).await;
        let is_done = || {
            let state = self.state.borrow();
            state.daemon.is_none() || state.chat.is_all_settled()
        };
        let settled = async {
            while !is_done() {
                self.heard.notified().await;
            }
        };
        let _ = timeout(LAST_WORD_LIMIT, settled).await;
    }

    fn run<T>(self: &Rc<Self>, step: impl FnOnce(&mut State) -> T) -> T {
        let state = &mut *self.state.borrow_mut();
        let now_ms = now_ms();
        state.chat.tick(now_ms);
        state.talk.tick(now_ms);
        let before = state.next();
        let done = step(state);
        loop {
            let news = state.talk.news();
            for it in news.iter().cloned() {
                self.tell(state, it);
            }
            let acts = state.chat.acts();
            if news.is_empty() && acts.is_empty() {
                break;
            }
            for act in acts {
                self.act(state, act);
            }
        }
        if state.next() != before {
            self.changed.notify_one();
        }
        done
    }

    fn tell(self: &Rc<Self>, state: &mut State, news: News) {
        let chat = &mut state.chat;
        match news {
            News::Shown { native_id } => {
                chat.switched(native_id);
                state.were_shown.clear();
                self.find(state);
            }
            News::Began => chat.turn_began(),
            News::Wrote => chat.wrote(),
            News::Ended {
                native_id,
                is_by_itself,
                context_tokens,
            } => chat.turn_ended(native_id, is_by_itself, context_tokens),
            News::Waits => chat.waits(),
            News::Look => self.look.notify_one(),
            News::Settled { offer, fate } => chat.settle(offer, fate),
            News::StartsNoTurn => chat.lacks(HeldUp::OnlyWithPrompt),
            News::TakesNothing => chat.lacks(HeldUp::NotWithThisCli),
            News::ToServer(message) => {
                if let Some(link) = &state.link {
                    let _ = link.server.send(message);
                }
            }
            News::ToTui(message) => {
                if let Some(link) = &state.link {
                    let _ = link.tui.send(message);
                }
            }
        }
    }

    fn act(self: &Rc<Self>, state: &mut State, act: Act) {
        match act {
            Act::Say(word) => {
                if let Some(daemon) = &state.daemon {
                    let _ = daemon.send(word);
                }
            }
            Act::Start(given) => {
                let server = state.link.as_ref().map(|it| &it.server);
                let server = server.filter(|it| !it.is_closed());
                let now = utc(now_ms());
                let request = server.and_then(|_| state.talk.start(gift(&given), &now));
                match (server, request) {
                    (Some(server), Some(request)) => {
                        let _ = server.send(request);
                        self.look.notify_one();
                    }
                    _ => state.chat.settle(given.offer, Fate::NotArrived),
                }
            }
            Act::LetGo(given) => {
                let held = state.held.pop_front();
                match held.filter(|(_, sender)| !sender.is_closed()) {
                    Some((prompt, sender)) => {
                        let request = state.talk.let_go(prompt, given.as_ref().map(gift));
                        let _ = sender.send(request);
                        self.look.notify_one();
                    }
                    // The TUI's connection broke off, and its prompt with it.
                    None => {
                        if let Some(given) = given {
                            state.chat.settle(given.offer, Fate::NotArrived);
                        }
                    }
                }
            }
            Act::Find { native_id, offer } => {
                state.finds.push((native_id, offer));
                self.find(state);
            }
            Act::Show { open, others } => state.show_asks(&open, others),
            Act::End => {
                state.is_over = true;
                state.daemon = None;
            }
        }
    }

    fn find(self: &Rc<Self>, state: &mut State) {
        let is_open = |it: &mut (String, String)| state.talk.is_open(&it.0);
        for (native_id, offer) in state.finds.extract_if(.., is_open) {
            let look = state.talk.look_for(&offer, &native_id);
            let client = self.clone();
            spawn_local(async move {
                let is_there = match look {
                    Some(look) => read(look).await.is_whole(),
                    None => false,
                };
                // The model may have read what isn't saved, and whoever knew is gone.
                let fate = match is_there {
                    true => Fate::Arrived,
                    false => Fate::Unknown,
                };
                client.run(|state| state.chat.settle(offer, fate));
            });
        }
    }

    async fn keep_time(self: Rc<Self>) {
        loop {
            let next = self.state.borrow().next();
            let wait = next.map(|at| Duration::from_millis(at.saturating_sub(now_ms())));
            tokio::select! {
                () = self.changed.notified() => {}
                () = sleep(wait.unwrap_or_default()), if wait.is_some() => self.run(|_| ()),
            }
        }
    }

    async fn keep_looking(self: Rc<Self>) {
        loop {
            let is_open = self.state.borrow().talk.waits_for_files();
            tokio::select! {
                () = self.look.notified() => {}
                () = sleep(LOOK_AGAIN), if is_open => {}
            }
            self.look_now(None).await;
        }
    }

    async fn look_now(self: &Rc<Self>, ended: Option<&ExitOutcome>) {
        let _alone = self.looking.lock().await;
        let looks = self.state.borrow_mut().talk.to_look(ended);
        for look in looks {
            let seen = read(look).await;
            self.with(|talk| talk.looked(seen));
        }
    }

    /// The daemon, for good: it connects again whenever it is gone.
    async fn follow(self: Rc<Self>, home: Home, shim: ShimOf) {
        let hello = Opening::Chat(shim);
        let mut wait = FIRST_WAIT;
        while !self.state.borrow().is_over {
            if let Ok(mut daemon) = home.connect().await
                && daemon.send(&hello).await.is_ok()
                && matches!(daemon.receive().await, Ok(Some(ClientResponse::Done)))
            {
                wait = FIRST_WAIT;
                let (sender, mut words) = unbounded_channel();
                self.run(|state| {
                    state.daemon = Some(sender);
                    state.chat.connected();
                });
                loop {
                    tokio::select! {
                        word = words.recv() => match word {
                            Some(word) if daemon.send(&word).await.is_ok() => {}
                            _ => break,
                        },
                        answer = daemon.receive::<ChatAnswer>() => match answer {
                            Ok(Some(answer)) => {
                                self.run(|state| state.chat.hear(answer));
                                self.heard.notify_one();
                            }
                            _ => break,
                        },
                    }
                }
                self.run(|state| {
                    state.daemon = None;
                    state.chat.disconnected();
                });
                self.heard.notify_one();
            }
            sleep(wait).await;
            wait = LONGEST_WAIT.min(wait * 2);
        }
    }
}

impl State {
    /// What the person hasn't been shown yet.
    fn show_asks(&mut self, open: &[AsksPerson], others: usize) {
        let key = |it: &AsksPerson| format!("{} {}", it.answer, it.until_ms);
        self.were_shown
            .retain(|shown| open.iter().any(|it| key(it) == *shown));
        let now = now_ms();
        for it in open {
            let AsksPerson {
                spawn,
                tool,
                detail,
                answer,
                until_ms,
            } = it;
            let left = duration(until_ms.saturating_sub(now) / 1000);
            let mut lines = vec![
                format!("[Meridian] {spawn} asks you to let it use {tool} {detail}"),
                format!("Within {left}, in another terminal: {answer}"),
            ];
            if others > 0 {
                lines.push(format!("More that wait for you after these: {others}"));
            }
            let is_new = !self.were_shown.contains(&key(it));
            if is_new
                && let Some(link) = &self.link
                && let Some(notice) = self.talk.notice(&lines, now, &utc(now))
                && link.tui.send(notice).is_ok()
            {
                self.were_shown.insert(key(it));
            }
        }
    }

    fn next(&self) -> Option<u64> {
        self.chat.next().into_iter().chain(self.talk.next()).min()
    }
}

fn gift(given: &Given) -> Gift<'_> {
    Gift {
        offer: &given.offer,
        native_id: &given.native_id,
        text: &given.text,
        shown: given.shown.as_deref(),
    }
}

async fn read(look: Look) -> Seen {
    let seen = spawn_blocking(|| look.read()).await;
    let seen = seen.expect("reading doesn't panic");
    if let Some(problem) = seen.problem() {
        eprintln!("can't look for an offer: {problem}");
    }
    seen
}
