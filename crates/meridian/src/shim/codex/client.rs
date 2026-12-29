//! Codex's side of the chat's client: it runs [`Talk`] beside the proxy.
//!
//! The proxy tells it of each message before that goes on. It reads the thread's files on threads of their own, so a message
//! waits for nothing but a prompt of the person's, and that for `chat::PROMPT_LIMIT` at most.

use crate::shim::chat::{Act, Chat, Given};
use crate::shim::client;
use crate::transport::Home;
use crate::wire::{AsksPerson, Fate, ShimOf, duration, now_ms, utc};
use meridian_engine::ExitOutcome;
use meridian_engine::adapter::codex_tui::{Gift, Look, News, Prompt, Seen, Talk};
use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::rc::{Rc, Weak};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::sleep;

/// Between two looks into the files while it is open what became of an offer.
const LOOK_AGAIN: Duration = Duration::from_secs(2);

pub struct Client {
    chat: Rc<client::Client>,
    state: RefCell<State>,
    look: Notify,
    looking: Mutex<()>,
}

struct State {
    talk: Talk,
    /// The TUI's connections so far.
    links: u64,
    link: Option<Ends>,
    held: VecDeque<(Prompt, oneshot::Sender<String>)>,
    /// Conversations and offers to look for there. The daemon may ask before the TUI has opened the one that it goes on with.
    finds: Vec<(String, String)>,
    /// What the TUI was told to show of what the person is asked to permit, since the conversation came on the screen. It can't
    /// take that back.
    were_shown: BTreeSet<String>,
}

/// The ways to both ends of a connection of the TUI's.
pub struct Ends {
    pub server: UnboundedSender<String>,
    pub tui: UnboundedSender<String>,
}

impl Client {
    pub fn start(home: Home, shim: ShimOf) -> Rc<Self> {
        let state = State {
            talk: Talk::default(),
            links: 0,
            link: None,
            held: VecDeque::new(),
            finds: Vec::new(),
            were_shown: BTreeSet::new(),
        };
        let client = Rc::new_cyclic(|this: &Weak<Self>| {
            let this = this.clone();
            let hand_over = move |act| {
                if let Some(this) = this.upgrade() {
                    this.act(act);
                }
            };
            Self {
                chat: client::Client::start(home, shim, hand_over),
                state: RefCell::new(state),
                look: Notify::new(),
                looking: Mutex::new(()),
            }
        });
        spawn_local(client.clone().keep_looking());
        client
    }

    /// Returns its number.
    pub fn link(&self, ends: Ends) -> u64 {
        let state = &mut *self.state.borrow_mut();
        state.links += 1;
        state.link = Some(ends);
        state.links
    }

    pub fn unlink(self: &Rc<Self>, number: u64) {
        if self.state.borrow().links != number {
            return;
        }
        self.state.borrow_mut().link = None;
        self.with(Talk::disconnected);
    }

    /// What `look` learns of a message has its consequences once it returns.
    pub fn with<T>(self: &Rc<Self>, look: impl FnOnce(&mut Talk) -> T) -> T {
        let (done, news) = {
            let talk = &mut self.state.borrow_mut().talk;
            (look(talk), talk.news())
        };
        self.tell(news);
        done
    }

    /// The request that goes to the server for it, which comes in time in any case.
    pub fn prompt(&self, prompt: Prompt) -> oneshot::Receiver<String> {
        let (sender, request) = oneshot::channel();
        let native_id = prompt.native_id.clone();
        self.state.borrow_mut().held.push_back((prompt, sender));
        self.chat.run(|chat| chat.prompt(native_id));
        request
    }

    /// Looks a last time at what the server has written, and tells the daemon. Without the server's end that proves only what is
    /// there.
    pub async fn leave(self: &Rc<Self>, ended: Option<&ExitOutcome>) {
        self.look_now(ended).await;
        self.chat.settled().await;
    }

    fn tell(self: &Rc<Self>, news: Vec<News>) {
        if news.is_empty() {
            return;
        }
        self.chat.run(|chat| {
            for it in news {
                match it {
                    News::Shown { native_id } => {
                        chat.switched(native_id);
                        let state = &mut *self.state.borrow_mut();
                        state.were_shown.clear();
                        self.find(state);
                    }
                    News::Began { native_id } => chat.turn_began(&native_id),
                    News::Wrote { native_id } => chat.wrote(&native_id),
                    News::Ended {
                        native_id,
                        is_by_itself,
                        context_tokens,
                    } => chat.turn_ended(native_id, is_by_itself, context_tokens),
                    News::Waits { native_id } => chat.waits(&native_id),
                    News::Look => self.look.notify_one(),
                    News::Settled { offer, fate } => chat.settle(offer, fate),
                    News::TakesNothing { native_id } => chat.takes_nothing(&native_id),
                }
            }
        });
    }

    fn act(self: &Rc<Self>, act: Act) {
        let news = {
            let state = &mut *self.state.borrow_mut();
            self.do_with(state, act);
            state.talk.news()
        };
        self.tell(news);
    }

    fn do_with(self: &Rc<Self>, state: &mut State, act: Act) {
        let never_arrived = |given: Given| {
            let settle = |chat: &mut Chat| chat.settle(given.offer, Fate::NotArrived);
            self.chat.run(settle);
        };
        match act {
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
                    _ => never_arrived(given),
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
                    None => given.into_iter().for_each(never_arrived),
                }
            }
            Act::Find { native_id, offer } => {
                state.finds.push((native_id, offer));
                self.find(state);
            }
            Act::Show { open, others } => state.show_asks(&open, others),
            Act::Say(_) | Act::End => {}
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
                client.chat.run(|chat| chat.settle(offer, fate));
            });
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
