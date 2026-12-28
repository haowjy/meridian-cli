//! A thread that a person has open in Codex's TUI, over a second connection to the TUI's server.
//!
//! An execution goes on without the connection, and the server repeats no event after it. So each connection
//! begins with `thread/resume`, whose reply holds the thread as it stands and from which on events come. Its turns
//! go through the same functions as the events, which tell every item by its ID, and so nothing twice.

use super::{CodexAdapter, Link, Sending, Session, Told, failed_with};
use crate::contract::{AdapterStep, CliAdapter, StreamLine, StreamState, text};
use crate::events::HarnessEvent;
use serde_json::{Value, json};

/// Its reply comes after the requests that `thread/resume` had repeated, and after what the lost connection
/// still brought the server.
const SETTLED: &str = "engine:settled";

/// How many turns a connection asks for: those since the last one told, and that one. The second is the most
/// that Codex gives.
const FEW_TURNS: u32 = 10;
const MOST_TURNS: u32 = 100;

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
    turns: u32,
    /// Something happened in the thread while it was being opened.
    stirred: bool,
    /// `SETTLED` was asked for, and its reply isn't here.
    pub is_unsettled: bool,
    /// Why the connection is lost.
    pub lost: Option<String>,
}

pub(crate) fn attach(thread_id: &str) -> Box<dyn CliAdapter> {
    let shared = Shared {
        thread_id: thread_id.into(),
        bound: false,
        turns: FEW_TURNS,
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
                    sending.lost = true;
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
        let page = json!({ "limit": shared.turns, "sortDirection": "desc", "itemsView": "full" });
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
        let page = &result["initialTurnsPage"];
        let Some(turns) = page["data"].as_array() else {
            return self.give_up("protocol_changed", "a thread without its turns", out);
        };
        let readable = |turn: &Value| {
            text(turn, "/id").is_some()
                && text(turn, "/status").is_some()
                && turn["items"].is_array()
        };
        if !turns.iter().all(readable) {
            let what = "a turn without its ID, status or items";
            return self.give_up("protocol_changed", what, out);
        }
        let id = |turn: &Value| text(turn, "/id").unwrap_or_default().to_owned();
        let told = match &self.told {
            Told::Unknown => None,
            Told::Nothing => page["nextCursor"].is_null().then_some(turns.len()),
            Told::UpTo(last) => turns.iter().position(|turn| id(turn) == *last),
        };
        if told.is_none()
            && !matches!(self.told, Told::Unknown)
            && !page["nextCursor"].is_null()
            && shared.turns < MOST_TURNS
        {
            shared.turns = MOST_TURNS;
            return self.subscribe(out);
        }
        shared.turns = FEW_TURNS;
        if !std::mem::replace(&mut shared.bound, true) {
            let native_id = thread_id.clone();
            out.events.push(HarnessEvent::NativeBound { native_id });
        }
        self.link = Link::Ready(thread_id);
        let current = self.execution.as_ref().map(|it| it.turn_id.clone());
        // Of what was there before us, or a history that the person took back, only what runs is told.
        let told = told.unwrap_or_else(|| {
            let runs = |turn: &Value| {
                text(turn, "/status") == Some("inProgress") || current == Some(id(turn))
            };
            turns.iter().position(|it| !runs(it)).unwrap_or(turns.len())
        });
        if let Some(last) = turns.get(told) {
            self.told = Told::UpTo(id(last));
        }
        for turn in turns[..told].iter().rev() {
            let id = id(turn);
            self.enter(&id, out);
            // One that was cut off while it began reads as interrupted, and hasn't ended.
            let ended = text(turn, "/status") != Some("inProgress") && has_ended(turn);
            for item in turn["items"].as_array().into_iter().flatten() {
                self.on_item(item, &id, ended || has_ended(item), out);
            }
            if let Link::Broken(_) = self.link {
                return;
            }
            if ended {
                self.on_turn_completed(turn, out);
            }
        }
        if let Some(gone) = self.execution.take_if(|execution| {
            let is_there = turns.iter().any(|turn| id(turn) == execution.turn_id);
            !is_there
        }) {
            let ending = failed_with("protocol_changed", "the turn is gone from its thread");
            self.end_execution(gone, ending, out);
        }
        if self.execution.as_ref().is_some_and(|it| it.interrupting) {
            self.interrupt(out);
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
        if let Some(Sending {
            id,
            turn,
            lost: true,
            ..
        }) = &mut self.sending
        {
            match &self.execution {
                // If Codex has the message, this one is to take it.
                Some(execution) => *turn = Some(execution.turn_id.clone()),
                None => {
                    let id = id.clone();
                    self.sending = None;
                    out.events.push(HarnessEvent::MessageUnknown { id });
                }
            }
        }
        true
    }
}

fn has_ended(turn_or_item: &Value) -> bool {
    let ended = ["completedAt", "completedAtMs"];
    ended.iter().any(|name| !turn_or_item[*name].is_null())
}
