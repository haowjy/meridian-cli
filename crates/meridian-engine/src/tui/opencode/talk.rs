//! What goes on in the conversations of a person's OpenCode, by what its TUI asks for and by the TUI's own stream of events:
//! where the person is, whether a turn runs there, whether they have stopped it, and who answers when the agent asks something.
//!
//! **Both pass through the shim one after the other**, so there is one order, and one clock that counts it.
//!
//! **Only a prompt that came after the last boundary brings the person back** ([`Talk::draw_boundary`]). OpenCode names it
//! by the ID that the TUI gave it when a turn takes it in. What has no ID, such as a command, brings nobody back.
//!
//! **A turn is ours if the first that it takes in is a post of ours, until something that the person sent joins it.** Each
//! stream is judged by what has passed on it alone. On one that began in the middle of a turn nobody knows, so the person is
//! asked.

use super::gate::OURS;
use super::{Asks, encoded, request, text};
use crate::contract::HttpRequest;
use crate::events::HarnessEvent;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// What OpenCode asks the person in a turn that a report or a message has started is declined, as nobody may be there. Were
/// the TUI asked, the turn would wait for a person, and a key that was meant for their draft could approve it.
const DECLINES_IN_OUR_TURN: bool = true;

/// The agent gets it as the answer, and its turn goes on.
const NOBODY_IS_THERE: &str = "[Meridian] Declined by Meridian, not by the person: a report or a message has started this turn, \
    and nobody may be there to answer. Go on without it, and say in your answer what you could not do.";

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
    /// Nothing of ours may go to it any more.
    TakesNothing { native_id: String },
}

/// What an event is to the shim. It goes on to the TUI unless it is declined.
#[derive(Debug, PartialEq)]
pub enum Heard {
    Nothing,
    /// For the log.
    Active(HarnessEvent),
    /// The TUI isn't asked, and OpenCode is told this instead.
    Decline(HttpRequest),
}

#[derive(Debug, Default)]
pub struct Talk {
    shown: Option<String>,
    clock: u64,
    /// When the person last stopped something, a turn didn't end well, or something may have been missed.
    boundary: u64,
    /// The person's prompts that no turn has taken in, each by when it came.
    prompts: BTreeMap<String, u64>,
    /// A post had no answer, so OpenCode may begin a turn with it at any time. No turn of ours starts any more, as long as this
    /// server lives.
    is_unsure: bool,
    /// They have shown that they take nothing of ours.
    refused: BTreeSet<String>,
    /// In the order in which they were opened. The chat hears of the first alone, or it would hear all twice.
    streams: Vec<Stream>,
    opened: u64,
    active: BTreeSet<String>,
    context_tokens: BTreeMap<String, u64>,
    news: Vec<News>,
}

/// A TUI's stream of events.
#[derive(Debug, Default)]
struct Stream {
    number: u64,
    turns: BTreeMap<String, Turn>,
    /// What waits in the inboxes and that the person didn't send, such as the result of a subagent.
    by_itself: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Turn {
    /// It has taken in nothing yet.
    Began,
    Ours,
    Theirs,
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
        if self.refused.contains(native_id) {
            self.news.push(News::TakesNothing { native_id: shown() });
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

    /// For as long as the server lives.
    pub fn takes_nothing(&mut self, native_id: &str) {
        self.refused.insert(native_id.to_owned());
        let native_id = native_id.to_owned();
        self.news.push(News::TakesNothing { native_id });
    }

    /// A post has no answer.
    pub fn lost_one(&mut self) {
        self.is_unsure = true;
        self.stop();
    }

    /// A TUI has a stream of events. Returns its number.
    pub fn connected(&mut self) -> u64 {
        self.opened += 1;
        self.streams.push(Stream {
            number: self.opened,
            ..Stream::default()
        });
        self.opened
    }

    pub fn disconnected(&mut self, number: u64) {
        let was_heard = self.is_heard(number);
        self.streams.retain(|it| it.number != number);
        if was_heard {
            self.stop();
        }
    }

    fn is_heard(&self, number: u64) -> bool {
        self.streams.first().is_some_and(|it| it.number == number)
    }

    /// The conversations in which a turn runs, by what OpenCode says once the stream is open. What changed before that nobody
    /// has heard.
    pub fn on_active(&mut self, number: u64, active: &Value) -> Vec<HarnessEvent> {
        let Some(active) = active.as_object().filter(|_| self.is_heard(number)) else {
            return Vec::new();
        };
        let known = self.active.iter().chain(active.keys());
        let known: BTreeSet<_> = known.cloned().collect();
        let set = known.into_iter().filter_map(|native_id| {
            let is_active = active.contains_key(&native_id);
            self.set_active(&native_id, is_active)
        });
        set.collect()
    }

    fn set_active(&mut self, native_id: &str, active: bool) -> Option<HarnessEvent> {
        let native_id = native_id.to_owned();
        let is_new = match active {
            true => self.active.insert(native_id.clone()),
            false => self.active.remove(&native_id),
        };
        is_new.then_some(HarnessEvent::ConversationActive { native_id, active })
    }

    /// An event of a TUI's stream, before the TUI has it. Most are of no use here and aren't read.
    pub fn on_event(&mut self, number: u64, event: &str) -> Heard {
        const USED: [&str; 5] = [
            "\"session.execution.",
            "\"session.inbox.",
            "\"session.step.ended\"",
            "\"permission.asked\"",
            "\"form.created\"",
        ];
        if !USED.iter().any(|it| event.contains(it)) {
            return Heard::Nothing;
        }
        let event = serde_json::from_str::<Value>(event).unwrap_or_default();
        let is_heard = self.is_heard(number);
        let mut streams = self.streams.iter_mut();
        let (Some(stream), Some(kind)) = (
            streams.find(|it| it.number == number),
            text(&event, "/type"),
        ) else {
            return Heard::Nothing;
        };
        let data = &event["data"];
        let native_id = text(data, "/sessionID").or(text(data, "/form/sessionID"));
        let native_id = native_id.unwrap_or_default();
        if let "permission.asked" | "form.created" = kind {
            let is_ours = stream.turns.get(native_id) == Some(&Turn::Ours);
            let declined = is_ours && DECLINES_IN_OUR_TURN;
            let decline = declined.then(|| decline(native_id, kind, data)).flatten();
            return decline.map_or(Heard::Nothing, Heard::Decline);
        }
        stream.hear(native_id, kind, data);
        if !is_heard {
            return Heard::Nothing;
        }
        let is_active = self.tell(native_id, kind, data);
        let event = is_active.and_then(|it| self.set_active(native_id, it));
        event.map_or(Heard::Nothing, Heard::Active)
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
                if came.is_some_and(|at| at > self.boundary) && is_shown && !self.is_unsure {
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

impl Stream {
    fn hear(&mut self, native_id: &str, kind: &str, data: &Value) {
        let item = || text(data, "/inboxID").unwrap_or_default().to_owned();
        match kind {
            "session.execution.started" => {
                self.turns.insert(native_id.to_owned(), Turn::Began);
            }
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                self.turns.remove(native_id);
            }
            "session.inbox.enqueued" => {
                if text(data, "/item/type").is_some_and(|it| it != "user") {
                    self.by_itself.insert(item());
                }
            }
            "session.inbox.cancelled" => {
                self.by_itself.remove(&item());
            }
            "session.inbox.delivered" => {
                let item = item();
                // One that was put in before this stream began may be the person's.
                let is_by_itself = self.by_itself.remove(&item);
                if let Some(turn) = self.turns.get_mut(native_id) {
                    *turn = match *turn {
                        _ if !is_by_itself => Turn::Theirs,
                        Turn::Began if item.starts_with(OURS) => Turn::Ours,
                        Turn::Began => Turn::Theirs,
                        known => known,
                    };
                }
            }
            _ => {}
        }
    }
}

/// Without a reason the turn would end.
fn decline(native_id: &str, kind: &str, data: &Value) -> Option<HttpRequest> {
    if kind == "form.created" {
        let id = encoded(text(data, "/form/id")?);
        let path = format!("/form/{id}?message={}", encoded(NOBODY_IS_THERE));
        return Some(request("DELETE", native_id, &path, None));
    }
    let path = format!("/permission/{}/reply", encoded(text(data, "/id")?));
    let body = json!({ "decision": "reject", "message": NOBODY_IS_THERE });
    Some(request("POST", native_id, &path, Some(body)))
}

#[cfg(test)]
mod tests;
