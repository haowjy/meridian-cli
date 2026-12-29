//! Keeps what Meridian gives a conversation of OpenCode's apart from what the person sends there. OpenCode doesn't refuse a
//! turn beside another: what is posted into a turn that runs is read in that one.
//!
//! **It goes by requests and their answers, not by events**, which come up to 70 ms later. A turn is among the active ones by the
//! time that its prompt is answered.

use super::{Said, ask_server, encoded, request, text};
use crate::contract::HttpRequest;
use serde_json::{Value, json};

/// Before the ID of each post. The adapter for headless runs takes back whatever waits under its own prefix.
pub(super) const OURS: &str = "msg_chat_";

/// Of one conversation.
///
/// **What the person sends passes in the order in which it came**, and only what was kept here keeps others here. A request goes on
/// at once, whatever has no answer yet, unless something was still here as it came. That goes first, and if it begins a turn it is
/// answered first, or this one has waited for long enough. **Any later one ends the hold of a prompt**, so an Esc finds the turn that it is to stop.
#[derive(Debug, Clone, Default)]
pub struct Gate {
    /// Those without an answer, whatever they do, as they came.
    theirs: Vec<Theirs>,
    last: u64,
    ours: Ours,
}

/// A request of the person's.
#[derive(Debug, Clone)]
struct Theirs {
    number: u64,
    stage: Stage,
    begins_a_turn: bool,
    /// Those that were still here as it came.
    after: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Not with OpenCode yet.
    Here,
    /// A prompt that waits here for something to go along with it.
    Held,
    Sent,
    /// Sent long ago, as a shell command is answered only at its end. The chat says so.
    Open,
}

/// The offer that is on its way. `along`: the held prompt that it goes along with. Without one it starts a turn.
#[derive(Debug, Clone, Default)]
enum Ours {
    #[default]
    None,
    /// OpenCode is asked whether something is in the way.
    Asking { offer: String, along: Option<u64> },
    /// It was sent, and nobody knows what became of it.
    Posting { offer: String, along: Option<u64> },
}

impl Gate {
    /// A request of the person's has come, and is here whole. What was only being asked for isn't sent any more. Returns its
    /// number.
    pub fn came(&mut self, begins_a_turn: bool) -> u64 {
        self.let_go(self.last);
        if let Ours::Asking { .. } = self.ours {
            self.ours = Ours::None;
        }
        let here = self.theirs.iter().filter(|it| it.stage == Stage::Here);
        let after = here.map(|it| it.number).collect();
        self.last += 1;
        self.theirs.push(Theirs {
            number: self.last,
            stage: Stage::Here,
            begins_a_turn,
            after,
        });
        self.last
    }

    /// Whether it is this one's turn. `is_late`: it waits for no answer any more, only for what goes first to be on its way.
    pub fn may_pass(&self, number: u64, is_late: bool) -> bool {
        let mut after = self.find(number).into_iter().flat_map(|it| &it.after);
        let is_past = |it: &Theirs| match it.stage {
            Stage::Sent | Stage::Open => is_late || !it.begins_a_turn,
            Stage::Here | Stage::Held => false,
        };
        !self.is_shut() && after.all(|it| self.find(*it).is_none_or(is_past))
    }

    fn find(&self, number: u64) -> Option<&Theirs> {
        self.theirs.iter().find(|it| it.number == number)
    }

    /// Whether the person's requests have to wait for one of ours, as that may begin a turn.
    pub fn is_shut(&self) -> bool {
        matches!(self.ours, Ours::Posting { along: None, .. })
    }

    /// It is this one's turn, and it is a prompt. Only the last can be held.
    pub fn hold(&mut self, number: u64) {
        if self.last == number {
            self.set(number, Stage::Held);
        }
    }

    pub fn is_held(&self, number: u64) -> bool {
        self.find(number).is_some_and(|it| it.stage == Stage::Held)
    }

    /// It goes on, with what was sent to go along or without.
    pub fn let_go(&mut self, number: u64) {
        if self.is_held(number) {
            self.set(number, Stage::Here);
        }
        self.withdraw(number);
    }

    pub fn sent(&mut self, number: u64) {
        self.set(number, Stage::Sent);
    }

    pub fn leave_open(&mut self, number: u64) {
        self.set(number, Stage::Open);
    }

    fn set(&mut self, number: u64, stage: Stage) {
        if let Some(it) = self.theirs.iter_mut().find(|it| it.number == number) {
            it.stage = stage;
        }
    }

    /// Or the TUI doesn't wait for it any more.
    pub fn answered(&mut self, number: u64) {
        self.theirs.retain(|it| it.number != number);
        self.withdraw(number);
    }

    pub fn has_open(&self) -> bool {
        self.theirs.iter().any(|it| it.stage == Stage::Open)
    }

    /// Whether OpenCode may be asked. `along`: the prompt that it is to go along with.
    pub fn ask(&mut self, offer: &str, along: Option<u64>) -> bool {
        let may = matches!(self.ours, Ours::None)
            && match along {
                Some(prompt) => self.is_held(prompt),
                None => self.theirs.is_empty(),
            };
        if may {
            let offer = offer.to_owned();
            self.ours = Ours::Asking { offer, along };
        }
        may
    }

    /// Whether it goes to OpenCode, which it then has to in the same step.
    pub fn post(&mut self, offer: &str) -> bool {
        match &self.ours {
            Ours::Asking { offer: ours, along } if ours == offer => {
                let (offer, along) = (offer.to_owned(), *along);
                self.ours = Ours::Posting { offer, along };
                true
            }
            _ => false,
        }
    }

    /// OpenCode has answered, or nobody waits for that any more, or nothing was sent.
    pub fn is_over(&mut self, offer: &str) {
        if let Ours::Asking { offer: ours, .. } | Ours::Posting { offer: ours, .. } = &self.ours
            && ours == offer
        {
            self.ours = Ours::None;
        }
    }

    /// What was to go along with this one, unless it was sent already.
    fn withdraw(&mut self, prompt: u64) {
        if let Ours::Asking { along, .. } = self.ours
            && along == Some(prompt)
        {
            self.ours = Ours::None;
        }
    }
}

/// How things stand in a conversation that something is to be given to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Room {
    Free,
    /// A turn runs.
    Busy,
    /// Only the person can clear what is in the way, by their next prompt.
    Waits,
    /// This OpenCode says it otherwise.
    Unreadable,
}

impl Room {
    /// By what OpenCode says to [`ask_for_active`]. That is all that something along with a prompt has to know.
    pub fn by_active(native_id: &str, active: Said) -> Self {
        match active {
            Said::Done(Value::Object(active)) if active.contains_key(native_id) => Self::Busy,
            Said::Done(Value::Object(_)) => Self::Free,
            _ => Self::Unreadable,
        }
    }

    /// By what it says to [`ask_for_inbox`] and to [`super::ask_for_session`], for a turn of its own.
    pub fn and_by(self, inbox: Said, session: Said) -> Self {
        let (Self::Free, Said::Done(Value::Array(inbox)), Said::Done(session)) =
            (self, inbox, session)
        else {
            return match self {
                Self::Free => Self::Unreadable,
                _ => self,
            };
        };
        let Some(time) = session.get("time").filter(|it| it.is_object()) else {
            return Self::Unreadable;
        };
        // What is selected in the editor waits there for the prompt that goes with it.
        let is_foreign = |it: &Value| !text(it, "/id").is_some_and(|id| id.starts_with(OURS));
        // An undo that is still open: OpenCode would run ours as soon as that is taken back.
        let is_undone = session.get("revert").is_some_and(|it| !it.is_null());
        // Another server runs it, or ended in it.
        let is_elsewhere = time["busy"].as_f64() > time["idle"].as_f64();
        match inbox.iter().any(is_foreign) || is_undone || is_elsewhere {
            true => Self::Waits,
            false => Self::Free,
        }
    }
}

/// What a post came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Posted {
    Arrived,
    Refused,
    /// OpenCode may have it all the same, and may still be about to begin a turn with it.
    Unclear,
}

/// `answer`: none if there wasn't one in time. OpenCode saves what it is given before it answers.
pub fn posted(offer: &str, answer: Option<(u16, &Value)>) -> Posted {
    match answer {
        Some((200, body)) if text(body, "/data/id") == Some(&message_id(offer)) => Posted::Arrived,
        Some((status @ 400..=499, _)) if status != 408 => Posted::Refused,
        _ => Posted::Unclear,
    }
}

/// Whether OpenCode has the offer, by its inbox and then by [`ask_for_message`], as it moves from the one to the other. If not,
/// that proves nothing: an undo deletes what the model has read.
pub fn is_there(offer: &str, inbox: Said, message: Said) -> bool {
    let id = message_id(offer);
    let is_it = |it: &Value| text(it, "/id") == Some(&id);
    matches!(inbox, Said::Done(Value::Array(inbox)) if inbox.iter().any(is_it))
        || matches!(message, Said::Done(message) if is_it(message))
}

fn message_id(offer: &str) -> String {
    format!("{OURS}{offer}")
}

pub fn ask_for_active() -> HttpRequest {
    ask_server("/api/session/active")
}

pub fn ask_for_inbox(native_id: &str) -> HttpRequest {
    request("GET", native_id, "/inbox", None)
}

pub fn ask_for_message(native_id: &str, offer: &str) -> HttpRequest {
    let path = format!("/message/{}", encoded(&message_id(offer)));
    request("GET", native_id, &path, None)
}

/// What of Meridian's goes to OpenCode. The person sees `shown` of it, which is Markdown, and nothing of the text.
#[derive(Debug, Clone, Copy)]
pub struct Gift<'a> {
    pub offer: &'a str,
    pub native_id: &'a str,
    pub text: &'a str,
    pub shown: Option<&'a str>,
}

/// `along`: it starts no turn, and is read with the prompt that follows it.
pub fn give(gift: Gift, along: bool) -> HttpRequest {
    let shown = gift.shown.unwrap_or("Something for this conversation");
    // OpenCode shows it as it is.
    let shown = shown.replace("**", "");
    let body = json!({
        "id": message_id(gift.offer), "text": gift.text, "description": shown, "resume": !along,
    });
    request("POST", gift.native_id, "/synthetic", Some(body))
}

#[cfg(test)]
mod tests;
