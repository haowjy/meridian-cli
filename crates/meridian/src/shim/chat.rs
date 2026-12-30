//! The client of a person's chat whose CLI has a server: what it says to the daemon, and when a turn of ours may start.
//!
//! **`clients/chat.ts` in the engine keeps the same rules** for the CLIs that have Meridian's plugin inside.
//! `clients/cases.json` holds both to them, and so does what `cargo xtask check-clients` makes up.
//!
//! **Whatever changes how the chat stands names its conversation**, and does nothing unless that one is on the screen: what is
//! learned late of one that the person has left says nothing of where they are now.
//!
//! It has no clock, no file and no connection: each call says what has happened, and [`Chat::acts`] what is to be done
//! about it. Whoever runs it calls [`Chat::tick`] at the time that [`Chat::next`] says.

use crate::wire::{AsksPerson, ChatAnswer, ChatWord, Fate, HeldUp};
use std::collections::BTreeMap;

/// With this a prompt is held up for less than 500 ms in all.
pub const PROMPT_LIMIT: u64 = 450;
/// How long after a turn one of ours may start: what the person has queued comes first.
const AFTER_TURN: u64 = 2_000;
const LOOK_AGAIN: u64 = 2_000;

/// What whoever runs it has to do.
#[derive(Debug, Clone)]
pub enum Act {
    Say(ChatWord),
    /// Start a turn with this.
    Start(Given),
    /// The person's prompt goes out now, with this.
    LetGo(Option<Given>),
    /// Look whether this conversation, which is shown, has the offer that another process was given.
    Find {
        native_id: String,
        offer: String,
    },
    /// The person is asked to permit these, and as many more after them, in the conversation on the screen. If there are none,
    /// what was shown counts no more.
    Show {
        open: Vec<AsksPerson>,
        others: usize,
    },
    /// The daemon wants nothing more of this client.
    End,
}

/// An offer, on its way into the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Given {
    pub offer: String,
    pub native_id: String,
    pub text: String,
    /// The line about it for the person.
    pub shown: Option<String>,
}

/// When a turn ended, and in which conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rest {
    native_id: String,
    since_ms: u64,
    context_tokens: Option<u64>,
}

/// `word`: the daemon has been told so, by this one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Turn {
    /// Only a prompt of the person's opens it, once the CLI has taken it in: there was none since the conversation came on the
    /// screen, or the last turn was stopped, failed or was refused something.
    Waits {
        rest: Option<Rest>,
        word: Option<String>,
    },
    /// One runs or is about to.
    Busy,
    /// One of ours may start, once nothing else is in its way.
    Resting { rest: Rest, word: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Offer {
    /// The CLI has been given it for this conversation. Whether it saved it nobody knows yet, and until then nothing else starts a turn
    /// there.
    Inserted {
        native_id: String,
    },
    /// What became of it, said until the daemon has it on disk.
    Settling(Fate),
    Settled(Fate),
}

#[derive(Debug)]
struct Waiting {
    id: String,
    native_id: String,
    until_ms: u64,
}

/// What the daemon last said that the person is asked to permit.
#[derive(Debug)]
struct Asks {
    /// Where it belongs. An older daemon doesn't say.
    native_id: Option<String>,
    open: Vec<AsksPerson>,
    others: usize,
}

#[derive(Debug)]
pub struct Chat {
    /// Of this copy, for the words' IDs.
    copy: String,
    words: u64,
    now_ms: u64,
    is_connected: bool,
    /// A prompt waits for an answer only while the other side gives them.
    is_answering: bool,
    is_over: bool,
    /// The conversation on the screen.
    shown: Option<String>,
    turn: Turn,
    look_at: Option<u64>,
    waiting: Option<Waiting>,
    offers: BTreeMap<String, Offer>,
    /// What can't be done with the conversation on the screen, besides waiting for the person. If it takes nothing of ours, no
    /// prompt waits for an offer, whatever the daemon knows of that. Otherwise no turn of ours starts there.
    lacks: Option<HeldUp>,
    asks: Option<Asks>,
    acts: Vec<Act>,
}

impl Chat {
    pub fn new(copy: String) -> Self {
        Self {
            copy,
            words: 0,
            now_ms: 0,
            is_connected: false,
            is_answering: false,
            is_over: false,
            shown: None,
            turn: Turn::Waits {
                rest: None,
                word: None,
            },
            look_at: None,
            waiting: None,
            offers: BTreeMap::new(),
            lacks: None,
            asks: None,
            acts: Vec::new(),
        }
    }

    /// What is to be done since the last time, in this order.
    pub fn acts(&mut self) -> Vec<Act> {
        std::mem::take(&mut self.acts)
    }

    /// When it has to be woken, if nothing else happens before.
    pub fn next(&self) -> Option<u64> {
        let limit = self.waiting.as_ref().map(|it| it.until_ms);
        limit.into_iter().chain(self.look_at).min()
    }

    /// Goes before every other call.
    pub fn tick(&mut self, now_ms: u64) {
        while let Some(at) = self.next().filter(|at| *at <= now_ms) {
            self.now_ms = self.now_ms.max(at);
            if self.look_at == Some(at) {
                self.look_at = None;
                self.say_how();
            } else {
                self.is_answering = false;
                self.let_go(None);
            }
        }
        self.now_ms = now_ms;
    }

    /// The daemon is there, and knows which conversation is on the screen.
    pub fn connected(&mut self) {
        (self.is_connected, self.is_answering) = (true, true);
        self.unsay();
        let settling = self.offers.iter().filter_map(|(offer, it)| match it {
            Offer::Settling(fate) => Some(word_of(*fate, offer.clone())),
            _ => None,
        });
        let settling: Vec<_> = settling.collect();
        settling.into_iter().for_each(|it| self.say(it));
        self.say_rests();
        self.look_soon(LOOK_AGAIN);
    }

    pub fn disconnected(&mut self) {
        // Whoever knows whether it still counts is gone.
        if self.asks.take().is_some() {
            self.acts.push(Act::Show {
                open: Vec::new(),
                others: 0,
            });
        }
        (self.is_connected, self.is_answering) = (false, false);
        self.unsay();
        if self.waiting.is_some() {
            self.let_go(None);
        }
    }

    /// A turn has begun. Whatever began it, that doesn't bring the person back.
    pub fn turn_began(&mut self, native_id: &str) {
        if !self.is_shown(native_id) {
            return;
        }
        self.turn = match self.turn {
            Turn::Resting { .. } => Turn::Busy,
            // Nobody may hear of its end, so the one before no longer says what goes on.
            Turn::Waits { rest: Some(_), .. } if self.takes_nothing() => Turn::Waits {
                rest: None,
                word: None,
            },
            Turn::Waits { .. } | Turn::Busy => return,
        };
        if self.takes_nothing() {
            self.say_how();
        }
    }

    /// A turn has a prompt of the person's: it begins with it, or takes it in while it runs.
    pub fn wrote(&mut self, native_id: &str) {
        if self.is_shown(native_id) && matches!(self.turn, Turn::Waits { .. }) {
            self.turn = Turn::Busy;
        }
    }

    pub fn turn_ended(
        &mut self,
        native_id: String,
        is_by_itself: bool,
        context_tokens: Option<u64>,
    ) {
        if !self.is_shown(&native_id) {
            return;
        }
        let rest = Rest {
            native_id,
            since_ms: self.now_ms,
            context_tokens,
        };
        let word = None;
        self.turn = match self.turn {
            Turn::Busy | Turn::Resting { .. } if is_by_itself => Turn::Resting { rest, word },
            _ => Turn::Waits {
                rest: Some(rest),
                word,
            },
        };
        self.say_rests();
        self.look_soon(AFTER_TURN);
    }

    /// The person stopped something, or their prompt was refused, and no turn runs whose end would say so.
    pub fn waits(&mut self, native_id: &str) {
        if !self.is_shown(native_id) {
            return;
        }
        let rest = match &self.turn {
            Turn::Waits { rest, .. } => rest.clone(),
            Turn::Busy => None,
            Turn::Resting { rest, .. } => Some(rest.clone()),
        };
        // Said again, as the daemon may have been told of a prompt since.
        self.turn = Turn::Waits { rest, word: None };
        self.look_soon(LOOK_AGAIN);
    }

    /// This conversation comes on the screen, perhaps again.
    pub fn switched(&mut self, native_id: String) {
        self.shown = Some(native_id);
        self.set_lack(None);
        self.turn = Turn::Waits {
            rest: None,
            word: None,
        };
        if self.waiting.is_some() {
            self.let_go(None);
        }
        self.show_asks();
        self.look_soon(LOOK_AGAIN);
    }

    /// The person's prompt is going out. [`Act::LetGo`] follows, at once or in time in any case.
    pub fn prompt(&mut self, native_id: String) {
        self.turn_began(&native_id);
        if self.waiting.is_some() {
            self.let_go(None);
        }
        if !self.is_answering {
            return self.acts.push(Act::LetGo(None));
        }
        let id = self.word();
        if self.takes_nothing() {
            self.let_go(None);
        } else {
            self.waiting = Some(Waiting {
                id: id.clone(),
                native_id: native_id.clone(),
                until_ms: self.now_ms + PROMPT_LIMIT,
            });
        }
        self.say(ChatWord::Prompt { id, native_id });
    }

    pub fn hear(&mut self, answer: ChatAnswer) {
        if self.is_over {
            return;
        }
        if !self.is_answering {
            self.is_answering = true;
            self.look_soon(LOOK_AGAIN);
        }
        match answer {
            ChatAnswer::Offer {
                to,
                offer,
                text,
                shown,
            } => self.take(&to, offer, text, shown),
            ChatAnswer::Nothing { to } => {
                if self.waiting.as_ref().is_some_and(|it| it.id == to) {
                    self.let_go(None);
                } else if self.turn.word() == Some(&to) {
                    // The daemon hasn't heard yet that this conversation is on the screen.
                    self.unsay();
                    self.look_soon(LOOK_AGAIN);
                }
            }
            ChatAnswer::Ask {
                native_id,
                offers,
                yours,
            } => {
                for offer in offers {
                    self.look(offer, &native_id, yours);
                }
            }
            ChatAnswer::Settled { offer } => {
                if let Some(it) = self.offers.get_mut(&offer)
                    && let Offer::Settling(fate) = *it
                {
                    *it = Offer::Settled(fate);
                }
            }
            ChatAnswer::Permissions {
                native_id,
                open,
                others,
            } => {
                self.asks = Some(Asks {
                    native_id,
                    open,
                    others,
                });
                self.show_asks();
            }
            ChatAnswer::Refused { .. } => {
                self.disconnected();
                self.is_over = true;
                self.look_at = None;
                self.acts.push(Act::End);
            }
        }
    }

    /// Only the first word counts.
    pub fn settle(&mut self, offer: String, fate: Fate) {
        if matches!(
            self.offers.get(&offer),
            Some(Offer::Settling(_) | Offer::Settled(_))
        ) {
            return;
        }
        self.offers.insert(offer.clone(), Offer::Settling(fate));
        self.say(word_of(fate, offer));
        // Whatever comes next may start now.
        self.look_soon(LOOK_AGAIN);
    }

    /// Whether every word on what became of an offer has reached the daemon's disk.
    pub fn is_all_settled(&self) -> bool {
        let mut offers = self.offers.values();
        offers.all(|it| matches!(it, Offer::Settled(_)))
    }

    /// From now on, for as long as this conversation is on the screen, or until something else is said.
    pub fn lacks(&mut self, native_id: &str, what: Option<HeldUp>) {
        if !self.is_shown(native_id) || self.lacks == what {
            return;
        }
        self.set_lack(what);
        if self.takes_nothing() && self.waiting.is_some() {
            self.let_go(None);
        }
        self.unsay();
        self.look_soon(LOOK_AGAIN);
    }

    /// Whether it takes anything depends on no turn, so that is said at once. Anything else matters only when none runs.
    fn set_lack(&mut self, what: Option<HeldUp>) {
        let took_nothing = self.takes_nothing();
        self.lacks = what;
        if self.takes_nothing() != took_nothing
            && let Some(native_id) = self.shown.clone()
        {
            let id = self.word();
            self.say(ChatWord::Waits {
                id,
                native_id,
                since_ms: None,
                context_tokens: None,
                why: what,
                only_why: true,
            });
        }
    }

    fn takes_nothing(&self) -> bool {
        self.lacks == Some(HeldUp::NotWithThisCli)
    }

    fn is_shown(&self, native_id: &str) -> bool {
        self.shown.as_deref() == Some(native_id)
    }

    /// The daemon may not have heard yet which conversation came on the screen.
    fn show_asks(&mut self) {
        if let Some(asks) = &self.asks {
            let fits = asks.native_id.is_none() || asks.native_id == self.shown;
            let (open, others) = match fits {
                true => (asks.open.clone(), asks.others),
                false => (Vec::new(), 0),
            };
            self.acts.push(Act::Show { open, others });
        }
    }

    /// Without a connection it is lost. What still counts is said on the next one.
    fn say(&mut self, word: ChatWord) {
        if self.is_connected {
            self.acts.push(Act::Say(word));
        }
    }

    fn let_go(&mut self, given: Option<Given>) {
        self.waiting = None;
        self.acts.push(Act::LetGo(given));
    }

    /// What was said of it counts no more.
    fn unsay(&mut self) {
        match &mut self.turn {
            Turn::Waits { word, .. } | Turn::Resting { word, .. } => *word = None,
            Turn::Busy => {}
        }
    }

    fn word(&mut self) -> String {
        self.words += 1;
        format!("{}.{}", self.copy, self.words)
    }

    fn take(&mut self, to: &str, offer: String, text: String, shown: Option<String>) {
        let waited = self.waiting.as_ref().filter(|it| it.id == to);
        let along = waited.map(|it| it.native_id.clone());
        let native_id = match (&along, &self.turn) {
            (Some(native_id), _) => native_id.clone(),
            (None, Turn::Resting { rest, .. }) if self.turn.word().is_some_and(|it| it == to) => {
                rest.native_id.clone()
            }
            // What it was for has gone without it.
            _ => return self.settle(offer, Fate::NotArrived),
        };
        let inserted = Offer::Inserted {
            native_id: native_id.clone(),
        };
        self.offers.insert(offer.clone(), inserted);
        let given = Given {
            offer,
            native_id,
            text,
            shown,
        };
        if along.is_some() {
            return self.let_go(Some(given));
        }
        self.unsay();
        self.acts.push(Act::Start(given));
    }

    /// Of one that it has had, it says by itself what it learns.
    fn look(&mut self, offer: String, native_id: &str, is_own: bool) {
        match self.offers.get(&offer) {
            Some(Offer::Settling(fate) | Offer::Settled(fate)) => {
                let word = word_of(*fate, offer);
                self.say(word);
            }
            Some(Offer::Inserted { .. }) => {}
            // It got lost on its way here.
            None if is_own => self.settle(offer, Fate::NotArrived),
            None => self.acts.push(Act::Find {
                native_id: native_id.to_owned(),
                offer,
            }),
        }
    }

    fn say_rests(&mut self) {
        if let Turn::Resting { rest, .. } = &self.turn {
            let rest = rest.clone();
            self.say(ChatWord::Rests {
                native_id: rest.native_id,
                since_ms: rest.since_ms,
                context_tokens: rest.context_tokens,
            });
        }
    }

    fn look_soon(&mut self, ms: u64) {
        if !self.is_over {
            self.look_at.get_or_insert(self.now_ms + ms);
        }
    }

    /// Tells the daemon what may open this conversation, once for each time that this changes.
    fn say_how(&mut self) {
        // Once it is connected, or a turn has ended, somebody looks again.
        if self.turn.word().is_some() || !self.is_answering || self.is_over {
            return;
        }
        let (rest, may_start) = match &self.turn {
            Turn::Busy if self.takes_nothing() => (None, false),
            Turn::Busy => return,
            Turn::Waits { rest, .. } => (rest.clone(), false),
            Turn::Resting { rest, .. } => {
                if self.now_ms < rest.since_ms + AFTER_TURN {
                    return self.look_soon(LOOK_AGAIN);
                }
                (Some(rest.clone()), self.lacks.is_none())
            }
        };
        let Some(native_id) = rest
            .as_ref()
            .map(|it| &it.native_id)
            .or(self.shown.as_ref())
        else {
            return;
        };
        let native_id = native_id.clone();
        let is_open =
            |it: &Offer| matches!(it, Offer::Inserted { native_id: to } if *to == native_id);
        if may_start && self.offers.values().any(is_open) {
            return self.look_soon(LOOK_AGAIN);
        }
        let id = self.word();
        match &mut self.turn {
            Turn::Waits { word, .. } | Turn::Resting { word, .. } => *word = Some(id.clone()),
            Turn::Busy => {}
        }
        // Its answer alone brings nobody back.
        let is_moot =
            |it: &HeldUp| *it == HeldUp::RequestOpen && matches!(self.turn, Turn::Waits { .. });
        let why = self.lacks.filter(|it| !is_moot(it));
        let context_tokens = rest.as_ref().and_then(|it| it.context_tokens);
        let since_ms = rest.map(|it| it.since_ms);
        self.say(match since_ms.filter(|_| may_start) {
            Some(since_ms) => ChatWord::Ready {
                id,
                native_id,
                since_ms,
                context_tokens,
            },
            None => ChatWord::Waits {
                id,
                native_id,
                since_ms,
                context_tokens,
                why,
                only_why: false,
            },
        });
    }
}

impl Turn {
    fn word(&self) -> Option<&String> {
        match self {
            Self::Waits { word, .. } | Self::Resting { word, .. } => word.as_ref(),
            Self::Busy => None,
        }
    }
}

fn word_of(fate: Fate, offer: String) -> ChatWord {
    match fate {
        Fate::Arrived => ChatWord::Arrived { offer },
        Fate::NotArrived => ChatWord::NotArrived { offer },
        Fate::Unknown => ChatWord::Unknown { offer },
    }
}
