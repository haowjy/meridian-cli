//! Messages that a thread wasn't given when they were sent, but kept: reading a long conversation again is expensive once
//! its prompt cache is gone, so none of them wakes it ([`Daemon::holds_back`]).
//!
//! **A spawn refuses such a message**, also while its assignment is open. Nothing sends it but its sender, with `--wake
//! --held`. Only for a chat are messages held, and go along by themselves ([`Daemon::next_held`]) for [`HELD_DAYS`].
//!
//! What became of each is folded from the thread's journal, as `receipts.rs` does it for reports. One that was never
//! handed over is held again, still from when it was sent. One that may have arrived isn't sent again, nor is one that the CLI refused; both are listed.

use super::deliver::MOST_IN_CHAT;
use super::offers::Offers;
use super::openings::{Opening, OpeningKind, Taker};
use super::settings::cache_ttl_ms;
use super::{Daemon, Shared};
use crate::config::schema::WakePolicy;
use crate::wire::Fate;
use crate::wire::{HELD_DAYS, Held, HeldBecause, now_ms, utc};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeldMessage {
    /// Among those of its thread.
    pub id: String,
    pub from: String,
    /// Who that is, as the agent is told. Empty for what a new chat is told of the thread `from` ([`Self::handoff`]).
    pub introduction: String,
    pub text: String,
    /// A chat gets it as soon as it can. One that was refused goes only when its sender asks for it by its ID.
    pub goes_along: bool,
    /// It doesn't wait for a warm cache.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub at_once: bool,
    /// Its person's own first prompt, by which the chat began. So it opens the conversation, as a prompt does that they type.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub first: bool,
    /// The one with the same text that this takes the place of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead_of: Option<String>,
    /// When it was journaled, or the first one with this text was.
    #[serde(skip)]
    pub at_ms: u64,
    /// When it goes no longer by itself.
    #[serde(skip)]
    expires_ms: u64,
    #[serde(skip)]
    status: Status,
}

/// What became of it so far. One that has arrived is held no more.
#[derive(Debug, Clone, Default)]
enum Status {
    #[default]
    Kept,
    /// The CLI wouldn't take it, for this reason.
    Refused(String),
    /// In the message or the offer with this ID.
    OnItsWay(String),
    /// Nobody could tell what became of the message or the offer with this ID.
    Unknown(String),
}

const MERIDIAN: &str = "meridian";

const HELD_MS: u64 = HELD_DAYS * 24 * 60 * 60 * 1000;

impl HeldMessage {
    pub fn new(
        id: String,
        from: String,
        introduction: String,
        text: String,
        goes_along: bool,
    ) -> Self {
        Self {
            id,
            from,
            introduction,
            text,
            goes_along,
            at_once: false,
            first: false,
            instead_of: None,
            at_ms: 0,
            expires_ms: 0,
            status: Status::Kept,
        }
    }

    /// An account of an earlier thread, for the chat that starts `--from` it. The text says all that is to be said of it.
    pub fn handoff(id: String, from: String, text: String) -> Self {
        Self::new(id, from, String::new(), text, true)
    }

    /// What Meridian itself says to an agent that goes on in a chat. It takes the place of one that still waits.
    pub fn notice(held: &HeldMessages, text: String) -> Self {
        let waits = held.notice_that_waits().map(|it| it.id.clone());
        let id = held.next_id();
        Self {
            instead_of: waits,
            ..Self::new(id, MERIDIAN.to_owned(), String::new(), text, true)
        }
    }

    /// The agent reads it as what its person typed.
    pub fn first(id: String, from: String, text: String) -> Self {
        Self {
            first: true,
            ..Self::new(id, from, String::new(), text, true)
        }
    }

    /// For the person whose prompt it goes along with.
    pub fn line(&self) -> String {
        match (self.introduction.as_str(), self.from.as_str()) {
            // Codex puts this line in the model's context too.
            _ if self.first => "Your first prompt.".to_owned(),
            ("", MERIDIAN) => "A note of Meridian's on where this session works.".to_owned(),
            ("", from) => format!("Where **{from}** stands, which this chat was started from."),
            (_, "owner") => "Your message.".to_owned(),
            (_, from) => format!("Message from **{from}**."),
        }
    }

    /// It would go by itself, however old it is.
    fn is_waiting(&self) -> bool {
        self.goes_along && matches!(self.status, Status::Kept)
    }

    /// What it is or was in.
    fn carrier(&self) -> Option<&str> {
        match &self.status {
            Status::Kept | Status::Refused(_) => None,
            Status::OnItsWay(carrier) | Status::Unknown(carrier) => Some(carrier),
        }
    }

    fn is_expired(&self) -> bool {
        self.is_waiting() && now_ms() >= self.expires_ms
    }

    pub fn state(&self) -> Held {
        let expired = self.is_expired();
        Held {
            id: self.id.clone(),
            from: self.from.clone(),
            at: utc(self.at_ms),
            text: self.text.clone(),
            goes_along: self.goes_along && !expired,
            expired,
            on_its_way: matches!(self.status, Status::OnItsWay(_)),
            may_have_arrived: matches!(self.status, Status::Unknown(_)),
            refusal: match &self.status {
                Status::Refused(why) => Some(why.clone()),
                _ => None,
            },
            may_wake: false,
        }
    }

    pub fn shown(&self) -> String {
        let (who, at, text) = (&self.introduction, utc(self.at_ms), &self.text);
        if who.is_empty() {
            return text.clone();
        }
        format!("{who}\nSent at {at} and held until now.\n\n{text}")
    }
}

/// The prompt cache of a thread's conversation.
pub struct Cache {
    pub is_gone: bool,
    /// So little that reading it all again costs nothing worth a word.
    pub is_small: bool,
    wake: WakePolicy,
}

/// Without those that have arrived.
#[derive(Debug, Default)]
pub struct HeldMessages {
    all: Vec<HeldMessage>,
    /// How many there ever were.
    count: usize,
}

impl HeldMessages {
    pub fn next_id(&self) -> String {
        self.next_ids().next().expect("there is no last one")
    }

    /// For as many as are held at once.
    pub fn next_ids(&self) -> impl Iterator<Item = String> {
        (self.count + 1..).map(|number| format!("h{number}"))
    }

    /// Until when one goes by itself that is sent at this time. That it is sent once more doesn't make it newer, but one
    /// that has expired goes again.
    pub fn expires_ms(&self, instead_of: Option<&str>, at_ms: u64) -> u64 {
        let first = self.all.iter().find(|it| Some(&*it.id) == instead_of);
        let until = first.map(|it| it.expires_ms).filter(|it| at_ms < *it);
        until.unwrap_or(at_ms + HELD_MS)
    }

    pub fn hold(&mut self, mut message: HeldMessage) {
        let instead_of = message.instead_of.as_deref();
        message.expires_ms = self.expires_ms(instead_of, message.at_ms);
        if let Some(at) = self.all.iter().position(|it| Some(&*it.id) == instead_of) {
            message.at_ms = self.all.remove(at).at_ms;
        }
        self.count += 1;
        self.all.push(message);
    }

    pub fn carry(&mut self, ids: &[String], message: &str) {
        for it in self.all.iter_mut().filter(|it| ids.contains(&it.id)) {
            it.status = Status::OnItsWay(message.to_owned());
        }
    }

    /// The message that carries them has met this fate, and perhaps the CLI won't ever take it. The same may be said
    /// again.
    pub fn settle(&mut self, message: &str, fate: Fate, refusal: Option<&str>) {
        let is_in = |it: &HeldMessage| it.carrier() == Some(message);
        if fate == Fate::Arrived {
            return self.all.retain(|it| !is_in(it));
        }
        for it in self.all.iter_mut().filter(|it| is_in(it)) {
            it.status = match (fate, refusal) {
                (Fate::Unknown, _) => Status::Unknown(message.to_owned()),
                (_, Some(why)) => Status::Refused(why.to_owned()),
                (_, None) => Status::Kept,
            };
        }
    }

    /// Those that are on their way to a chat.
    pub fn in_offers(&self, offers: &Offers) -> impl Iterator<Item = &HeldMessage> {
        let is_in = |id: &str| offers.open().any(|it| it.0 == id);
        let all = self.all.iter();
        all.filter(move |it| it.carrier().is_some_and(is_in))
    }

    /// Those that aren't on their way, the oldest first.
    pub fn listed(&self) -> impl Iterator<Item = &HeldMessage> {
        let all = self.all.iter();
        all.filter(|it| !matches!(it.status, Status::OnItsWay(_)))
    }

    /// Whether this one goes by itself.
    pub fn is_waiting(&self, id: &str) -> bool {
        self.waiting().any(|it| it.id == id)
    }

    pub fn notice_that_waits(&self) -> Option<&HeldMessage> {
        let mut all = self.all.iter();
        all.find(|it| it.from == MERIDIAN && matches!(it.status, Status::Kept))
    }

    /// Those that go by themselves.
    fn waiting(&self) -> impl Iterator<Item = &HeldMessage> {
        let all = self.all.iter();
        all.filter(|it| it.is_waiting() && !it.is_expired())
    }

    /// One that can still be sent.
    pub fn named(&self, id: &str) -> Option<&HeldMessage> {
        let is_it = |it: &&HeldMessage| it.id == id && it.carrier().is_none();
        self.all.iter().find(is_it)
    }

    /// Those that one offer to a chat has room for by themselves. One that no offer could take holds up none.
    pub fn for_chat(&self) -> (Vec<String>, Vec<String>) {
        let texts = self.waiting().map(|it| (it.id.clone(), it.shown()));
        texts.filter(|(_, it)| it.len() <= MOST_IN_CHAT).unzip()
    }

    /// Its person's first prompt, where that is among those that wait.
    pub fn begins_with(&self) -> Option<&HeldMessage> {
        self.waiting().find(|it| it.first)
    }

    fn any_at_once(&self) -> bool {
        self.waiting().any(|it| it.at_once)
    }
}

impl Daemon {
    /// Why nothing is to wake it now: it has nothing to do, its prompt cache is gone, and its conversation is long. Absent
    /// is the opening of one that has ended.
    pub fn holds_back(
        &self,
        thread: &Shared,
        opening: Option<OpeningKind>,
    ) -> io::Result<Option<HeldBecause>> {
        // Neither begins an execution that wouldn't be there without it.
        if matches!(opening, Some(OpeningKind::Busy | OpeningKind::Prompt)) {
            return Ok(None);
        }
        let Some(cache) = self.cache_of(thread)? else {
            return Ok(None);
        };
        Ok(match cache.wake {
            WakePolicy::Always => None,
            WakePolicy::Never => {
                (opening.is_none() || cache.is_gone).then_some(HeldBecause::NeverWoken)
            }
            WakePolicy::Warm => (cache.is_gone && !cache.is_small).then_some(HeldBecause::Cold),
        })
    }

    /// Absent where nobody knows.
    pub fn cache_of(&self, thread: &Shared) -> io::Result<Option<Cache>> {
        let config = self.project_of(thread)?.config;
        let thread = thread.borrow();
        let state = &thread.state;
        let recipe = state.process.recipe().filter(|_| !thread.behind);
        let Some(recipe) = recipe else {
            return Ok(None);
        };
        let harness = recipe.harness.name();
        let idle = config.effective_config.idle_for(harness);
        let ttl_ms = cache_ttl_ms(Some(&config.effective_config), harness);
        let is_small = |tokens: u64| tokens < idle.min_warm_tokens;
        Ok(Some(Cache {
            is_gone: state.cold_at(ttl_ms) <= now_ms(),
            is_small: state.context_tokens().is_some_and(is_small),
            wake: idle.wake,
        }))
    }

    /// The IDs and the texts of those that go to a chat now.
    pub fn next_held(
        &self,
        thread: &Shared,
        opening: &Opening,
    ) -> io::Result<(Vec<String>, Vec<String>)> {
        if opening.taker == Taker::Spawn {
            return Ok(Default::default());
        }
        let (next, at_once) = {
            let held = &thread.borrow().state.held;
            (held.for_chat(), held.any_at_once())
        };
        // With one that wakes it anyway the others go too.
        if next.0.is_empty() || (!at_once && self.holds_back(thread, Some(opening.kind))?.is_some())
        {
            return Ok(Default::default());
        }
        Ok(next)
    }
}
