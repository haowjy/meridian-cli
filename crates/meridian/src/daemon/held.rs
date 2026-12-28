//! Messages to a thread whose prompt cache has gone cold: reading a long conversation again is expensive, so none of
//! them wakes it.
//!
//! **A held message waits for a turn that something else began.** A prompt that wakes the thread carries it in its own
//! text ([`HeldMessages::fitting`]). Once any other execution is under way it goes as a message of its own, which joins
//! that ([`Daemon::give_held`]). Never with reports: those may be sent twice.
//!
//! What became of each is folded from the thread's journal, as `receipts.rs` does it for reports. One that is proved
//! not to have arrived is held again. One that may have arrived isn't sent again, and is listed.

use super::deliver::LONGEST;
use super::receipts::Fate;
use super::state::{Fact, Message};
use super::{Daemon, Shared};
use crate::wire::{Held, utc};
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
        }
    }

    pub fn shown(&self) -> String {
        let (who, at, text) = (&self.introduction, utc(self.at_ms), &self.text);
        format!("{who}\nSent at {at} and held until now.\n\n{text}")
    }
}

impl From<&HeldMessage> for Held {
    fn from(it: &HeldMessage) -> Self {
        Self {
            id: it.id.clone(),
            from: it.from.clone(),
            at: utc(it.at_ms),
            text: it.text.clone(),
            goes_along: it.goes_along,
            may_have_arrived: it.may_have_arrived,
        }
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
        }
    }

    /// The message that carries them has met this fate. The same may be said again.
    pub fn settle(&mut self, message: &str, fate: Fate) {
        let is_in = |it: &HeldMessage| it.carried_by.as_deref() == Some(message);
        if fate == Fate::Arrived {
            return self.all.retain(|it| !is_in(it));
        }
        for it in self.all.iter_mut().filter(|it| is_in(it)) {
            match fate {
                Fate::Unknown => it.may_have_arrived = true,
                _ => it.carried_by = None,
            }
        }
    }

    /// Those that aren't on their way, the oldest first.
    pub fn listed(&self) -> impl Iterator<Item = &HeldMessage> {
        let all = self.all.iter();
        all.filter(|it| it.carried_by.is_none() || it.may_have_arrived)
    }

    fn waiting(&self) -> impl Iterator<Item = &HeldMessage> {
        self.all.iter().filter(|it| it.carried_by.is_none())
    }

    pub fn is_any_waiting(&self) -> bool {
        self.waiting().any(|it| it.goes_along)
    }

    /// One that can still be sent.
    pub fn named(&self, id: &str) -> Option<&HeldMessage> {
        self.waiting().find(|it| it.id == id)
    }

    /// The oldest that fit into this many bytes together, and their text. Without the one that is sent by itself.
    pub fn fitting(&self, mut room: usize, but: Option<&str>) -> (Vec<String>, Vec<String>) {
        let is_other = |it: &&HeldMessage| but != Some(it.id.as_str());
        let along = self.waiting().filter(|it| it.goes_along).filter(is_other);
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
        let first = self.waiting().find(|it| it.goes_along);
        match first.filter(|_| ids.is_empty()) {
            Some(it) => (vec![it.id.clone()], vec![it.shown()]),
            None => (ids, texts),
        }
    }
}

impl Daemon {
    /// Only once the CLI has what began the execution, so that a thread that couldn't be woken still has them held. And
    /// only while its shim is there, so that nothing waits on the way.
    pub fn give_held(&self, thread: &Shared) -> io::Result<()> {
        let (ids, texts) = {
            let thread = thread.borrow();
            let state = &thread.state;
            let process = &state.process;
            let is_there = thread.connections.contains_key(&process.proc_num) && !thread.behind;
            let is_ready = is_there
                && process.exit.is_none()
                && !state.is_closing(process)
                && state.is_under_way();
            if !is_ready {
                return Ok(());
            }
            let next = state.held.next();
            if next.0.is_empty() || !self.conflicts(&thread.handle).is_empty() {
                return Ok(());
            }
            next
        };
        let mut thread = thread.borrow_mut();
        let id = thread.state.next_id();
        let message = Message::of_held(id, ids, texts.join("\n\n"));
        thread.record(vec![Fact::Message(message)])
    }
}
