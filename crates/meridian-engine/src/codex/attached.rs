//! A thread that a person has open in Codex's TUI, over a second connection to the TUI's server.
//!
//! An execution goes on without the connection, and the server repeats no event after it. So each connection
//! begins with `thread/resume`, whose reply holds the thread as it stands and from which on events come. Its turns
//! go through the same functions as the events, which tell every item by its ID, and so nothing twice. They are read back
//! to the last one told, page by page, and what happens meanwhile waits.

use super::{CodexAdapter, Execution, Link, Reply, Sending, Session, Told, failed_with};
use crate::contract::{AdapterStep, CliAdapter, StreamLine, StreamState, text, text_if_any};
use crate::events::HarnessEvent;
use serde_json::{Value, json};

/// Its reply comes after the requests that `thread/resume` had repeated, and after what the lost connection
/// still brought the server.
const SETTLED: &str = "engine:settled";

/// Those since the last turn told are mostly few. Codex reads the whole thread again for each further page, so
/// that one is as long as Codex gives.
const FIRST_PAGE: u32 = 10;
const FURTHER_PAGE: u32 = 100;
pub(super) const HISTORY: &str = "engine:history";

/// Codex's error for a thread without its first turn, which isn't saved yet.
const NOT_SAVED: &str = "no rollout found";

const LOST: Link = Link::Lost { awaited: false };

/// Requests to the TUI, which every client gets.
const FOR_THE_TUI: &str =
    "item/tool/call account/chatgptAuthTokens/refresh attestation/generate currentTime/read";

pub(super) struct Shared {
    thread_id: String,
    /// It was subscribed to once.
    bound: bool,
    history: Option<History>,
    /// Something happened in the thread while it was being opened.
    stirred: bool,
    /// `SETTLED` was asked for, and its reply isn't here.
    pub is_unsettled: bool,
    /// Why the connection is lost.
    pub lost: Option<String>,
}

/// The thread's turns while they are read, newest first.
struct History {
    turns: Vec<Value>,
    /// What Codex said since the first page.
    held: Vec<Value>,
}

pub(crate) fn attach(thread_id: &str) -> Box<dyn CliAdapter> {
    let shared = Shared {
        thread_id: thread_id.into(),
        bound: false,
        history: None,
        stirred: false,
        is_unsettled: false,
        lost: None,
    };
    Box::new(CodexAdapter::new(Session::Shared(shared), LOST, None))
}

/// The first answer to a request wins, so one that isn't ours is left alone.
pub(super) fn leave_to_the_tui(method: &str, line: &Value, out: &mut AdapterStep) {
    out.report_unless(FOR_THE_TUI, method, line);
}

impl CodexAdapter {
    pub(super) fn on_connection(&mut self, line: &Value, out: &mut AdapterStep) {
        let Session::Shared(shared) = &mut self.session else {
            return out.report("untyped", line);
        };
        let Ok(StreamLine { stream, detail }) = serde_json::from_value(line.clone()) else {
            return out.report("untyped", line);
        };
        match stream {
            StreamState::Open => {
                shared.lost = None;
                self.initialize(out);
            }
            StreamState::Lost => {
                shared.lost = Some(detail.unwrap_or_default());
                shared.stirred = false;
                shared.is_unsettled = false;
                self.link = LOST;
                if let Some(sending) = &mut self.sending {
                    sending.reply = Reply::Lost;
                }
                for permission in self.permissions.values_mut() {
                    permission.repeated = false;
                }
            }
        }
    }

    pub(super) fn subscribe(&mut self, out: &mut AdapterStep) {
        let Session::Shared(shared) = &self.session else {
            return;
        };
        // Any setting beside these would stay on the person's thread where nobody is subscribed to it.
        let page = json!({ "limit": FIRST_PAGE, "sortDirection": "desc", "itemsView": "full" });
        let params = json!({
            "threadId": shared.thread_id,
            "excludeTurns": true,
            "initialTurnsPage": page,
        });
        self.link = Link::Opening;
        self.call(super::THREAD, "thread/resume", params, out);
    }

    /// Also before the thread is open.
    pub(super) fn on_status(&mut self, params: &Value, out: &mut AdapterStep) {
        if let Session::Shared(shared) = &self.session
            && text(params, "/threadId") == Some(&shared.thread_id)
        {
            self.on_stir(out);
        }
    }

    /// The thread may be saved by now.
    pub(super) fn on_stir(&mut self, out: &mut AdapterStep) {
        match (&self.link, &mut self.session) {
            (Link::Unsaved(_), _) => self.subscribe(out),
            (Link::Opening, Session::Shared(shared)) => shared.stirred = true,
            _ => {}
        }
    }

    pub(super) fn on_subscribed(
        &mut self,
        result: &Value,
        error: Option<&str>,
        out: &mut AdapterStep,
    ) {
        let Session::Shared(shared) = &mut self.session else {
            return;
        };
        let stirred = std::mem::take(&mut shared.stirred);
        let thread_id = shared.thread_id.clone();
        if let Some(error) = error {
            if !error.starts_with(NOT_SAVED) {
                return self.give_up("resume_failed", error, out);
            }
            self.told = Told::Nothing;
            self.link = Link::Unsaved(thread_id);
            if stirred {
                return self.subscribe(out);
            }
            return self.ask_what_is_settled(out);
        }
        if text(result, "/thread/id") != Some(&thread_id) {
            return self.give_up("resume_failed", "it opened another session", out);
        }
        if !std::mem::replace(&mut shared.bound, true) {
            let native_id = thread_id;
            out.events.push(HarnessEvent::NativeBound { native_id });
        }
        shared.history = Some(History {
            turns: Vec::new(),
            held: Vec::new(),
        });
        self.on_history(&result["initialTurnsPage"], None, out);
    }

    /// While the thread's turns are read, whatever else it says is of later.
    pub(super) fn hold(&mut self, line: &Value) -> bool {
        match &mut self.session {
            Session::Shared(Shared {
                history: Some(history),
                ..
            }) => history.held.push(line.clone()),
            _ => return false,
        }
        true
    }

    pub(super) fn on_history(&mut self, page: &Value, error: Option<&str>, out: &mut AdapterStep) {
        let Session::Shared(shared) = &mut self.session else {
            return;
        };
        let Some(mut history) = shared.history.take() else {
            return;
        };
        let more = page["data"].as_array().filter(|_| error.is_none());
        if more.is_none() && error.is_none() {
            return self.give_up("protocol_changed", "a thread without its turns", out);
        }
        let readable = |turn: &Value| {
            text(turn, "/id").is_some()
                && text(turn, "/status").is_some()
                && turn["items"].is_array()
        };
        if !more.into_iter().flatten().all(readable) {
            let what = "a turn without its ID, status or items";
            return self.give_up("protocol_changed", what, out);
        }
        let Ok(next) = text_if_any(page, "nextCursor") else {
            return self.give_up("protocol_changed", "an unreadable nextCursor", out);
        };
        history.turns.extend(more.into_iter().flatten().cloned());

        let turns = &history.turns;
        let place = |id: &str| turns.iter().position(|turn| id_of(turn) == id);
        // One that was cut off while it began, with an earlier server, reads so for good.
        let begins = turns.first().filter(|it| !runs(it) && !has_ended(it));
        let is_over = |it: &Value| !runs(it) && begins.is_none_or(|begins| begins != it);
        let what_goes_on = || turns.iter().position(is_over).unwrap_or(turns.len());
        let current = self.execution.as_ref().map(|it| it.turn_id.as_str());
        let is_whole = next.is_none() && error.is_none();
        // The newest that aren't told, or not to their end.
        let untold = match (current.and_then(place), &self.told) {
            (Some(current), _) => Some(current + 1),
            // Of what was there before us, only what runs is told.
            (None, Told::Unknown) => Some(what_goes_on()),
            (None, Told::Nothing) => is_whole.then_some(turns.len()),
            (None, Told::UpTo(last)) => place(last),
        };
        if let (None, Some(cursor)) = (untold, next) {
            let params = json!({
                "threadId": shared.thread_id,
                "cursor": cursor,
                "limit": FURTHER_PAGE,
                "sortDirection": "desc",
                "itemsView": "full",
            });
            shared.history = Some(history);
            return self.call(HISTORY, "thread/turns/list", params, out);
        }
        let untold = untold.unwrap_or_else(|| {
            // The person took turns back. What is left was told, or nobody knows.
            out.report("missing turns", &json!({ "error": error }));
            what_goes_on()
        });
        self.link = Link::Ready(shared.thread_id.clone());
        self.catch_up(&history, untold, is_whole, out);
    }

    /// Settle the turn that is known, and then tell the later ones, oldest first.
    fn catch_up(
        &mut self,
        history: &History,
        untold: usize,
        is_whole: bool,
        out: &mut AdapterStep,
    ) {
        let turns = &history.turns;
        let is_there = |it: &Execution| turns.iter().any(|turn| id_of(turn) == it.turn_id);
        if !self.execution.as_ref().is_none_or(is_there) {
            let ending = failed_with("protocol_changed", "the turn is gone from its thread");
            self.end_execution(ending, out);
        }
        if let Some(last) = turns.get(untold) {
            self.told = Told::UpTo(id_of(last).into());
        } else if is_whole {
            self.told = Told::Nothing;
        }
        for turn in turns[..untold].iter().rev() {
            let (id, ended) = (id_of(turn), has_ended(turn));
            let is_known = self.execution.as_ref().is_some_and(|it| it.turn_id == id);
            if !(ended || runs(turn) || is_known) {
                continue;
            }
            self.enter(id, out);
            for item in turn["items"].as_array().into_iter().flatten() {
                self.on_item(item, id, ended || has_ended(item), out);
            }
            if let Link::Broken(_) = self.link {
                return;
            }
            if ended {
                self.on_turn_completed(turn, out);
            }
        }
        if let Some(sending) = &mut self.sending
            && !matches!(sending.reply, Reply::Awaited)
        {
            let goes_on = |it: &&Value| !has_ended(it);
            // If Codex has the message, what runs or begins is to take it.
            let newest = turns.first().filter(goes_on).map(id_of);
            sending.turn = sending.turn.take().or(newest.map(str::to_owned));
            let mut going_on = turns.iter().filter(goes_on).map(id_of);
            let turn = sending.turn.as_deref();
            if turn.is_some_and(|turn| going_on.all(|id| id != turn)) {
                self.sent_unknown(out);
            }
        }
        for line in &history.held {
            self.on_line(line, out);
            if let Link::Broken(_) = self.link {
                return;
            }
        }
        self.ask_what_is_settled(out);
    }

    fn ask_what_is_settled(&mut self, out: &mut AdapterStep) {
        let Session::Shared(shared) = &mut self.session else {
            return;
        };
        shared.is_unsettled = true;
        let params = json!({ "threadId": shared.thread_id });
        self.call(SETTLED, "thread/read", params, out);
    }

    /// Any other reply is about a message.
    pub(super) fn on_settled(&mut self, request: &str, out: &mut AdapterStep) -> bool {
        let Session::Shared(shared) = &mut self.session else {
            return false;
        };
        if request != SETTLED {
            return false;
        }
        shared.is_unsettled = false;
        self.withdraw(|_, permission| !permission.repeated, out);
        // A thread that isn't saved yet can't be read, and the message may be in its first turn.
        if let Link::Ready(_) = self.link
            && let Some(Sending {
                turn: None,
                reply: Reply::Lost,
                ..
            }) = self.sending
        {
            self.sent_unknown(out);
        }
        true
    }
}

fn id_of(turn: &Value) -> &str {
    text(turn, "/id").unwrap_or_default()
}

fn runs(turn: &Value) -> bool {
    text(turn, "/status") == Some("inProgress")
}

fn has_ended(turn_or_item: &Value) -> bool {
    let ended = ["completedAt", "completedAtMs"];
    ended.iter().any(|name| !turn_or_item[*name].is_null())
}
