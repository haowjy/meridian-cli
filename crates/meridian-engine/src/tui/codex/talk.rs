//! What goes on in the conversations of a person's Codex, by what its TUI and its server say to each other: which is on the
//! screen, whose turn runs, whether the person has stopped it, who answers an approval, and what became of what Meridian gave.
//!
//! **There is one for each server, and it outlives a connection of the TUI's.** Only the end of the server proves that nothing
//! more is written.
//!
//! **Only a prompt that was first sent after the last boundary brings the person back** to the conversation on the screen
//! ([`Talk::draw_boundary`]). An older one still says whose turn it is in, and that what went along with it was seen.
//!
//! **A turn is ours from our request's answer on, until the person joins it** with a prompt that Codex has taken in. Who answers a
//! request is settled when it comes, by whose the turn is then. What a connection didn't carry any more is asked of Codex when
//! the next one opens the conversation again, and requests wait for that answer.

use super::offer::{self, Look, Seen, Watch};
use super::{Approval, Asked, FromTui, Instead, Telling};
use crate::ExitOutcome;
use crate::contract::text;
use crate::events::HarnessEvent;
use crate::tui::Fate;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// What Codex asks to approve in a turn that a report or a message has started is declined, as nobody may be there. Were the TUI
/// asked, the turn would wait for a person, and a key that was meant for their draft could approve it.
const DECLINES_IN_OUR_TURN: bool = true;

/// Codex tells its agent that the user has rejected what was declined.
const NOBODY_IS_THERE: &str = "[Meridian] In this turn nobody is there to approve anything. What needs approval is declined by \
    Meridian, not by the person. To start spawns, read reports or send messages, use the `meridian` tool, which needs no \
    approval. Say what you could not do.";

/// After it refused a turn of ours, how long one that was the reason may take to be heard of.
const REASON_LIMIT_MS: u64 = 1_000;

/// Our requests' IDs. The TUI's are numbers, or begin with its own name.
const OURS: &str = "meridian:";
const WHOSE: &str = "meridian-whose:";

/// What came of a message, for the chat's client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// This conversation came on the screen, perhaps again.
    Shown {
        native_id: String,
    },
    /// A turn runs in it.
    Began,
    /// Codex has taken in a prompt of the person's.
    Wrote,
    Ended {
        native_id: String,
        /// Neither stopped nor failed, and the person refused nothing in it.
        is_by_itself: bool,
        context_tokens: Option<u64>,
    },
    /// Only the person goes on, and no turn runs whose end would say so.
    Waits,
    /// The files may have something new ([`Talk::to_look`]).
    Look,
    Settled {
        offer: String,
        fate: Fate,
    },
    /// This Codex starts no turn for us.
    StartsNoTurn,
    /// Nothing more may go along with a prompt.
    TakesNothing,
    /// A message of ours for the server, on this connection.
    ToServer(String),
    /// One of the server's for the TUI, which had to wait.
    ToTui(String),
}

/// A prompt of the person's in the conversation on the screen.
#[derive(Debug)]
pub struct Prompt {
    request: Value,
    pub native_id: String,
}

/// What of Meridian's goes to Codex.
#[derive(Debug, Clone)]
pub struct Gift<'a> {
    pub offer: &'a str,
    pub native_id: &'a str,
    pub text: &'a str,
    /// For the person, in Markdown.
    pub shown: Option<&'a str>,
}

#[derive(Debug, Default)]
pub struct Talk {
    shown: Option<String>,
    threads: BTreeMap<String, Thread>,
    /// By the turns that run, the first in the chain of work that led to each.
    roots: BTreeMap<String, String>,
    /// The first turns of ours that no prompt of the person's has joined.
    ours: BTreeSet<String>,
    /// The person's prompts, each by when it was first sent. The TUI sends one again by itself.
    prompts: BTreeMap<String, u64>,
    clock: u64,
    /// When the person last stopped something, a turn on the screen didn't end well, or a conversation came there.
    boundary: u64,
    /// Codex has taken in a prompt from after that.
    is_back: bool,
    whose: Option<Whose>,
    /// The prompts on this connection that aren't answered.
    unanswered: BTreeMap<String, Unanswered>,
    /// The requests that the TUI was asked to answer, and those that were declined for it.
    asked: BTreeMap<String, (Approval, bool)>,
    sent: BTreeMap<String, Sent>,
    /// A start of ours that Codex refused though no turn was known of, and when that is held against it.
    unexplained: Option<u64>,
    news: Vec<News>,
}

/// Codex is asked what the last turn has, as whoever joined it may have done so while no TUI was connected.
#[derive(Debug)]
struct Whose {
    id: String,
    native_id: String,
    /// What the server asks meanwhile.
    held: Vec<(Value, String)>,
}

#[derive(Debug, Default)]
struct Thread {
    /// The TUI has opened it.
    is_open: bool,
    /// As the journal has it.
    is_active: bool,
    path: Option<PathBuf>,
    /// How long a part of an offer may be there.
    longest_part: Option<usize>,
    /// How much of its file has been read.
    read: u64,
    running: BTreeSet<String>,
    last_root: Option<String>,
    context_tokens: Option<u64>,
}

#[derive(Debug)]
struct Unanswered {
    native_id: String,
    at: u64,
    /// As the TUI sent it, if anything of ours went along.
    alone: Option<(Value, String)>,
}

/// An offer that Codex was sent, and of which nobody knows yet what became.
#[derive(Debug)]
struct Sent {
    native_id: String,
    /// It went along with this prompt.
    prompt: Option<String>,
    within: Within,
    /// Codex has shown it, or the prompt that it went along with.
    was_seen: bool,
    /// Absent while somebody looks.
    watch: Option<Watch>,
}

/// The turn to which it belongs if Codex has taken it in.
#[derive(Debug)]
enum Within {
    /// It hasn't answered, and may act on it at any time.
    Unanswered,
    /// It answered at this time with an error that doesn't say whether it has.
    Unnamed(u64),
    /// Codex has since named this turn for a later request. It takes them in one after the other.
    Before(String),
    This(String),
}

impl Within {
    fn last_turn(&self) -> Option<&String> {
        match self {
            Self::Before(turn) | Self::This(turn) => Some(turn),
            Self::Unanswered | Self::Unnamed(_) => None,
        }
    }
}

impl Talk {
    pub fn news(&mut self) -> Vec<News> {
        std::mem::take(&mut self.news)
    }

    /// This thread is open, and the answer that says so on its way to the TUI.
    pub(super) fn open(
        &mut self,
        native_id: &str,
        opened: &Value,
        how: Asked,
    ) -> Vec<HarnessEvent> {
        let Asked {
            is_shown,
            telling,
            longest_part,
        } = how;
        let was_shown = self.is_shown(native_id);
        let thread = self.threads.entry(native_id.to_owned()).or_default();
        let is_new = !std::mem::replace(&mut thread.is_open, true);
        thread.path = text(opened, "/path").map(PathBuf::from);
        thread.longest_part = longest_part;
        if is_shown {
            self.show(native_id, opened);
        }
        let native_id = native_id.to_owned();
        let Telling { name, told_by, .. } = telling;
        let held = name.map(|name| HarnessEvent::InstructionsHeld {
            native_id: native_id.clone(),
            name: Some(name),
            told_by: told_by.clone(),
        });
        let mut events = Vec::new();
        if is_shown && !was_shown {
            let native_id = native_id.clone();
            events.push(HarnessEvent::ConversationShown { native_id, told_by });
        } else if is_new {
            let native_id = native_id.clone();
            events.push(HarnessEvent::ConversationHeld { native_id, told_by });
        }
        events.extend(held);
        // While the TUI wasn't connected nobody was told how its executions went.
        if let Some(status) = text(opened, "/status/type") {
            events.extend(self.set_active(&native_id, status == "active"));
        }
        events
    }

    fn show(&mut self, native_id: &str, opened: &Value) {
        self.cant_tell();
        self.draw_boundary();
        self.shown = Some(native_id.to_owned());
        let thread = self.threads.entry(native_id.to_owned()).or_default();
        if thread.longest_part.is_none() {
            self.news.push(News::TakesNothing);
        }
        let shown = native_id.to_owned();
        self.news.push(News::Shown { native_id: shown });
        // Turns may have ended, begun and been joined while the TUI wasn't connected.
        let known = std::mem::take(&mut thread.running);
        let known = known.iter().chain(&thread.last_root);
        let roots = known.map(|it| self.roots.get(it).unwrap_or(it));
        let was_ours = roots.filter(|it| self.ours.remove(*it)).count() > 0;
        if !was_ours && text(opened, "/status/type") != Some("active") {
            return;
        }
        self.clock += 1;
        let id = format!("{WHOSE}{}", self.clock);
        let params = json!({
            "threadId": native_id, "limit": 1, "sortDirection": "desc", "itemsView": "full",
        });
        let question = json!({ "id": id, "method": "thread/turns/list", "params": params });
        self.news.push(News::ToServer(question.to_string()));
        self.whose = Some(Whose {
            id,
            native_id: native_id.to_owned(),
            held: Vec::new(),
        });
    }

    /// What Codex says to that.
    fn on_last_turn(&mut self, id: &str, answer: &Value) {
        let Some(whose) = self.whose.take_if(|it| it.id == id) else {
            return;
        };
        let turn = &answer["result"]["data"][0];
        if let Some(id) = text(turn, "/id")
            && turn["itemsView"] == "full"
        {
            let root = text(turn, "/rootTurnId").unwrap_or(id).to_owned();
            let thread = self.threads.entry(whose.native_id.clone()).or_default();
            thread.last_root = Some(root.clone());
            if turn["status"] == "inProgress" {
                thread.running.insert(id.to_owned());
                self.roots.insert(id.to_owned(), root.clone());
            }
            for item in turn["items"].as_array().into_iter().flatten() {
                self.on_item(item, Some(&root));
            }
        }
        self.whose = Some(whose);
        self.cant_tell();
    }

    /// Whatever isn't known by now to be ours is the person's to answer.
    fn cant_tell(&mut self) {
        let held = self.whose.take().map(|it| it.held);
        for (id, message) in held.into_iter().flatten() {
            let request = serde_json::from_str::<Value>(&message).unwrap_or_default();
            let method = text(&request, "/method").unwrap_or_default();
            let answer = self.on_request(&id, method, &message);
            self.news.push(match answer {
                Some(Instead::ToServer(answer)) => News::ToServer(answer),
                _ => News::ToTui(message),
            });
        }
    }

    /// What the person sent until now no longer brings them back.
    fn draw_boundary(&mut self) {
        self.clock += 1;
        self.boundary = self.clock;
        self.is_back = false;
    }

    /// None for a subagent's or a side chat's.
    fn set_active(&mut self, native_id: &str, active: bool) -> Option<HarnessEvent> {
        let thread = self.threads.get_mut(native_id).filter(|it| it.is_open)?;
        let is_new = std::mem::replace(&mut thread.is_active, active) != active;
        let native_id = native_id.to_owned();
        is_new.then_some(HarnessEvent::ConversationActive { native_id, active })
    }

    /// The TUI's connection is gone. What it was to be answered isn't answered any more.
    pub fn disconnected(&mut self) {
        self.unanswered.clear();
        // The server asks again.
        self.whose = None;
    }

    fn is_shown(&self, native_id: &str) -> bool {
        self.shown.as_deref() == Some(native_id)
    }

    fn runs(&self) -> bool {
        let shown = self.shown.as_ref().and_then(|it| self.threads.get(it));
        shown.is_some_and(|it| !it.running.is_empty())
    }

    /// A request of the TUI's, or an answer of its to one of the server's.
    pub(super) fn on_tui(&mut self, id: &Value, method: Option<&str>, message: &str) -> FromTui {
        let parse = || serde_json::from_str::<Value>(message).unwrap_or_default();
        match method {
            Some("turn/start" | "turn/steer") => {
                let request = parse();
                let native_id = text(&request, "/params/threadId").unwrap_or_default();
                let has_input = |it: &Vec<Value>| !it.is_empty();
                let is_prompt = request["params"]["input"].as_array().is_some_and(has_input);
                if !is_prompt || !self.is_shown(native_id) {
                    return FromTui::Pass;
                }
                let native_id = native_id.to_owned();
                self.clock += 1;
                if let Some(prompt) = text(&request, "/params/clientUserMessageId") {
                    self.prompts.entry(prompt.to_owned()).or_insert(self.clock);
                }
                FromTui::Hold(Prompt { request, native_id })
            }
            Some("turn/interrupt") => {
                if text(&parse(), "/params/threadId").is_some_and(|it| self.is_shown(it)) {
                    self.stop();
                }
                FromTui::Pass
            }
            None => {
                if let Some((approval, false)) = self.asked.get(&id.to_string())
                    && approval.is_no(&parse())
                {
                    self.stop();
                }
                FromTui::Pass
            }
            _ => FromTui::Pass,
        }
    }

    fn stop(&mut self) {
        self.draw_boundary();
        if !self.runs() && self.unanswered.is_empty() {
            self.news.push(News::Waits);
        }
    }

    /// The prompt as it goes to the server, with this if there is any.
    pub fn let_go(&mut self, prompt: Prompt, given: Option<Gift<'_>>) -> String {
        let Prompt {
            mut request,
            native_id,
        } = prompt;
        let mut alone = None;
        let longest = self.longest_part(&native_id);
        if let (Some(given), None) = (&given, longest) {
            self.news.push(News::Settled {
                offer: given.offer.to_owned(),
                fate: Fate::NotArrived,
            });
        }
        if let (Some(given), Some(longest)) = (given, longest) {
            alone = Some((request.clone(), given.offer.to_owned()));
            let entries = offer::entries(given.offer, given.text, longest);
            match request["params"]["additionalContext"].as_object_mut() {
                Some(theirs) => theirs.extend(entries),
                None => request["params"]["additionalContext"] = Value::Object(entries),
            }
            let prompt = text(&request, "/params/clientUserMessageId").unwrap_or_default();
            self.send(&given, Some(prompt.to_owned()));
        }
        let id = request["id"].to_string();
        self.clock += 1;
        let at = self.clock;
        let asked = Unanswered {
            native_id,
            at,
            alone,
        };
        self.unanswered.insert(id, asked);
        request.to_string()
    }

    /// The request that starts a turn with this, or none if it can't be now. Then Codex was sent nothing.
    pub fn start(&mut self, given: Gift<'_>, now_iso: &str) -> Option<String> {
        let longest = self.longest_part(given.native_id)?;
        let may_start = self.is_shown(given.native_id)
            && !self.runs()
            && self.is_back
            && self.unanswered.is_empty();
        if !may_start {
            return None;
        }
        let text = format!("{}\n\n{NOBODY_IS_THERE}", given.text);
        let text = match DECLINES_IN_OUR_TURN {
            true => text.as_str(),
            false => given.text,
        };
        let mut entries = offer::entries(given.offer, text, longest);
        let shown = given.shown.unwrap_or("Something for this conversation.");
        entries.extend([offer::line_for_person(given.offer, shown, now_iso)]);
        self.send(&given, None);
        let params =
            json!({ "threadId": given.native_id, "input": [], "additionalContext": entries });
        let id = format!("{OURS}{}", given.offer);
        Some(json!({ "id": id, "method": "turn/start", "params": params }).to_string())
    }

    fn longest_part(&self, native_id: &str) -> Option<usize> {
        let thread = self.threads.get(native_id)?;
        thread.path.as_ref().and(thread.longest_part)
    }

    fn send(&mut self, given: &Gift<'_>, prompt: Option<String>) {
        let thread = self.threads.entry(given.native_id.to_owned()).or_default();
        let path = thread.path.clone().unwrap_or_default();
        let watch = Watch::new(given.offer.to_owned(), path, thread.read);
        let sent = Sent {
            native_id: given.native_id.to_owned(),
            prompt,
            within: Within::Unanswered,
            was_seen: false,
            watch: Some(watch),
        };
        self.sent.insert(given.offer.to_owned(), sent);
    }

    /// A message to the TUI that has it show these lines in the conversation on the screen, as it does with [`Gift::shown`].
    /// They are in no thread's file, so a resume doesn't show them again, and the model never reads them. A warning would only
    /// be counted, below the prompt.
    pub fn notice(&self, lines: &[String], now_ms: u64, now_iso: &str) -> Option<String> {
        let lines: Vec<_> = lines.iter().map(|it| offer::escaped(it)).collect();
        let item = json!({
            "type": "functionCallOutput",
            "id": format!("{OURS}{now_iso}"),
            "namespace": "agent",
            "name": offer::SHOWN,
            "kind": "automation",
            "output": offer::envelope("note", &lines.join("\n\n"), now_iso),
        });
        let thread = self.shown.as_ref()?;
        let params = json!({
            "threadId": thread, "turnId": "meridian", "item": item, "completedAtMs": now_ms,
        });
        Some(json!({ "method": "item/completed", "params": params }).to_string())
    }

    /// Whether the TUI has opened it.
    pub fn is_open(&self, native_id: &str) -> bool {
        self.threads.get(native_id).is_some_and(|it| it.is_open)
    }

    /// For an offer that another process was given to a conversation that is open here.
    pub fn look_for(&self, offer: &str, native_id: &str) -> Option<Look> {
        let path = self.threads.get(native_id)?.path.clone()?;
        let watch = Watch::new(offer.to_owned(), path, 0);
        Some(Look::new(watch, None))
    }

    /// Where to look now, a last time once the server has ended. What was seen has to come back with [`Talk::looked`].
    pub fn to_look(&mut self, ended: Option<&ExitOutcome>) -> Vec<Look> {
        let sent = self.sent.values_mut();
        let watches = sent.filter_map(|it| it.watch.take());
        watches.map(|it| Look::new(it, ended)).collect()
    }

    pub fn waits_for_files(&self) -> bool {
        !self.sent.is_empty()
    }

    pub fn looked(&mut self, seen: Seen) {
        let offer = seen.watch.offer().to_owned();
        let Some(sent) = self.sent.get_mut(&offer) else {
            return;
        };
        if let Some(thread) = self.threads.get_mut(&sent.native_id) {
            let (path, at) = seen.watch.place();
            if thread.path.as_ref() == Some(path) {
                thread.read = at;
            }
        }
        if seen.is_whole() {
            return self.settle(offer, Fate::Arrived);
        }
        let last_turn = sent.within.last_turn();
        let has_turn_ended = last_turn.is_some_and(|it| seen.watch.has_end_of(it));
        let is_absent = match has_turn_ended {
            true => seen.watch.has_none(),
            false if seen.is_last => seen.has_none_for_good(),
            false => {
                sent.watch = Some(seen.watch);
                return;
            }
        };
        let is_absent = is_absent && !sent.was_seen;
        if has_turn_ended {
            // Codex took it in, and its text never showed up.
            match (&sent.prompt, &sent.within) {
                (Some(_), _) if is_absent => {}
                (Some(_), _) => self.news.push(News::TakesNothing),
                (None, Within::This(_)) => self.news.push(News::StartsNoTurn),
                (None, _) => {}
            }
        }
        let fate = match is_absent {
            true => Fate::NotArrived,
            false => Fate::Unknown,
        };
        self.settle(offer, fate);
    }

    fn settle(&mut self, offer: String, fate: Fate) {
        if self.sent.remove(&offer).is_some() {
            self.news.push(News::Settled { offer, fate });
        }
    }

    pub(super) fn on_answer(&mut self, id: &Value, message: &str, now_ms: u64) -> Option<Instead> {
        let parse = || serde_json::from_str::<Value>(message).unwrap_or_default();
        if let Some(offer) = id.as_str().and_then(|it| it.strip_prefix(OURS)) {
            self.on_our_answer(offer, &parse(), now_ms);
            return Some(Instead::Nothing);
        }
        if let Some(id) = id.as_str().filter(|it| it.starts_with(WHOSE)) {
            self.on_last_turn(id, &parse());
            return Some(Instead::Nothing);
        }
        let asked = self.unanswered.remove(&id.to_string())?;
        let answer = parse();
        let error = answer.get("error").filter(|it| !it.is_null());
        let went_along = asked.alone.as_ref().map(|(_, offer)| offer.clone());
        if let Some(offer) = &went_along {
            self.answered(offer, &answer);
        }
        if let Some(turn) = turn_of(&answer) {
            for sent in self.sent.values_mut() {
                if sent.native_id == asked.native_id
                    && matches!(sent.within, Within::Unnamed(at) if at < asked.at)
                {
                    sent.within = Within::Before(turn.to_owned());
                }
            }
        }
        let error = error?;
        if let Some((request, _)) = &asked.alone {
            if offer::is_about_entries(error) {
                self.news.push(News::TakesNothing);
                let (id, request) = (request["id"].to_string(), request.to_string());
                let asked = Unanswered {
                    alone: None,
                    ..asked
                };
                self.unanswered.insert(id, asked);
                return Some(Instead::ToServer(request));
            }
            if !offer::is_refusal(error) {
                self.news.push(News::TakesNothing);
            }
        }
        if !self.runs() && self.unanswered.is_empty() {
            self.news.push(News::Waits);
        }
        None
    }

    fn on_our_answer(&mut self, offer: &str, answer: &Value, now_ms: u64) {
        match text(answer, "/result/turn/id") {
            Some(turn) => {
                self.ours.insert(turn.to_owned());
            }
            None if !self.runs() => {
                self.unexplained.get_or_insert(now_ms + REASON_LIMIT_MS);
            }
            None => {}
        }
        self.answered(offer, answer);
    }

    /// Codex is done with the request that this was in.
    fn answered(&mut self, offer: &str, answer: &Value) {
        let Some(sent) = self.sent.get_mut(offer) else {
            return;
        };
        let error = answer.get("error").filter(|it| !it.is_null());
        if error.is_some_and(offer::is_refusal) {
            return self.settle(offer.to_owned(), Fate::NotArrived);
        }
        sent.within = match turn_of(answer) {
            Some(turn) => Within::This(turn.to_owned()),
            None => Within::Unnamed(self.clock),
        };
        self.news.push(News::Look);
    }

    /// When [`Talk::tick`] has something to do.
    pub fn next(&self) -> Option<u64> {
        self.unexplained
    }

    pub fn tick(&mut self, now_ms: u64) {
        if self.unexplained.is_some_and(|at| at <= now_ms) {
            self.unexplained = None;
            self.news.push(News::StartsNoTurn);
        }
    }

    /// Whether [`Talk::on_event`] has a use for it. Most messages are deltas.
    pub(super) fn is_event(method: &str) -> bool {
        matches!(
            method,
            "turn/started"
                | "turn/completed"
                | "thread/status/changed"
                | "item/completed"
                | "thread/tokenUsage/updated"
                | "serverRequest/resolved"
        )
    }

    pub(super) fn on_event(&mut self, method: &str, params: &Value) -> Option<HarnessEvent> {
        let native_id = text(params, "/threadId").unwrap_or_default();
        let is_active = match method {
            "turn/started" => {
                self.on_begin(native_id, &params["turn"]);
                Some(true)
            }
            "turn/completed" => {
                self.on_end(native_id, &params["turn"]);
                Some(false)
            }
            "thread/status/changed" => Some(text(params, "/status/type") == Some("active")),
            "item/completed" => {
                let root = self.root_of(params);
                self.on_item(&params["item"], root.as_ref());
                None
            }
            "thread/tokenUsage/updated" => {
                let tokens = params.pointer("/tokenUsage/last/totalTokens");
                if let Some(thread) = self.threads.get_mut(native_id) {
                    thread.context_tokens = tokens.and_then(Value::as_u64);
                }
                None
            }
            "serverRequest/resolved" => {
                let id = &params["requestId"];
                self.asked.remove(&id.to_string());
                if let Some(whose) = &mut self.whose {
                    whose.held.retain(|(held, _)| held != id);
                }
                None
            }
            _ => None,
        };
        self.set_active(native_id, is_active?)
    }

    fn on_begin(&mut self, native_id: &str, turn: &Value) {
        let Some(id) = text(turn, "/id") else {
            return;
        };
        let root = text(turn, "/rootTurnId").unwrap_or(id).to_owned();
        let thread = self.threads.entry(native_id.to_owned()).or_default();
        thread.running.insert(id.to_owned());
        thread.last_root = Some(root.clone());
        self.roots.insert(id.to_owned(), root);
        if self.is_shown(native_id) {
            self.unexplained = None;
            self.news.push(News::Began);
        }
    }

    fn on_end(&mut self, native_id: &str, turn: &Value) {
        let id = text(turn, "/id").unwrap_or_default();
        self.roots.remove(id);
        let Some(thread) = self.threads.get_mut(native_id) else {
            return;
        };
        thread.running.remove(id);
        let context_tokens = thread.context_tokens;
        if !self.is_shown(native_id) {
            return self.news.push(News::Look);
        }
        let has_failed = text(turn, "/status") != Some("completed") || !turn["error"].is_null();
        if has_failed {
            self.draw_boundary();
        }
        self.news.push(News::Ended {
            native_id: native_id.to_owned(),
            is_by_itself: self.is_back,
            context_tokens,
        });
        self.news.push(News::Look);
    }

    fn on_item(&mut self, item: &Value, root: Option<&String>) {
        match text(item, "/type") {
            Some("userMessage") => {
                if let Some(root) = root {
                    self.ours.remove(root);
                }
                let Some(prompt) = text(item, "/clientId") else {
                    return;
                };
                let mut sent = self.sent.values_mut();
                if let Some(sent) = sent.find(|it| it.prompt.as_deref() == Some(prompt)) {
                    sent.was_seen = true;
                    self.news.push(News::Look);
                }
                let sent_at = self.prompts.get(prompt);
                if sent_at.is_some_and(|at| *at > self.boundary) {
                    self.is_back = true;
                    self.news.push(News::Wrote);
                }
            }
            Some("functionCallOutput") if item["kind"] == "automation" => {
                let output = item["output"].to_string();
                if !offer::is_ours(&output) {
                    return;
                }
                // The answer to our request may have got lost.
                self.ours.extend(root.cloned());
                let mut sent = self.sent.iter_mut();
                let is_it = |offer: &str| output.contains(&offer::automation(offer));
                if let Some((_, sent)) = sent.find(|(offer, _)| is_it(offer)) {
                    sent.was_seen = true;
                    self.news.push(News::Look);
                }
            }
            _ => {}
        }
    }

    /// The first turn in the chain of work that this belongs to, if that can be told.
    fn root_of(&self, params: &Value) -> Option<String> {
        if let Some(turn) = text(params, "/turnId") {
            let root = self.roots.get(turn).map_or(turn, String::as_str);
            return Some(root.to_owned());
        }
        let thread = self.threads.get(text(params, "/threadId")?)?;
        thread.last_root.clone()
    }

    /// What takes the place of a request of the server's, if the person isn't to be asked, or not yet.
    pub(super) fn on_request(
        &mut self,
        id: &Value,
        method: &str,
        message: &str,
    ) -> Option<Instead> {
        let approval = Approval::of(method)?;
        let key = id.to_string();
        if let Some(whose) = &mut self.whose
            && !self.asked.contains_key(&key)
        {
            whose.held.push((id.clone(), message.to_owned()));
            return Some(Instead::Nothing);
        }
        let request = serde_json::from_str::<Value>(message).unwrap_or_default();
        let params = &request["params"];
        let root = self.root_of(params);
        let is_ours = root.is_some_and(|it| self.ours.contains(&it));
        // The server asks again on a new connection.
        let asked = self.asked.entry(key);
        let (_, is_declined) = asked.or_insert((approval, is_ours && DECLINES_IN_OUR_TURN));
        is_declined.then(|| {
            let result = approval.answer(params, false, None);
            Instead::ToServer(json!({ "id": id, "result": result }).to_string())
        })
    }
}

/// That an answer to a request for a turn names.
fn turn_of(answer: &Value) -> Option<&str> {
    text(answer, "/result/turn/id").or(text(answer, "/result/turnId"))
}

#[cfg(test)]
mod tests;
