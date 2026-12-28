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

use super::deliver::LONGEST;
use super::receipts::Fate;
use super::requests::Reader;
use super::settings::cache_ttl_ms;
use super::thread::Thread;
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

    fn state(&self) -> Held {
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
    /// Why nothing is to wake it now: it has nothing to do, its prompt cache is gone, and its conversation is long.
    pub fn holds_back(&self, thread: &Shared) -> io::Result<Option<HeldBecause>> {
        let config = self.project_of(thread)?.config;
        let thread = thread.borrow();
        let state = &thread.state;
        let is_over = state.process.ended.is_some();
        let Some(recipe) = state.process.recipe() else {
            return Ok(None);
        };
        if thread.behind || !is_over && state.idle_since().is_none() {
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
            WakePolicy::Never => (is_over || is_cold).then_some(HeldBecause::NeverWoken),
            WakePolicy::Warm => (is_cold && !is_small).then_some(HeldBecause::Cold),
        })
    }

    /// What a reader may know of the messages held for a thread: nobody but the one who sent it, the thread itself, those
    /// above it and the person reads one. They are no part of an earlier assignment.
    pub fn held_for(
        &self,
        thread: &Thread,
        assignment: Option<&str>,
        reader: Reader,
    ) -> io::Result<Vec<Held>> {
        let last = thread.state.assignments.last();
        if assignment.is_some_and(|id| last.is_none_or(|it| it.id != id)) {
            return Ok(Vec::new());
        }
        let mut held: Vec<_> = match &thread.said {
            Some(said) => said.state.held.clone(),
            None => thread.state.held.listed().map(HeldMessage::state).collect(),
        };
        let caller = match reader {
            Reader::Caller(caller) if !held.is_empty() => caller,
            Reader::Asker if last.is_some_and(|it| it.outcome.is_none()) => return Ok(held),
            _ => return Ok(Vec::new()),
        };
        let handle = &thread.handle;
        let is_own = self.is_own(caller, handle)?;
        let mut key = caller.key();
        if let Some(remote) = thread.state.process.remote() {
            // That machine knows whoever is above it as the one that started it.
            let who = match is_own && !caller.is_owner() {
                true => &remote.asked.who,
                false => &caller.who,
            };
            if caller.machine.is_none() {
                key = format!("{}/{}", self.own_id(), who.key());
            }
            for it in held.iter_mut().filter(|it| !it.from.contains('/')) {
                it.from = format!("{}/{}", remote.asked.machine, it.from);
            }
        }
        let may_read_all = is_own || caller.handle() == Some(handle);
        held.retain(|it| may_read_all || it.from == key);
        for it in &mut held {
            it.may_wake = caller.is_owner() || it.from == key;
        }
        Ok(held)
    }

    /// The IDs and the texts of those that go now. Only once the CLI has all that it was sent before, so that a thread
    /// that couldn't be woken still has them held.
    pub fn next_held(&self, thread: &Shared) -> io::Result<Option<(Vec<String>, Vec<String>)>> {
        let next = {
            let state = &thread.borrow().state;
            match state.has_all() {
                true => state.held.next(),
                false => return Ok(None),
            }
        };
        if next.0.is_empty() || self.holds_back(thread)?.is_some() {
            return Ok(None);
        }
        Ok(Some(next))
    }
}
