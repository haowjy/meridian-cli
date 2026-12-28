//! What a hub says of its machines in its log, one line for each thing that happened. It decides and does no I/O.
//!
//! Whoever reaches the hub can have it refuse them, as often as they like. So only what someone did who has a key or a
//! token that the hub knows gets a line of its own, and the same refusal or leaving gets one once. Of everybody else there is a
//! count, now and then. No text of theirs is ever in it.

use super::frame::Refusal;
use super::presence::{Event, File};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// Between two counts of strangers.
const PAUSE: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Default)]
pub struct Log {
    /// By whose key or token it was: all it was refused for.
    refused: BTreeMap<File, BTreeSet<Refusal>>,
    /// A key that left can come back and leave again, as often as its holder likes.
    left: BTreeSet<String>,
    /// By why, since the last count.
    strangers: BTreeMap<String, u64>,
    counted: Option<Instant>,
}

impl Log {
    /// `who` is a machine's name and ID.
    pub fn happened(&mut self, id: &str, who: &str, event: Event) -> Option<String> {
        match event {
            Event::Left if !self.left.insert(id.to_owned()) => return None,
            Event::Left => {}
            Event::Enrolled | Event::LetIn | Event::Revoked | Event::Quarantined => {
                self.left.remove(id);
                self.forget(&File::Machine(id.to_owned()));
            }
        }
        if event == Event::Quarantined {
            // That it isn't let in follows from this.
            let refused = self.refused.entry(File::Machine(id.to_owned()));
            refused.or_default().insert(Refusal::Duplicate);
        }
        Some(match event {
            Event::Enrolled => format!("{who} has joined"),
            Event::Left => format!(
                "{who} has left. If a copy of its home comes with the same key, it is let in: `meridian-next hub revoke \
                 {id}` ends that key"
            ),
            Event::Quarantined => format!(
                "{who} is shut out: two copies of it connect, over and over. Run `meridian-next hub leave` on the copy, \
                 then `meridian-next hub unquarantine {id}` here"
            ),
            Event::LetIn => format!("{who} may connect again, by `hub unquarantine`"),
            Event::Revoked => format!("{who} is revoked, by `hub revoke`"),
        })
    }

    /// Whoever has this machine's key, or this token. `None` when that was said before.
    pub fn refused(&mut self, whose: &File, who: &str, refusal: Refusal) -> Option<String> {
        let before = self.refused.entry(whose.clone()).or_default();
        let is_new = before.insert(refusal);
        is_new.then(|| format!("{who} is refused: {}", refusal.closed().reason))
    }

    /// It was let in, or is gone: the next time it is refused is news again.
    pub fn forget(&mut self, whose: &File) {
        self.refused.remove(whose);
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
