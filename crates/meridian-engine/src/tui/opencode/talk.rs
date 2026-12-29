//! What goes on in the conversations of a person's OpenCode, by what its TUI asks for and by a stream of events that is
//! Meridian's own: where the person is, whether a turn runs there, and whether they have stopped it.
//!
//! **An event may come later than a request that was made after it**, as it does for the TUI: OpenCode tells up to 70 ms after the
//! fact. So no event says that something may be given now, which goes by requests and their answers ([`super::Gate`]). What the
//! two have to do with each other goes by IDs and by the clock that counts requests: a prompt is noted before OpenCode has it,
//! so whatever tells of it comes later.
//!
//! **Only a prompt that came after the last boundary brings the person back** ([`Talk::draw_boundary`]). OpenCode names it
//! by the ID that the TUI gave it when a turn takes it in. What has no ID, such as a command, brings nobody back.

use super::{Asks, text};
use crate::events::HarnessEvent;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// For the chat's client. **Each names its conversation**: what comes late for another than the one that the person is in changes
/// nothing there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// The person is in this one now.
    Shown { native_id: String },
    /// A turn runs in it.
    Began { native_id: String },
    /// A turn has taken in a prompt of the person's.
    Wrote { native_id: String },
    Ended {
        native_id: String,
        /// Neither stopped nor failed.
        is_by_itself: bool,
        context_tokens: Option<u64>,
    },
    /// Only the person goes on.
    Waits { native_id: String },
    /// What can't be done there, besides waiting for the person. None: nothing any more.
    Lacks {
        native_id: String,
        lack: Option<Lack>,
    },
}

/// The first that applies is said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lack {
    /// Nothing of ours may go to it any more, for as long as the server lives.
    TakesNothing,
    /// A post had no answer, so OpenCode may begin a turn with it at any time. No turn of ours starts any more, in any
    /// conversation, for as long as the server lives.
    StartsNothing,
    /// Something that the person asked for there has no answer yet, and no turn of ours starts before that.
    IsAsked,
}

#[derive(Debug, Default)]
pub struct Talk {
    shown: Option<String>,
    clock: u64,
    /// When the person last stopped something, a turn didn't end well, or something may have been missed.
    boundary: u64,
    /// The person's prompts that no turn has taken in, each by when it came.
    prompts: BTreeMap<String, u64>,
    /// [`Lack::StartsNothing`].
    is_unsure: bool,
    /// [`Lack::TakesNothing`].
    refused: BTreeSet<String>,
    /// [`Lack::IsAsked`].
    asked: BTreeSet<String>,
    active: BTreeSet<String>,
    /// The stream has broken off, and OpenCode hasn't said since then what runs.
    is_in_the_dark: bool,
    context_tokens: BTreeMap<String, u64>,
    news: Vec<News>,
}

impl Talk {
    pub fn news(&mut self) -> Vec<News> {
        std::mem::take(&mut self.news)
    }

    /// The person writes here. Returns whether they were elsewhere before.
    pub fn show(&mut self, native_id: &str) -> bool {
        if self.is_shown(native_id) {
            return false;
        }
        self.draw_boundary();
        self.shown = Some(native_id.to_owned());
        let shown = || native_id.to_owned();
        self.news.push(News::Shown { native_id: shown() });
        if self.lack(native_id).is_some() {
            self.say_lack(native_id);
        }
        true
    }

    fn is_shown(&self, native_id: &str) -> bool {
        self.shown.as_deref() == Some(native_id)
    }

    /// What the person sent until now no longer brings them back.
    fn draw_boundary(&mut self) {
        self.clock += 1;
        self.boundary = self.clock;
    }

    /// It moves when the person stops something or goes elsewhere, when a turn doesn't end well, and when something may have been
    /// missed. Nothing starts a turn that was asked for before that.
    pub fn boundary(&self) -> u64 {
        self.boundary
    }

    fn stop(&mut self) {
        self.draw_boundary();
        let waits = self
            .shown
            .clone()
            .map(|native_id| News::Waits { native_id });
        self.news.extend(waits);
    }

    /// A request of the person's to a conversation, before anything holds it up. Returns whether something may go along with it.
    pub fn on_request(&mut self, native_id: &str, asks: Asks, body: &Value) -> bool {
        let is_stop = match asks {
            Asks::Prompt => {
                self.clock += 1;
                if let Some(id) = text(body, "/id") {
                    self.prompts.insert(id.to_owned(), self.clock);
                }
                return self.is_shown(native_id)
                    && matches!(text(body, "/delivery"), None | Some("steer"));
            }
            Asks::Stop => true,
            Asks::Answer => text(body, "/decision") == Some("reject"),
            Asks::Command | Asks::Other => false,
        };
        // The "no" to a subagent ends only that one, and its result goes on here by itself.
        if is_stop && self.is_shown(native_id) {
            self.stop();
        }
        false
    }

    /// OpenCode refused what the person sent, so no turn comes of it. Or there is something that only they can clear, by their
    /// next prompt.
    pub fn waits(&mut self, native_id: &str) {
        let native_id = native_id.to_owned();
        self.news.push(News::Waits { native_id });
    }

    fn lack(&self, native_id: &str) -> Option<Lack> {
        let lacks = [
            (self.refused.contains(native_id), Lack::TakesNothing),
            (self.is_unsure, Lack::StartsNothing),
            (self.asked.contains(native_id), Lack::IsAsked),
        ];
        lacks
            .into_iter()
            .find_map(|(is_so, it)| is_so.then_some(it))
    }

    fn say_lack(&mut self, native_id: &str) {
        self.news.push(News::Lacks {
            native_id: native_id.to_owned(),
            lack: self.lack(native_id),
        });
    }

    pub fn takes_nothing(&mut self, native_id: &str) {
        self.refused.insert(native_id.to_owned());
        self.say_lack(native_id);
    }

    /// Whether something that the person asked for there has been without an answer for long.
    pub fn is_asked(&mut self, native_id: &str, is_asked: bool) {
        let has_changed = match is_asked {
            true => self.asked.insert(native_id.to_owned()),
            false => self.asked.remove(native_id),
        };
        if has_changed {
            self.say_lack(native_id);
        }
    }

    /// A post that may begin a turn has no answer.
    pub fn lost_one(&mut self) {
        self.is_unsure = true;
        self.stop();
        if let Some(shown) = self.shown.clone() {
            self.say_lack(&shown);
        }
    }

    /// The stream has broken off. What happens until [`Self::on_active`] nobody hears.
    pub fn missed(&mut self) -> Option<HarnessEvent> {
        self.stop();
        let was_known = !std::mem::replace(&mut self.is_in_the_dark, true);
        was_known.then_some(HarnessEvent::ActivityKnown { is_known: false })
    }

    /// The conversations in which a turn runs, by what OpenCode says once the stream is open. **What the stream has told since it
    /// was opened comes after this**: it leaves nothing out from there on, so whether the answer is older or newer than some of
    /// it, the last word is right.
    pub fn on_active(&mut self, active: &Map<String, Value>) -> Vec<HarnessEvent> {
        let known = self.active.iter().chain(active.keys());
        let known: BTreeSet<_> = known.cloned().collect();
        let set = known.into_iter().filter_map(|native_id| {
            let is_active = active.contains_key(&native_id);
            self.set_active(&native_id, is_active)
        });
        let mut said: Vec<_> = set.collect();
        if std::mem::take(&mut self.is_in_the_dark) {
            said.push(HarnessEvent::ActivityKnown { is_known: true });
        }
        said
    }

    fn set_active(&mut self, native_id: &str, active: bool) -> Option<HarnessEvent> {
        let native_id = native_id.to_owned();
        let is_new = match active {
            true => self.active.insert(native_id.clone()),
            false => self.active.remove(&native_id),
        };
        is_new.then_some(HarnessEvent::ConversationActive { native_id, active })
    }

    /// An event of the stream. Most are of no use here and aren't read. Returns what goes into the log.
    pub fn on_event(&mut self, event: &str) -> Option<HarnessEvent> {
        const USED: [&str; 3] = [
            "\"session.execution.",
            "\"session.inbox.delivered\"",
            "\"session.step.ended\"",
        ];
        if !USED.iter().any(|it| event.contains(it)) {
            return None;
        }
        let event = serde_json::from_str::<Value>(event).unwrap_or_default();
        let (kind, data) = (text(&event, "/type")?, &event["data"]);
        let native_id = text(data, "/sessionID").unwrap_or_default();
        let is_active = self.tell(native_id, kind, data)?;
        self.set_active(native_id, is_active)
    }

    /// Returns whether a turn runs from now on, if it says so.
    fn tell(&mut self, native_id: &str, kind: &str, data: &Value) -> Option<bool> {
        let is_shown = self.is_shown(native_id);
        let to = || native_id.to_owned();
        match kind {
            "session.execution.started" => {
                self.news.push(News::Began { native_id: to() });
                Some(true)
            }
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                let is_by_itself = kind == "session.execution.succeeded";
                if is_shown && !is_by_itself {
                    self.draw_boundary();
                }
                self.news.push(News::Ended {
                    native_id: to(),
                    is_by_itself,
                    context_tokens: self.context_tokens.get(native_id).copied(),
                });
                Some(false)
            }
            "session.inbox.delivered" => {
                let id = text(data, "/inboxID").unwrap_or_default();
                let came = self.prompts.remove(id);
                if came.is_some_and(|at| at > self.boundary) && is_shown {
                    self.news.push(News::Wrote { native_id: to() });
                }
                None
            }
            "session.step.ended" => {
                let count = |it| data["tokens"].pointer(it).and_then(Value::as_u64);
                let all = [
                    "/input",
                    "/output",
                    "/reasoning",
                    "/cache/read",
                    "/cache/write",
                ];
                let sum = all.into_iter().filter_map(count).sum();
                self.context_tokens.insert(to(), sum);
                None
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
