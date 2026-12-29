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
use super::openings::{Opening, OpeningKind};
use super::receipts::Fate;
use super::settings::cache_ttl_ms;
use super::{Daemon, Shared};
use crate::config::schema::WakePolicy;
use crate::wire::{HELD_DAYS, Held, HeldBecause, now_ms, utc};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeldMessage {
    /// Among those of its thread.
    pub id: String,
    pub from: String,
    /// Who that is, as the agent is told.
    pub introduction: String,
    pub text: String,
    /// A chat gets it as soon as it can. One that was refused goes only when its sender asks for it by its ID.
    pub goes_along: bool,
    /// It doesn't wait for a warm cache.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub at_once: bool,
    /// The one with the same text that this takes the place of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead_of: Option<String>,
    /// When it was journaled.
    #[serde(skip)]
    pub at_ms: u64,
    #[serde(skip)]
    carried_by: Option<String>,
    #[serde(skip)]
    pub may_have_arrived: bool,
    /// Why the CLI wouldn't take it.
    #[serde(skip)]
    pub refusal: Option<String>,
}

/// When one that was sent then goes no longer by itself.
pub fn expires_ms(at_ms: u64) -> u64 {
    at_ms + HELD_DAYS * 24 * 60 * 60 * 1000
}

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
            instead_of: None,
            at_ms: 0,
            carried_by: None,
            may_have_arrived: false,
            refusal: None,
        }
    }

    /// It would go by itself, however old it is.
    fn is_waiting(&self) -> bool {
        self.goes_along && self.carried_by.is_none() && self.refusal.is_none()
    }

    fn is_expired(&self) -> bool {
        self.is_waiting() && now_ms() >= expires_ms(self.at_ms)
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
            on_its_way: self.carried_by.is_some() && !self.may_have_arrived,
            may_have_arrived: self.may_have_arrived,
            refusal: self.refusal.clone(),
            may_wake: false,
        }
    }

    pub fn shown(&self) -> String {
        let (who, at, text) = (&self.introduction, utc(self.at_ms), &self.text);
        format!("{who}\nSent at {at} and held until now.\n\n{text}")
    }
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
        format!("h{}", self.count + 1)
    }

    pub fn hold(&mut self, message: HeldMessage) {
        if let Some(id) = &message.instead_of {
            self.all.retain(|it| it.id != *id);
        }
        self.count += 1;
        self.all.push(message);
    }

    pub fn carry(&mut self, ids: &[String], message: &str) {
        for it in self.all.iter_mut().filter(|it| ids.contains(&it.id)) {
            it.carried_by = Some(message.to_owned());
            it.refusal = None;
        }
    }

    /// The message that carries them has met this fate, and perhaps the CLI won't ever take it. The same may be said
    /// again.
    pub fn settle(&mut self, message: &str, fate: Fate, refusal: Option<&str>) {
        let is_in = |it: &HeldMessage| it.carried_by.as_deref() == Some(message);
        if fate == Fate::Arrived {
            return self.all.retain(|it| !is_in(it));
        }
        for it in self.all.iter_mut().filter(|it| is_in(it)) {
            match fate {
                Fate::Unknown => it.may_have_arrived = true,
                _ => {
                    it.carried_by = None;
                    it.may_have_arrived = false;
                    it.refusal = refusal.map(str::to_owned);
                }
            }
        }
    }

    /// Those that are on their way to a chat.
    pub fn in_offers(&self, offers: &Offers) -> impl Iterator<Item = &HeldMessage> {
        let is_in = |id: &String| offers.open().any(|it| it.0 == id);
        let all = self.all.iter();
        all.filter(move |it| it.carried_by.as_ref().is_some_and(is_in))
    }

    /// Those that aren't on their way, the oldest first.
    pub fn listed(&self) -> impl Iterator<Item = &HeldMessage> {
        let all = self.all.iter();
        all.filter(|it| it.carried_by.is_none() || it.may_have_arrived)
    }

    /// Those that go by themselves.
    fn waiting(&self) -> impl Iterator<Item = &HeldMessage> {
        let all = self.all.iter();
        all.filter(|it| it.is_waiting() && !it.is_expired())
    }

    /// One that can still be sent.
    pub fn named(&self, id: &str) -> Option<&HeldMessage> {
        let is_it = |it: &&HeldMessage| it.id == id && it.carried_by.is_none();
        self.all.iter().find(is_it)
    }

    /// Those that one offer to a chat has room for by themselves. One that no offer could take holds up none.
    pub fn for_chat(&self) -> (Vec<String>, Vec<String>) {
        let texts = self.waiting().map(|it| (it.id.clone(), it.shown()));
        texts.filter(|(_, it)| it.len() <= MOST_IN_CHAT).unzip()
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
        opening: Option<&Opening>,
    ) -> io::Result<Option<HeldBecause>> {
        // Neither begins an execution that wouldn't be there without it.
        let is_there = |it: &Opening| matches!(it.kind, OpeningKind::Busy | OpeningKind::Prompt);
        if opening.is_some_and(is_there) {
            return Ok(None);
        }
        let config = self.project_of(thread)?.config;
        let thread = thread.borrow();
        let state = &thread.state;
        let Some(recipe) = state.process.recipe() else {
            return Ok(None);
        };
        if thread.behind {
            return Ok(None);
        }
        let harness = recipe.harness.name();
        let idle = config.effective_config.idle_for(harness);
        let ttl_ms = cache_ttl_ms(Some(&config.effective_config), harness);
        let is_cold = state.cold_at(ttl_ms) <= now_ms();
        let is_small = |tokens: u64| tokens < idle.min_warm_tokens;
        let is_small = state.context_tokens().is_some_and(is_small);
        Ok(match idle.wake {
            WakePolicy::Always => None,
            WakePolicy::Never => (opening.is_none() || is_cold).then_some(HeldBecause::NeverWoken),
            WakePolicy::Warm => (is_cold && !is_small).then_some(HeldBecause::Cold),
        })
    }

    /// The IDs and the texts of those that go to a chat now.
    pub fn next_held(
        &self,
        thread: &Shared,
        opening: &Opening,
    ) -> io::Result<(Vec<String>, Vec<String>)> {
        if opening.word.is_none() {
            return Ok(Default::default());
        }
        let (next, at_once) = {
            let held = &thread.borrow().state.held;
            (held.for_chat(), held.any_at_once())
        };
        // With one that wakes it anyway the others go too.
        if next.0.is_empty() || (!at_once && self.holds_back(thread, Some(opening))?.is_some()) {
            return Ok(Default::default());
        }
        Ok(next)
    }
}
