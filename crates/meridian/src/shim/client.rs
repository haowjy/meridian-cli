//! The client of a person's chat whose CLI has a server: it runs [`Chat`], keeps its time and its connection to the daemon, and
//! stays for as long as the server does, over every connection of the TUI's and every daemon.
//!
//! What only the CLI's side can do ([`Act`]) it hands over to that: [`super::codex::Client`] for Codex. OpenCode's
//! has nothing to do, as its chats take nothing yet.

use super::chat::{Act, Chat};
use crate::transport::Home;
use crate::wire::{ChatAnswer, ChatWord, ClientResponse, Opening, ShimOf, now_ms};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

/// Between two tries to reach a daemon. The shim itself starts one if there is none.
const FIRST_WAIT: Duration = Duration::from_millis(250);
const LONGEST_WAIT: Duration = Duration::from_secs(8);
/// How long the daemon has to take down what became of the last offers, once the server has ended.
const LAST_WORD_LIMIT: Duration = Duration::from_secs(1);

pub struct Client {
    state: RefCell<State>,
    /// The time at which it has to be woken may be another one.
    changed: Notify,
    /// The daemon has said something, or is gone.
    heard: Notify,
    /// Gets everything but [`Act::Say`] and [`Act::End`].
    hand_over: Box<dyn Fn(Act)>,
}

struct State {
    chat: Chat,
    daemon: Option<UnboundedSender<ChatWord>>,
    is_running: bool,
    is_over: bool,
}

impl Client {
    pub fn start(home: Home, shim: ShimOf, hand_over: impl Fn(Act) + 'static) -> Rc<Self> {
        let state = State {
            chat: Chat::new(format!("{}.{}", std::process::id(), now_ms())),
            daemon: None,
            is_running: false,
            is_over: false,
        };
        let client = Rc::new(Self {
            state: RefCell::new(state),
            changed: Notify::new(),
            heard: Notify::new(),
            hand_over: Box::new(hand_over),
        });
        spawn_local(client.clone().keep_time());
        spawn_local(client.clone().follow(home, shim));
        client
    }

    /// Something has happened, and its consequences follow before this returns. If it happened in one of those, they follow
    /// after it.
    pub fn run(&self, step: impl FnOnce(&mut Chat)) {
        let before = {
            let state = &mut *self.state.borrow_mut();
            state.chat.tick(now_ms());
            let before = state.chat.next();
            step(&mut state.chat);
            if std::mem::replace(&mut state.is_running, true) {
                return;
            }
            before
        };
        loop {
            let acts = self.state.borrow_mut().chat.acts();
            if acts.is_empty() {
                break;
            }
            for act in acts {
                self.act(act);
            }
        }
        let mut state = self.state.borrow_mut();
        state.is_running = false;
        if state.chat.next() != before {
            self.changed.notify_one();
        }
    }

    fn act(&self, act: Act) {
        match act {
            Act::Say(word) => {
                if let Some(daemon) = &self.state.borrow().daemon {
                    let _ = daemon.send(word);
                }
            }
            Act::End => {
                let mut state = self.state.borrow_mut();
                state.is_over = true;
                state.daemon = None;
            }
            act => (self.hand_over)(act),
        }
    }

    /// Returns once the daemon has taken down what became of every offer, or won't.
    pub async fn settled(&self) {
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

    async fn keep_time(self: Rc<Self>) {
        loop {
            let next = self.state.borrow().chat.next();
            let wait = next.map(|at| Duration::from_millis(at.saturating_sub(now_ms())));
            tokio::select! {
                () = self.changed.notified() => {}
                () = sleep(wait.unwrap_or_default()), if wait.is_some() => self.run(|_| ()),
            }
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
                self.state.borrow_mut().daemon = Some(sender);
                self.run(Chat::connected);
                loop {
                    tokio::select! {
                        word = words.recv() => match word {
                            Some(word) if daemon.send(&word).await.is_ok() => {}
                            _ => break,
                        },
                        answer = daemon.receive::<ChatAnswer>() => match answer {
                            Ok(Some(answer)) => {
                                self.run(|chat| chat.hear(answer));
                                self.heard.notify_one();
                            }
                            _ => break,
                        },
                    }
                }
                self.state.borrow_mut().daemon = None;
                self.run(Chat::disconnected);
                self.heard.notify_one();
            }
            sleep(wait).await;
            wait = LONGEST_WAIT.min(wait * 2);
        }
    }
}
