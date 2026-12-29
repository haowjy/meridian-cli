//! What goes on in the conversations of a person's Codex, by what its TUI and its server say to each other: which is on the
//! screen, whose turn runs, whether the person has stopped it, who answers an approval, and what became of what Meridian gave.
//!
//! **There is one for each server, and it outlives a connection of the TUI's.** Only the end of the server proves that nothing
//! more is written.
//!
//! **Only a prompt that was first sent after the last boundary brings the person back** to the conversation on the screen
//! ([`Talk::draw_boundary`]). An older one still says whose turn it is in, and that what went along with it was seen.
//!
//! **A turn is ours if this connection has carried its item, until the person joins it** with a prompt that Codex has taken in.
//! Whatever isn't known to be ours is the person's: after a new connection they are asked. Who answers a request is settled when it
//! comes.
//!
//! **Nothing here is worked out from several events where the person can be asked, or a report can come again with a mark.**

use super::offer::{self, Last, Look, Seen, Watch};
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

/// Our requests' IDs. The TUI's are numbers, or begin with its own name.
const OURS: &str = "meridian:";

/// What came of a message, for the chat's client. **All that changes how the chat stands names its conversation**: what comes late
/// for another than the one on the screen changes nothing there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// This conversation came on the screen, perhaps again.
    Shown {
        native_id: String,
    },
    /// A turn runs in it.
    Began {
        native_id: String,
    },
    /// Codex has taken in a prompt of the person's.
    Wrote {
        native_id: String,
    },
    Ended {
        native_id: String,
        /// Neither stopped nor failed, and the person refused nothing in it.
        is_by_itself: bool,
        context_tokens: Option<u64>,
    },
    /// Only the person goes on, and no turn runs whose end would say so.
    Waits {
        native_id: String,
    },
    /// The files may have something new ([`Talk::to_look`]).
    Look,
    Settled {
        offer: String,
        fate: Fate,
    },
    /// Nothing of ours may go to it any more.
    TakesNothing {
        native_id: String,
    },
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
    /// By the turns that run and that something else led to, the first in that chain of work.
    roots: BTreeMap<String, String>,
    /// The turns of ours that no prompt of the person's has joined, as far as this connection has told.
    ours: BTreeSet<String>,
    /// The person's prompts, each by when it was first sent. The TUI sends one again by itself.
    prompts: BTreeMap<String, u64>,
    clock: u64,
    /// When the person last stopped something, a turn on the screen didn't end well, or a conversation came there.
    boundary: u64,
    /// Codex has taken in a prompt from after that.
    is_back: bool,
    /// The prompts on this connection that aren't answered.
    unanswered: BTreeMap<String, Unanswered>,
    /// The requests that the TUI was asked to answer, and those that were declined for it.
    asked: BTreeMap<String, Request>,
    sent: BTreeMap<String, Sent>,
    news: Vec<News>,
}

#[derive(Debug)]
struct Unanswered {
    native_id: String,
    /// The prompt as the TUI sent it, with the offer that went along, if one did.
    alone: Option<(Value, String)>,
}

#[derive(Debug)]
struct Request {
    approval: Approval,
    native_id: String,
    is_declined: bool,
}

#[derive(Debug, Default)]
struct Thread {
    /// The TUI has opened it.
    is_open: bool,
    /// A turn runs, by the answer that opened it or by what was heard since.
    is_active: bool,
    path: Option<PathBuf>,
    /// How long a part of an offer may be there. None: nothing would arrive.
    longest_part: Option<usize>,
    /// It has shown that it takes nothing of ours. That lasts for as long as the server does.
    is_refused: bool,
    /// How much of its file has been read.
    read: u64,
    context_tokens: Option<u64>,
}

/// An offer that Codex was sent, and of which nobody knows yet what became.
#[derive(Debug)]
struct Sent {
    native_id: String,
    /// It went along with this prompt.
    prompt: Option<String>,
    answer: Answer,
    /// Codex has shown it, or the prompt that it went along with.
    was_seen: bool,
    /// Absent while somebody looks.
    watch: Option<Watch>,
}

/// To the request that an offer was in.
#[derive(Debug)]
enum Answer {
    /// Codex may act on it at any time.
    None,
    /// An error that doesn't say whether it took it in.
    Unclear,
    /// If it took it in, it was in this turn.
    Turn(String),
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
            self.show(native_id);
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

    fn show(&mut self, native_id: &str) {
        self.draw_boundary();
        self.shown = Some(native_id.to_owned());
        let native_id = native_id.to_owned();
        let takes_nothing = self.longest_part(&native_id).is_none();
        self.news.push(News::Shown {
            native_id: native_id.clone(),
        });
        if takes_nothing {
            self.news.push(News::TakesNothing { native_id });
        }
    }

    fn takes_nothing(&mut self, native_id: String) {
        let thread = self.threads.entry(native_id.clone()).or_default();
        thread.is_refused = true;
        self.news.push(News::TakesNothing { native_id });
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

    /// The TUI's connection is gone. What it was to be answered isn't answered any more, and nobody hears who joins a turn.
    pub fn disconnected(&mut self) {
        self.unanswered.clear();
        self.ours.clear();
        // No turn of ours can start, and nobody hears how one ends.
        if let Some(native_id) = self.shown.clone() {
            self.news.push(News::Waits { native_id });
        }
    }

    fn is_shown(&self, native_id: &str) -> bool {
        self.shown.as_deref() == Some(native_id)
    }

    /// A turn runs there, or a prompt of the person's is about to begin one.
    fn is_busy(&self, native_id: &str) -> bool {
        let mut unanswered = self.unanswered.values();
        self.threads.get(native_id).is_some_and(|it| it.is_active)
            || unanswered.any(|it| it.native_id == native_id)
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
                // Whose subagent asked isn't known. It is the person's "no" now, so it counts where they are.
                if let Some(asked) = self.asked.get(&id.to_string())
                    && !asked.is_declined
                    && (self.is_shown(&asked.native_id) || !self.is_open(&asked.native_id))
                    && asked.approval.is_no(&parse())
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
        if let Some(native_id) = self.shown.clone() {
            self.waits_if_nothing_runs(native_id);
        }
    }

    fn waits_if_nothing_runs(&mut self, native_id: String) {
        if !self.is_busy(&native_id) {
            self.news.push(News::Waits { native_id });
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
        self.unanswered.insert(id, Unanswered { native_id, alone });
        request.to_string()
    }

    /// The request that starts a turn with this, or none if it can't be now. Then Codex was sent nothing.
    pub fn start(&mut self, given: Gift<'_>, now_iso: &str) -> Option<String> {
        let longest = self.longest_part(given.native_id)?;
        let may_start =
            self.is_shown(given.native_id) && !self.is_busy(given.native_id) && self.is_back;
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
        let thread = self.threads.get(native_id).filter(|it| !it.is_refused)?;
        thread.path.as_ref().and(thread.longest_part)
    }

    fn send(&mut self, given: &Gift<'_>, prompt: Option<String>) {
        let thread = self.threads.entry(given.native_id.to_owned()).or_default();
        let path = thread.path.clone().unwrap_or_default();
        let watch = Watch::new(given.offer.to_owned(), path, thread.read);
        let sent = Sent {
            native_id: given.native_id.to_owned(),
            prompt,
            answer: Answer::None,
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
        let look = |it: &mut Sent| {
            let last = match (ended, &it.answer) {
                (Some(_), _) => Some(Last::ServerEnded),
                (None, Answer::Unclear) => Some(Last::AfterUnclearError),
                (None, _) => None,
            };
            Some(Look::new(it.watch.take()?, last))
        };
        sent.filter_map(look).collect()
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
        let has_turn_ended =
            matches!(&sent.answer, Answer::Turn(turn) if seen.watch.has_end_of(turn));
        let is_absent = match (has_turn_ended, seen.is_last()) {
            (true, _) => seen.watch.has_none(),
            (false, true) => seen.has_none_for_good(),
            (false, false) => {
                sent.watch = Some(seen.watch);
                return;
            }
        };
        let is_absent = is_absent && !sent.was_seen;
        let native_id = sent.native_id.clone();
        if has_turn_ended {
            // Codex took it in, and its text never showed up.
            match sent.prompt {
                Some(_) if is_absent => {}
                Some(_) => self.takes_nothing(native_id),
                // Or an empty turn could follow another.
                None => self.news.push(News::Waits { native_id }),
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

    pub(super) fn on_answer(&mut self, id: &Value, message: &str) -> Option<Instead> {
        let parse = || serde_json::from_str::<Value>(message).unwrap_or_default();
        if let Some(offer) = id.as_str().and_then(|it| it.strip_prefix(OURS)) {
            let answer = parse();
            let native_id = self.sent.get(offer).map(|it| it.native_id.clone());
            self.answered(offer, &answer);
            if let (None, Some(native_id)) = (turn_of(&answer), native_id) {
                self.waits_if_nothing_runs(native_id);
            }
            return Some(Instead::Nothing);
        }
        let Unanswered { native_id, alone } = self.unanswered.remove(&id.to_string())?;
        let answer = parse();
        if let Some((_, offer)) = &alone {
            self.answered(offer, &answer);
        }
        let error = answer.get("error").filter(|it| !it.is_null())?;
        if let Some((request, _)) = alone {
            if offer::is_about_entries(error) {
                self.takes_nothing(native_id.clone());
                let (id, request) = (request["id"].to_string(), request.to_string());
                let alone = None;
                self.unanswered.insert(id, Unanswered { native_id, alone });
                return Some(Instead::ToServer(request));
            }
            if !offer::is_refusal(error) {
                self.takes_nothing(native_id.clone());
            }
        }
        self.waits_if_nothing_runs(native_id);
        None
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
        sent.answer = match turn_of(answer) {
            Some(turn) => Answer::Turn(turn.to_owned()),
            None => Answer::Unclear,
        };
        self.news.push(News::Look);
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
                self.on_item(native_id, &params["item"], text(params, "/turnId"));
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
                self.asked.remove(&params["requestId"].to_string());
                None
            }
            _ => None,
        };
        self.set_active(native_id, is_active?)
    }

    fn on_begin(&mut self, native_id: &str, turn: &Value) {
        if let (Some(id), Some(root)) = (text(turn, "/id"), text(turn, "/rootTurnId")) {
            self.roots.insert(id.to_owned(), root.to_owned());
        }
        if self.is_shown(native_id) {
            let native_id = native_id.to_owned();
            self.news.push(News::Began { native_id });
        }
    }

    fn on_end(&mut self, native_id: &str, turn: &Value) {
        self.roots.remove(text(turn, "/id").unwrap_or_default());
        if !self.is_shown(native_id) {
            return self.news.push(News::Look);
        }
        let has_failed = text(turn, "/status") != Some("completed") || !turn["error"].is_null();
        if has_failed {
            self.draw_boundary();
        }
        let thread = self.threads.get(native_id);
        let context_tokens = thread.and_then(|it| it.context_tokens);
        self.news.push(News::Ended {
            native_id: native_id.to_owned(),
            is_by_itself: self.is_back,
            context_tokens,
        });
        self.news.push(News::Look);
    }

    fn on_item(&mut self, native_id: &str, item: &Value, turn: Option<&str>) {
        match text(item, "/type") {
            Some("userMessage") => {
                if let Some(turn) = turn {
                    self.ours.remove(turn);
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
                if self.is_shown(native_id) && sent_at.is_some_and(|at| *at > self.boundary) {
                    self.is_back = true;
                    let native_id = native_id.to_owned();
                    self.news.push(News::Wrote { native_id });
                }
            }
            Some("functionCallOutput") if item["kind"] == "automation" => {
                let output = item["output"].to_string();
                if !offer::is_ours(&output) {
                    return;
                }
                // The answer to our request may come after the item of a prompt that joined it.
                self.ours.extend(turn.map(str::to_owned));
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

    /// What takes the place of a request of the server's, if the person isn't to be asked.
    pub(super) fn on_request(
        &mut self,
        id: &Value,
        method: &str,
        message: &str,
    ) -> Option<Instead> {
        let approval = Approval::of(method)?;
        let request = serde_json::from_str::<Value>(message).unwrap_or_default();
        let params = &request["params"];
        // Codex names the turn that runs wherever one does.
        let is_ours = text(params, "/turnId").is_some_and(|turn| {
            let root = self.roots.get(turn).map_or(turn, String::as_str);
            self.ours.contains(root)
        });
        // The server asks again on a new connection.
        let asked = self.asked.entry(id.to_string());
        let asked = asked.or_insert_with(|| Request {
            approval,
            native_id: text(params, "/threadId").unwrap_or_default().to_owned(),
            is_declined: is_ours && DECLINES_IN_OUR_TURN,
        });
        asked.is_declined.then(|| {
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
