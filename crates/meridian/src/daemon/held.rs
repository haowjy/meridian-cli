//! Messages to a thread whose prompt cache has gone cold: reading a long conversation again is expensive, so none of
//! them wakes it.
//!
//! **A message is held for as long as [`Daemon::holds_back`] says so, and that alone decides when it goes**: the thread has
//! nothing to do, is cold, and its conversation is long. A prompt that wakes it carries what is held in its own text
//! ([`HeldMessages::fitting`]). Whatever else woke it, what is held follows as a message of its own
//! ([`Daemon::next_held`]), into the running execution or as the next one, and the assignment doesn't end before. Never
//! with reports: those may be sent twice.
//!
//! What became of each is folded from the thread's journal, as `receipts.rs` does it for reports. One that was never
//! handed over is held again. One that may have arrived isn't sent again, nor is one that the CLI refused; both are listed.

use super::deliver::{LONGEST, MOST_IN_CHAT};
use super::openings::{Opening, OpeningKind};
use super::receipts::Fate;
use super::settings::cache_ttl_ms;
use super::{Daemon, Shared};
use crate::config::schema::WakePolicy;
use crate::wire::{Held, HeldBecause, now_ms, utc};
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
    /// It goes along with the next prompt, whoever sends that. One that was refused goes only when its sender asks
    /// for it by its ID.
    pub goes_along: bool,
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
            at_ms: 0,
            carried_by: None,
            may_have_arrived: false,
            refusal: None,
        }
    }

    pub fn state(&self) -> Held {
        Held {
            id: self.id.clone(),
            from: self.from.clone(),
            at: utc(self.at_ms),
            text: self.text.clone(),
            goes_along: self.goes_along,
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

    /// Those that aren't on their way, the oldest first.
    pub fn listed(&self) -> impl Iterator<Item = &HeldMessage> {
        let all = self.all.iter();
        all.filter(|it| it.carried_by.is_none() || it.may_have_arrived)
    }

    /// Those that go by themselves.
    fn waiting(&self) -> impl Iterator<Item = &HeldMessage> {
        let is_waiting =
            |it: &&HeldMessage| it.goes_along && it.carried_by.is_none() && it.refusal.is_none();
        self.all.iter().filter(is_waiting)
    }

    /// One that can still be sent.
    pub fn named(&self, id: &str) -> Option<&HeldMessage> {
        let is_it = |it: &&HeldMessage| it.id == id && it.carried_by.is_none();
        self.all.iter().find(is_it)
    }

    /// The oldest that fit into this many bytes together, and their text. Without the one that is sent by itself.
    pub fn fitting(&self, mut room: usize, but: Option<&str>) -> (Vec<String>, Vec<String>) {
        let is_other = |it: &&HeldMessage| but != Some(it.id.as_str());
        let along = self.waiting().filter(is_other);
        let fitting = along.map_while(|it| {
            let text = it.shown();
            room = room.checked_sub(text.len() + 2)?;
            Some((it.id.clone(), text))
        });
        fitting.unzip()
    }

    /// Those that one offer to a chat has room for by themselves. One that no offer could take holds up none.
    fn for_chat(&self) -> (Vec<String>, Vec<String>) {
        let texts = self.waiting().map(|it| (it.id.clone(), it.shown()));
        texts.filter(|(_, it)| it.len() <= MOST_IN_CHAT).unzip()
    }

    /// For a message of their own, in which a longer one goes alone.
    fn next(&self) -> (Vec<String>, Vec<String>) {
        let (ids, texts) = self.fitting(LONGEST, None);
        match self.waiting().next().filter(|_| ids.is_empty()) {
            Some(it) => (vec![it.id.clone()], vec![it.shown()]),
            None => (ids, texts),
        }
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

    /// The IDs and the texts of those that go now. To a spawn only once the CLI has all that it was sent before, so that a thread
    /// that couldn't be woken still has them held.
    pub fn next_held(
        &self,
        thread: &Shared,
        opening: &Opening,
    ) -> io::Result<(Vec<String>, Vec<String>)> {
        let next = {
            let state = &thread.borrow().state;
            match opening.word {
                Some(_) => state.held.for_chat(),
                None if state.has_all() => state.held.next(),
                None => return Ok(Default::default()),
            }
        };
        if next.0.is_empty() || self.holds_back(thread, Some(opening))?.is_some() {
            return Ok(Default::default());
        }
        Ok(next)
    }
}
