//! What goes on in the conversations of a person's `agy`, by its hook before each call of the model and by what it has saved.
//!
//! **Each has one thing to say.** The hook says that a turn begins, and only it can put a text in. What `agy` has saved says
//! that a turn has ended, and how, whether a prompt is the person's, and what became of a text. An Esc runs no hook, and that the
//! hook has printed a text proves nothing: `agy` may have stopped waiting for it.
//!
//! **A text waits in here for the turn that `agy` was asked to begin for it** ([`Talk::hold`]), and the first call of the model in that
//! conversation takes it, whoever began that turn. Until then nobody else has it, so whatever ends the wait proves that it didn't arrive.

use crate::tui::Fate;
use serde_json::{Value, json};

/// What `agy` is sent to begin a turn. It has it saved only after the hook, so behind the text that the hook puts in. After an Esc
/// it may get to the agent much later, beside a prompt of the person's.
pub const WAKE: &str =
    "[Meridian] Wake signal. It asks for nothing itself; act on the other messages.";

const STOPPED: &str = "[Meridian] The user pressed Esc to stop the previous turn. The work they stopped stays stopped until \
    they ask for it again. What follows arrived through Meridian since then.";

/// `agy` cuts what a hook puts in behind about 49,000 bytes, without a word.
const MOST_IN_ONE: usize = 47_000;

/// For the chat's client. **Each names its conversation**: what comes late for another than the one that the person is in changes
/// nothing there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// The person is in this one now.
    Shown {
        native_id: String,
    },
    /// A turn runs in it.
    Began {
        native_id: String,
    },
    /// A turn has taken in a prompt of the person's.
    Wrote {
        native_id: String,
    },
    Ended {
        native_id: String,
        /// It didn't fail. One that the person stopped counts as such, as they are told so ([`STOPPED`]).
        is_by_itself: bool,
    },
    /// Only the person goes on: something of ours didn't get in, and would not the next time either.
    Waits {
        native_id: String,
    },
    /// Whether nobody can tell what goes on there, and so nothing may be given.
    IsUnreadable {
        native_id: String,
        is_so: bool,
    },
    Settled {
        offer: String,
        fate: Fate,
    },
}

/// A text for the agent in this conversation. Its last line names the offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gift {
    pub offer: String,
    pub native_id: String,
    pub text: String,
}

/// `agy` is about to ask the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub native_id: String,
    is_to_compact: bool,
}

/// What the hook's program was told. None for a subagent, whose conversation the person never sees.
pub fn read_call(payload: &Value) -> Option<Call> {
    let native_id = payload["conversationId"].as_str()?;
    if payload["rootConversationId"].as_str()? != native_id {
        return None;
    }
    let typed = payload["lastUserInput"].as_str().unwrap_or_default();
    Some(Call {
        native_id: native_id.to_owned(),
        is_to_compact: typed.split_whitespace().next() == Some("/compact"),
    })
}

/// What a hook prints to have `agy` put these in before the model is asked.
pub fn put_in(texts: &[String]) -> Value {
    let steps = texts
        .iter()
        .map(|it| json!({ "systemMessage": { "systemMessage": it } }));
    json!({ "injectSteps": steps.collect::<Vec<_>>() })
}

/// What was saved of the turns before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Before {
    pub mark: Mark,
    /// The person stopped the last one, but for those that only made the conversation shorter.
    pub was_stopped: bool,
    /// Their prompt is there, and none of those turns had it.
    pub has_prompt: bool,
}

/// Where the last turn ended: its number, and the last step that it knew of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub turn: i64,
    pub step: i64,
}

impl Mark {
    /// Before any.
    pub const NONE: Self = Self { turn: -1, step: -1 };
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Finished,
    Stopped,
    /// It only made the conversation shorter.
    Compacted,
    Failed,
}

/// What was saved of a text of ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    No,
    Yes,
    /// The model has said something with it.
    Answered,
    /// The model got a summary in its place, which may leave it out.
    Compacted,
}

/// What to look for in the files of a conversation: how the first turn after the mark ended and, if one is named, what became of an offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    pub native_id: String,
    pub since: Mark,
    pub offer: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    pub end: Option<End>,
    /// That turn has a prompt of the person's.
    pub has_prompt: bool,
    pub saved: Saved,
}

/// What the hook is to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Nothing,
    /// The person's prompt begins a turn, so something may go along: [`Talk::along`].
    Ask,
    Give(Vec<String>),
}

#[derive(Debug, Default)]
pub struct Talk {
    shown: Option<String>,
    /// One runs in the conversation on the screen, since here.
    turn: Option<Mark>,
    held: Option<Gift>,
    /// The offers that a hook was given, and nobody knows yet whether the model has them.
    open: Vec<Watch>,
    news: Vec<News>,
}

impl Talk {
    pub fn news(&mut self) -> Vec<News> {
        std::mem::take(&mut self.news)
    }

    pub fn is_shown(&self, native_id: &str) -> bool {
        self.shown.as_deref() == Some(native_id)
    }

    pub fn show(&mut self, native_id: &str) {
        if self.is_shown(native_id) {
            return;
        }
        if let Some(gift) = self.held.take() {
            self.settle(gift.offer, Fate::NotArrived);
        }
        self.shown = Some(native_id.to_owned());
        self.turn = None;
        self.news.push(News::Shown {
            native_id: native_id.to_owned(),
        });
    }

    /// For the next call of the model there.
    pub fn hold(&mut self, gift: Gift) {
        match self.is_shown(&gift.native_id) && self.held.is_none() {
            true => self.held = Some(gift),
            false => self.settle(gift.offer, Fate::NotArrived),
        }
    }

    pub fn holds(&self, offer: &str) -> bool {
        self.held.as_ref().is_some_and(|it| it.offer == offer)
    }

    /// No turn came for it.
    pub fn give_up(&mut self, offer: &str) {
        if let Some(gift) = self.held.take_if(|it| it.offer == offer) {
            self.settle(gift.offer, Fate::NotArrived);
            self.waits(gift.native_id);
        }
    }

    /// `before` is None if nobody can read it.
    pub fn called(&mut self, call: &Call, before: Option<Before>) -> Answer {
        let native_id = &call.native_id;
        if !self.is_shown(native_id) {
            return Answer::Nothing;
        }
        self.is_unreadable(native_id, before.is_none());
        let Some(before) = before else {
            if let Some(gift) = &self.held {
                let offer = gift.offer.clone();
                self.give_up(&offer);
            }
            return Answer::Nothing;
        };
        // One that begins behind another end than the turn that is known. The number that `agy` gives its calls says nothing more.
        let is_first = self.turn != Some(before.mark);
        if is_first {
            self.turn = Some(before.mark);
            self.news.push(News::Began {
                native_id: native_id.clone(),
            });
        }
        if before.has_prompt {
            self.news.push(News::Wrote {
                native_id: native_id.clone(),
            });
        }
        let is_prompt = is_first && before.has_prompt;
        // The summary would swallow it.
        if is_prompt && call.is_to_compact {
            return Answer::Nothing;
        }
        if let Some(gift) = self.held.take() {
            let is_after_stop = is_first && !before.has_prompt && before.was_stopped;
            return self.give(gift, before.mark, is_after_stop);
        }
        match is_prompt {
            true => Answer::Ask,
            false => Answer::Nothing,
        }
    }

    /// It goes along with the prompt for which the hook asked.
    pub fn along(&mut self, gift: Gift) -> Answer {
        match self.turn {
            Some(since) if self.is_shown(&gift.native_id) => self.give(gift, since, false),
            _ => {
                self.settle(gift.offer, Fate::NotArrived);
                Answer::Nothing
            }
        }
    }

    fn give(&mut self, gift: Gift, since: Mark, is_after_stop: bool) -> Answer {
        let Gift {
            offer,
            native_id,
            text,
        } = gift;
        self.open.push(Watch {
            native_id,
            since,
            offer: Some(offer),
        });
        let text = match is_after_stop {
            true => format!("{STOPPED}\n\n{text}"),
            false => text,
        };
        Answer::Give(parts(&text))
    }

    /// What to look for now, in this order.
    pub fn watches(&self) -> Vec<Watch> {
        let shown = self.shown.clone().zip(self.turn);
        let turn = shown.map(|(native_id, since)| Watch {
            native_id,
            since,
            offer: None,
        });
        turn.into_iter().chain(self.open.iter().cloned()).collect()
    }

    /// What was found, or None if nobody can read it. `is_over`: `agy` is gone, so nothing more is saved.
    pub fn saw(&mut self, watch: &Watch, seen: Option<Seen>, is_over: bool) {
        match &watch.offer {
            Some(offer) => self.saw_offer(watch, offer, seen, is_over),
            None => self.saw_turn(watch, seen),
        }
    }

    fn saw_turn(&mut self, watch: &Watch, seen: Option<Seen>) {
        let native_id = &watch.native_id;
        // It may have changed while somebody looked.
        if !self.is_shown(native_id) || self.turn != Some(watch.since) {
            return;
        }
        self.is_unreadable(native_id, seen.is_none());
        // The hook may have missed it: `agy` asks it before it saves a prompt that comes while a message begins the turn.
        if seen.is_some_and(|it| it.has_prompt) {
            self.news.push(News::Wrote {
                native_id: native_id.clone(),
            });
        }
        if let Some(end) = seen.and_then(|it| it.end) {
            self.turn = None;
            self.news.push(News::Ended {
                native_id: native_id.clone(),
                is_by_itself: end != End::Failed,
            });
        }
    }

    fn saw_offer(&mut self, watch: &Watch, offer: &str, seen: Option<Seen>, is_over: bool) {
        if !self.open.contains(watch) {
            return;
        }
        let is_over = is_over || seen.is_some_and(|it| it.end.is_some());
        let fate = match seen.map(|it| it.saved) {
            Some(Saved::Answered) => Fate::Arrived,
            Some(Saved::Compacted) => Fate::Unknown,
            _ if !is_over => return,
            // Whoever goes on with the conversation has it.
            Some(Saved::Yes) => Fate::Arrived,
            Some(Saved::No) => Fate::NotArrived,
            None => Fate::Unknown,
        };
        self.open.retain(|it| it != watch);
        self.settle(offer.to_owned(), fate);
        if fate == Fate::NotArrived {
            self.waits(watch.native_id.clone());
        }
    }

    /// `agy` is gone, and [`Talk::saw`] has heard so of every watch.
    pub fn end(&mut self) {
        if let Some(gift) = self.held.take() {
            self.settle(gift.offer, Fate::NotArrived);
        }
    }

    fn is_unreadable(&mut self, native_id: &str, is_so: bool) {
        self.news.push(News::IsUnreadable {
            native_id: native_id.to_owned(),
            is_so,
        });
    }

    fn waits(&mut self, native_id: String) {
        self.news.push(News::Waits { native_id });
    }

    fn settle(&mut self, offer: String, fate: Fate) {
        self.news.push(News::Settled { offer, fate });
    }
}

/// `agy` saves them one after the other, so whoever finds the end of the last one finds all.
fn parts(mut text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    while text.len() > MOST_IN_ONE {
        let (part, rest) = text.split_at(text.floor_char_boundary(MOST_IN_ONE));
        parts.push(part.to_owned());
        text = rest;
    }
    parts.push(text.to_owned());
    parts
}

/// How a turn ended, from what `agy` saves of that, and the last step that it knew of. None for what this can't read.
pub fn read_end(saved: &[u8]) -> Option<(End, i64)> {
    // A protobuf's fields: 1 is the reason, 3 is the step, and one that is left out is 0.
    let (mut reason, mut step) = (0, 0);
    let mut rest = saved;
    while !rest.is_empty() {
        let key = number(&mut rest)?;
        let length = match key & 7 {
            0 => {
                let value = number(&mut rest)?;
                match key >> 3 {
                    1 => reason = value,
                    3 => step = value,
                    _ => {}
                }
                0
            }
            1 => 8,
            2 => usize::try_from(number(&mut rest)?).ok()?,
            5 => 4,
            _ => return None,
        };
        rest = rest.get(length..)?;
    }
    let end = match reason {
        4 => End::Finished,
        // Esc, and "no" to a tool.
        2 => End::Stopped,
        9 => End::Compacted,
        _ => End::Failed,
    };
    Some((end, i64::try_from(step).ok()?))
}

fn number(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests;
