//! What goes on in the conversations of a person's `agy`, by its hook before each call of the model and by what it has saved.
//!
//! **Each has one thing to say.** The hook says that a turn begins, and only it can put a text in. What `agy` has saved says
//! that a turn has ended, and how, whether a prompt is the person's, and what became of a text. Several may have ended since anybody
//! looked, so all count that ended since the last one that was told of, in their order ([`Look`]). An Esc runs no hook, and that the
//! hook has printed a text proves nothing: `agy` may have stopped waiting for it.
//!
//! **The hook may be missed, and the end of its turn is told all the same**: it is looked for whether or not a turn is known to run. The
//! conversation that `agy` was started with counts from what was saved before ([`Talk::goes_on`]), one of which nothing is saved yet from its
//! first turn, and every other one from the first look on. Of what had ended by then nobody can say who began it, and the chat waits for the
//! person.
//!
//! **A text waits in here for the turn that `agy` was asked to begin for it** ([`Talk::hold`]), and the first call of the model in that
//! conversation takes it, whoever began that turn. Until then nobody else has it, so whatever ends the wait proves that it didn't arrive.

use crate::tui::Fate;
use serde_json::{Value, json};
use std::collections::BTreeSet;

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
    /// Whether nobody can tell what goes on there, and so nothing may be given. Said when it changes and when a turn has ended, as one of
    /// ours may be next.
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

/// What to read of a conversation. Both the hook and whoever looks from time to time read the same, and [`Talk`] hears of each turn once,
/// whoever comes first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    pub native_id: String,
    /// All since here. None: nobody knows yet where the last turn ended.
    pub since: Option<Mark>,
    pub offers: Vec<Open>,
}

/// An offer that a hook was given, for the turn behind this mark. Nobody knows yet whether the model has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Open {
    pub offer: String,
    pub native_id: String,
    pub since: Mark,
}

/// What was found, at one instant. **Each part counts by itself**, and is None if nobody can read that.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    /// The turns that have ended, in their order: all since [`Look::since`], and before those as many as it takes to have one that did
    /// more than make the conversation shorter.
    pub ended: Option<Vec<(Mark, End)>>,
    /// The steps with a prompt of the person's since then.
    pub prompts: Option<Vec<i64>>,
    /// Of each offer.
    pub offers: Option<Vec<Saved>>,
}

impl Seen {
    pub fn is_whole(&self) -> bool {
        self.ended.is_some() && self.prompts.is_some() && self.offers.is_some()
    }

    /// Behind the first and up to the second, if there is one.
    fn has_prompt(&self, since: Mark, until: Option<Mark>) -> bool {
        let is_in = |it: &i64| *it > since.step && until.is_none_or(|until| *it <= until.step);
        self.prompts.iter().flatten().any(is_in)
    }
}

/// What the hook is to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Nothing,
    /// The person's prompt begins the turn behind this mark, so something may go along: [`Talk::along`].
    Ask(Mark),
    Give(Vec<String>),
}

#[derive(Debug, Default)]
pub struct Talk {
    shown: Option<String>,
    /// How far that conversation is told of. None: nobody has read it since it is on the screen.
    told: Option<Told>,
    /// The conversation that `agy` was started with, and how far that had come.
    before: Option<(String, Told)>,
    /// What was said of it last, if anything was.
    is_unreadable: Option<bool>,
    held: Option<Gift>,
    open: Vec<Open>,
    news: Vec<News>,
}

#[derive(Debug, Clone, Copy)]
struct Told {
    /// The end of the last turn that has ended.
    mark: Mark,
    /// The person stopped the last one that did more than make the conversation shorter.
    was_stopped: bool,
    /// One has begun since.
    runs: bool,
}

impl Told {
    const NOTHING: Self = Self {
        mark: Mark::NONE,
        was_stopped: false,
        runs: false,
    };

    /// All of these have ended.
    fn after(ended: &[(Mark, End)]) -> Self {
        let mut told = Self::NOTHING;
        ended.iter().for_each(|(mark, end)| told.hear(*mark, *end));
        told
    }

    /// Somebody else has read more since.
    fn is_ahead_of(&self, seen: &Seen) -> bool {
        let ended = seen.ended.as_ref();
        ended.is_some_and(|it| it.last().map_or(-1, |it| it.0.turn) < self.mark.turn)
    }

    fn hear(&mut self, mark: Mark, end: End) {
        self.mark = mark;
        self.runs = false;
        if end != End::Compacted {
            self.was_stopped = end == End::Stopped;
        }
    }
}

impl Talk {
    /// `agy` is about to be started with this conversation, of which this was read.
    pub fn goes_on(native_id: String, seen: &Seen) -> Self {
        let ended = seen.ended.as_deref();
        Self {
            before: ended.map(|it| (native_id, Told::after(it))),
            ..Self::default()
        }
    }

    pub fn news(&mut self) -> Vec<News> {
        std::mem::take(&mut self.news)
    }

    pub fn is_shown(&self, native_id: &str) -> bool {
        self.shown.as_deref() == Some(native_id)
    }

    /// `is_saved`: there is something of it by now.
    pub fn show(&mut self, native_id: &str, is_saved: bool) {
        if self.is_shown(native_id) {
            return;
        }
        // If they were elsewhere first, another `agy` may have gone on with it since.
        let before = self.before.take().filter(|it| it.0 == native_id);
        self.told = match is_saved {
            true => before.map(|it| it.1),
            false => Some(Told::NOTHING),
        };
        if let Some(gift) = self.held.take() {
            self.settle(gift.offer, Fate::NotArrived);
        }
        self.shown = Some(native_id.to_owned());
        self.is_unreadable = None;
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

    /// Whether `agy` may be asked to begin a turn for what is held, by what was read for [`Talk::look`] right before. If not, nothing is held.
    pub fn may_begin(&mut self, look: &Look, seen: &Seen) -> bool {
        self.saw(look, seen, false);
        let Some(gift) = &self.held else {
            return false;
        };
        // The last turn ended in this `agy`, so a prompt behind that is of one that runs. Its hook may still come, or was missed.
        let is_prompted = self.told.is_some_and(|it| seen.has_prompt(it.mark, None));
        let is_whole = seen.is_whole();
        if is_whole && !is_prompted {
            return true;
        }
        let (offer, native_id) = (gift.offer.clone(), gift.native_id.clone());
        self.held = None;
        self.settle(offer, Fate::NotArrived);
        if is_whole {
            self.news.push(News::Began {
                native_id: native_id.clone(),
            });
            self.wrote(&native_id);
        }
        false
    }

    /// No turn came for it.
    pub fn give_up(&mut self, offer: &str) {
        if let Some(gift) = self.held.take_if(|it| it.offer == offer) {
            self.settle(gift.offer, Fate::NotArrived);
            self.waits(gift.native_id);
        }
    }

    /// What to read for [`Talk::called`].
    pub fn look(&self, native_id: &str) -> Look {
        let offers = self.open.iter();
        let offers = offers.filter(|it| it.native_id == native_id).cloned();
        let offers: Vec<_> = offers.collect();
        let told = self.told.filter(|_| self.is_shown(native_id));
        let marks = offers.iter().map(|it| it.since);
        Look {
            native_id: native_id.to_owned(),
            since: marks.chain(told.map(|it| it.mark)).min_by_key(|it| it.turn),
            offers,
        }
    }

    /// What to read from time to time, for [`Talk::saw`].
    pub fn looks(&self) -> Vec<Look> {
        let left = self.open.iter().map(|it| &it.native_id);
        let conversations: BTreeSet<_> = self.shown.iter().chain(left).collect();
        conversations.into_iter().map(|it| self.look(it)).collect()
    }

    /// Whether the last of all who read the one on the screen couldn't. Until one can, somebody has to try.
    pub fn is_unreadable(&self) -> bool {
        self.is_unreadable == Some(true)
    }

    /// `is_over`: `agy` is gone, so nothing more is saved.
    pub fn saw(&mut self, look: &Look, seen: &Seen, is_over: bool) {
        let native_id = &look.native_id;
        let is_shown = self.is_shown(native_id);
        if is_shown && self.told.is_none() {
            self.told = seen.ended.as_deref().map(Told::after);
        }
        let mut has_ended = false;
        for (mark, end) in seen.ended.iter().flatten() {
            if is_shown && let Some(told) = self.told.filter(|it| it.mark.turn < mark.turn) {
                has_ended = true;
                self.ended(
                    native_id,
                    seen.has_prompt(told.mark, Some(*mark)),
                    *mark,
                    *end,
                );
            }
            self.settle_open(look, seen, |it| it.since.turn < mark.turn);
        }
        self.settle_open(look, seen, |_| is_over);
        if !is_shown {
            return;
        }
        let is_so = !seen.is_whole();
        if self.is_unreadable.replace(is_so) != Some(is_so) || has_ended {
            self.news.push(News::IsUnreadable {
                native_id: native_id.clone(),
                is_so,
            });
        }
        // The hook may have missed it: `agy` asks it before it saves a prompt that comes while a message begins the turn.
        if let Some(told) = self.told.filter(|it| it.runs)
            && !told.is_ahead_of(seen)
            && seen.has_prompt(told.mark, None)
        {
            self.wrote(native_id);
        }
    }

    fn ended(&mut self, native_id: &str, has_prompt: bool, mark: Mark, end: End) {
        if let Some(told) = &mut self.told {
            told.hear(mark, end);
        }
        if has_prompt {
            self.wrote(native_id);
        }
        // What was offered before that waits for the person too.
        if end == End::Failed
            && let Some(gift) = self.held.take()
        {
            self.settle(gift.offer, Fate::NotArrived);
        }
        self.news.push(News::Ended {
            native_id: native_id.to_owned(),
            is_by_itself: end != End::Failed,
        });
    }

    /// Of those of which `is_over` says that their turn has ended, or `agy` has, something is said in any case.
    fn settle_open(&mut self, look: &Look, seen: &Seen, is_over: impl Fn(&Open) -> bool) {
        for (at, it) in look.offers.iter().enumerate() {
            if !self.open.contains(it) {
                continue;
            }
            let saved = seen.offers.as_ref().map(|offers| offers[at]);
            let fate = match saved {
                Some(Saved::Answered) => Fate::Arrived,
                Some(Saved::Compacted) => Fate::Unknown,
                _ if !is_over(it) => continue,
                // Whoever goes on with the conversation has it.
                Some(Saved::Yes) => Fate::Arrived,
                Some(Saved::No) => Fate::NotArrived,
                None => Fate::Unknown,
            };
            self.open.retain(|open| open != it);
            self.settle(it.offer.clone(), fate);
            if fate == Fate::NotArrived {
                self.waits(it.native_id.clone());
            }
        }
    }

    /// `agy` waits for the answer before it asks the model, and did so still after `look` was read for that. Otherwise the turn may be over
    /// in what was read, and that is for [`Talk::saw`] alone.
    pub fn called(&mut self, call: &Call, look: &Look, seen: &Seen) -> Answer {
        let native_id = &call.native_id;
        self.saw(look, seen, false);
        if !self.is_shown(native_id) {
            return Answer::Nothing;
        }
        // This call is of a turn that has ended meanwhile.
        if self.told.is_some_and(|it| it.is_ahead_of(seen)) {
            return Answer::Nothing;
        }
        // None: nobody could read where the last one ended.
        let told = self.told;
        let is_first = told.is_some_and(|it| !it.runs);
        self.told = told.map(|it| Told { runs: true, ..it });
        if is_first {
            self.news.push(News::Began {
                native_id: native_id.clone(),
            });
        }
        let Some(told) = told.filter(|_| seen.is_whole()) else {
            if let Some(gift) = self.held.take() {
                self.settle(gift.offer, Fate::NotArrived);
            }
            return Answer::Nothing;
        };
        let has_prompt = seen.has_prompt(told.mark, None);
        if has_prompt {
            self.wrote(native_id);
        }
        let is_prompt = is_first && has_prompt;
        // The summary would swallow it.
        if is_prompt && call.is_to_compact {
            return Answer::Nothing;
        }
        if let Some(gift) = self.held.take() {
            let is_after_stop = is_first && !has_prompt && told.was_stopped;
            return self.give(gift, told.mark, is_after_stop);
        }
        match is_prompt {
            true => Answer::Ask(told.mark),
            false => Answer::Nothing,
        }
    }

    /// It goes along with the prompt for which the hook asked.
    pub fn along(&mut self, gift: Gift, since: Mark) -> Answer {
        let runs = self.told.is_some_and(|it| it.runs && it.mark == since);
        if runs && self.is_shown(&gift.native_id) {
            return self.give(gift, since, false);
        }
        self.settle(gift.offer, Fate::NotArrived);
        Answer::Nothing
    }

    fn give(&mut self, gift: Gift, since: Mark, is_after_stop: bool) -> Answer {
        let text = match is_after_stop {
            true => format!("{STOPPED}\n\n{}", gift.text),
            false => gift.text,
        };
        self.open.push(Open {
            offer: gift.offer,
            native_id: gift.native_id,
            since,
        });
        Answer::Give(parts(&text))
    }

    /// `agy` is gone, and [`Talk::saw`] has heard so of every watch.
    pub fn end(&mut self) {
        if let Some(gift) = self.held.take() {
            self.settle(gift.offer, Fate::NotArrived);
        }
    }

    fn wrote(&mut self, native_id: &str) {
        self.news.push(News::Wrote {
            native_id: native_id.to_owned(),
        });
    }

    fn waits(&mut self, native_id: String) {
        self.news.push(News::Waits { native_id });
    }

    fn settle(&mut self, offer: String, fate: Fate) {
        self.news.push(News::Settled { offer, fate });
    }
}

/// `agy` saves them one after the other, so whoever finds the last line, which names the offer, finds all. That line stays whole.
fn parts(mut text: &str) -> Vec<String> {
    let last_line = text.len() - text.rfind('\n').unwrap_or(0);
    let mut parts = Vec::new();
    while text.len() > MOST_IN_ONE {
        let most = match text.len().saturating_sub(last_line) {
            0 => MOST_IN_ONE,
            before => before.min(MOST_IN_ONE),
        };
        let (part, rest) = text.split_at(text.floor_char_boundary(most));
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
