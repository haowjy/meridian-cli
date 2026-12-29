//! Keeps what Meridian gives a conversation of OpenCode's apart from what the person sends there. OpenCode doesn't refuse a
//! turn beside another: what is posted into a turn that runs is read in that one.
//!
//! **It goes by requests and their answers, not by events**, which come up to 70 ms later. A turn is among the active ones by the
//! time that its prompt is answered.

use super::{Said, encoded, request, text};
use crate::contract::HttpRequest;
use serde_json::{Value, json};

/// Before the ID of each post. The adapter for headless runs takes back whatever waits under its own prefix.
pub(super) const OURS: &str = "msg_chat_";

/// Of one conversation.
#[derive(Debug, Default)]
pub struct Gate {
    /// The person's requests, whatever they do. One that waits here is among them.
    unanswered: usize,
    ours: Ours,
}

/// The offer that is on its way.
#[derive(Debug, Default)]
enum Ours {
    #[default]
    None,
    /// OpenCode is asked whether something is in the way.
    Asking(String),
    /// It was sent, and nobody knows what became of it.
    Posting(String),
}

impl Gate {
    /// A request of the person's has come. What was only being asked for isn't sent any more.
    pub fn came(&mut self) {
        self.unanswered += 1;
        self.withdraw();
    }

    /// Whether the person's requests have to wait.
    pub fn is_shut(&self) -> bool {
        matches!(self.ours, Ours::Posting(_))
    }

    pub fn answered(&mut self) {
        self.unanswered -= 1;
    }

    /// Whether OpenCode may be asked. `along`: with the one prompt that is there, which hasn't been passed on.
    pub fn ask(&mut self, offer: &str, along: bool) -> bool {
        let may = matches!(self.ours, Ours::None) && self.unanswered == usize::from(along);
        if may {
            self.ours = Ours::Asking(offer.to_owned());
        }
        may
    }

    /// Whether it goes to OpenCode, which it then has to in the same step.
    pub fn post(&mut self, offer: &str) -> bool {
        let may = matches!(&self.ours, Ours::Asking(asking) if asking == offer);
        if may {
            self.ours = Ours::Posting(offer.to_owned());
        }
        may
    }

    /// OpenCode has answered, or nobody waits for that any more, or nothing was sent.
    pub fn is_over(&mut self, offer: &str) {
        if let Ours::Asking(ours) | Ours::Posting(ours) = &self.ours
            && ours == offer
        {
            self.ours = Ours::None;
        }
    }

    /// Unless it was sent already.
    pub fn withdraw(&mut self) {
        if let Ours::Asking(_) = self.ours {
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
    HttpRequest {
        id: String::new(),
        method: "GET".into(),
        path: "/api/session/active".into(),
        body: None,
    }
}

pub fn ask_for_inbox(native_id: &str) -> HttpRequest {
    request("GET", native_id, "/inbox", None)
}

pub fn ask_for_message(native_id: &str, offer: &str) -> HttpRequest {
    let path = format!("/message/{}", encoded(&message_id(offer)));
    request("GET", native_id, &path, None)
}

/// What of Meridian's goes to OpenCode. The person sees `shown` of it, and nothing of the text.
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
    let body = json!({
        "id": message_id(gift.offer), "text": gift.text, "description": shown, "resume": !along,
    });
    request("POST", gift.native_id, "/synthetic", Some(body))
}

#[cfg(test)]
mod tests;
