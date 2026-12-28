//! What a hub says of its machines in its log, one line for each thing that happened. It decides and does no I/O.
//!
//! Whoever reaches the hub can have it refuse them, as often as they like. So only what someone did who has a key or a
//! token that the hub knows gets a line of its own, and the same refusal gets one once. Of everybody else there is a
//! count, now and then. No text of theirs is ever in it.

use super::frame::Refusal;
use super::presence::Event;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Between two counts of strangers.
const PAUSE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Default)]
pub struct Log {
    /// By who it was: why they were refused last.
    refused: BTreeMap<String, Refusal>,
    /// By why, since the last count.
    strangers: BTreeMap<String, u64>,
    counted: Option<Instant>,
}

impl Log {
    /// `who` is a machine's name and ID.
    pub fn happened(&mut self, id: &str, who: &str, event: Event) -> String {
        self.refused.remove(id);
        if event == Event::Quarantined {
            // That it isn't let in follows from this.
            self.refused.insert(id.to_owned(), Refusal::Duplicate);
        }
        match event {
            Event::Enrolled => format!("{who} has joined"),
            Event::Left => format!("{who} has left"),
            Event::CopyLeft => format!(
                "{who}: one of the homes that are this machine has left, and the place is kept for the other"
            ),
            Event::Quarantined => format!(
                "{who} is shut out: two copies of it connect, over and over. Run `meridian-next hub leave` on the copy, \
                 and `meridian-next hub unquarantine {id}` here"
            ),
            Event::LetIn => format!("{who} may connect again, by `hub unquarantine`"),
            Event::Revoked => format!("{who} is revoked, by `hub revoke`"),
        }
    }

    /// The machine, or whoever has the token, that `key` names. `None` when that was said before.
    pub fn refused(&mut self, key: &str, who: &str, refusal: Refusal) -> Option<String> {
        let before = self.refused.insert(key.to_owned(), refusal);
        (before != Some(refusal)).then(|| format!("{who} is refused: {}", refusal.closed().reason))
    }

    /// The next time it is refused is news again.
    pub fn let_in(&mut self, id: &str) {
        self.refused.remove(id);
    }

    /// Someone of whom nothing is known, or a connection that couldn't be taken.
    pub fn stranger(&mut self, why: &str) {
        *self.strangers.entry(why.to_owned()).or_insert(0) += 1;
    }

    /// Time has passed.
    pub fn count(&mut self, now: Instant) -> Option<String> {
        let is_soon = |at: Instant| now.duration_since(at) < PAUSE;
        if self.strangers.is_empty() || self.counted.is_some_and(is_soon) {
            return None;
        }
        self.counted = Some(now);
        let counts = std::mem::take(&mut self.strangers);
        let counts: Vec<_> = counts
            .iter()
            .map(|(why, it)| format!("{it} {why}"))
            .collect();
        Some(format!(
            "connections that ended before they showed a key or a token of this hub: {}",
            counts.join(", ")
        ))
    }
}
