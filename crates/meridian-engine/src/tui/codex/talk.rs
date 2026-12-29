//! What goes on in the conversations of a person's Codex, by what its TUI and its server say to each other: whose turn runs,
//! whether the person has stopped it, who answers an approval, and what became of what Meridian gave.
//!
//! **There is one for each server, and it outlives a connection of the TUI's.** Only the end of the server proves that nothing
//! more is written.
//!
//! **A turn is ours from our request's answer on, until the person joins it** with a prompt that Codex has taken in. Who answers a
//! request is settled when it comes, by whose the turn is then.
//!
//! **A stop counts from when the TUI sends it**, whatever the turn then ends as, until Codex takes in a prompt that was first
//! sent after it.

use super::offer::{self, Watch};
use super::{FromTui, Instead};
use crate::codex::Approval;
use crate::contract::text;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// The product owner's choice for a turn that a report or a message has started: what Codex asks there is declined, as nobody
/// may be there. Otherwise the TUI asks the person as usual, and a key that was meant for their draft can approve it.
const DECLINES_IN_OUR_TURN: bool = true;

/// Codex tells its agent that the user has rejected what was declined.
const NOBODY_IS_THERE: &str = "[Meridian] In this turn nobody is there to approve anything. What needs approval is declined by \
    Meridian, not by the person. To start spawns, read reports or send messages, use the `meridian` tool, which needs no \
    approval. Say what you could not do.";

/// After it refused a turn of ours, how long one that was the reason may take to be heard of.
const REASON_LIMIT_MS: u64 = 1_000;

/// Our requests' IDs. The TUI's are numbers, or begin with its own name.
const OURS: &str = "meridian:";

/// What came of a message, for the chat's client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// This conversation came on the screen, perhaps again.
    Shown { native_id: String },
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
    /// Whether it is there. None: nobody can tell.
    Settled {
        offer: String,
        arrived: Option<bool>,
    },
    /// This Codex starts no turn for us.
    StartsNoTurn,
    /// Nothing more may go along with a prompt.
    TakesNothing,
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
    /// The person's prompts that Codex hasn't taken in, each by when it was first sent. The TUI sends one again by itself.
    prompts: BTreeMap<String, u64>,
    clock: u64,
    /// When the last stop came, until a later prompt is taken in.
    stopped: Option<u64>,
    /// The prompts on this connection that aren't answered.
    unanswered: BTreeMap<String, Unanswered>,
    /// The requests that the TUI was asked to answer, and those that were declined for it.
    asked: BTreeMap<String, (Approval, bool)>,
    sent: BTreeMap<String, Sent>,
    /// A start of ours that Codex refused though no turn was known of, and when that is held against it.
    unexplained: Option<u64>,
    news: Vec<News>,
}

#[derive(Debug, Default)]
struct Thread {
    is_open: bool,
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

/// The turns to which it belongs if Codex has taken it in.
#[derive(Debug)]
enum Within {
    /// It hasn't answered, and may act on it at any time.
    Unanswered,
    These(BTreeSet<String>),
}

impl Talk {
    pub fn news(&mut self) -> Vec<News> {
        std::mem::take(&mut self.news)
    }

    /// This thread is open, and the answer that says so on its way to the TUI.
    pub(super) fn show(&mut self, native_id: &str, opened: &Value, longest_part: Option<usize>) {
        let thread = self.threads.entry(native_id.to_owned()).or_default();
        thread.is_open = true;
        thread.path = text(opened, "/path").map(PathBuf::from);
        thread.longest_part = longest_part;
        // Turns may have ended and begun while the TUI wasn't connected.
        let turns = opened["turns"].as_array().into_iter().flatten();
        let run = turns.filter(|it| it["status"] == "inProgress");
        let run: BTreeSet<_> = run
            .filter_map(|it| text(it, "/id"))
            .map(str::to_owned)
            .collect();
        if !run.is_empty() || text(opened, "/status/type") != Some("active") {
            thread.running = run;
        }
        if longest_part.is_none() {
            self.news.push(News::TakesNothing);
        }
        self.shown = Some(native_id.to_owned());
        self.stopped = None;
        let native_id = native_id.to_owned();
        self.news.push(News::Shown { native_id });
    }

    /// The TUI's connection is gone. What it was to be answered isn't answered any more.
    pub fn disconnected(&mut self) {
        self.unanswered.clear();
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
        self.clock += 1;
        self.stopped = Some(self.clock);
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
                arrived: Some(false),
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
        self.unanswered.insert(id, Unanswered { alone });
        request.to_string()
    }

    /// The request that starts a turn with this, or none if it can't be now. Then Codex was sent nothing.
    pub fn start(&mut self, given: Gift<'_>, now_iso: &str) -> Option<String> {
        let longest = self.longest_part(given.native_id)?;
        let may_start = self.is_shown(given.native_id)
            && !self.runs()
            && self.stopped.is_none()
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

    /// Whether the TUI has opened it here.
    pub fn is_open(&self, native_id: &str) -> bool {
        self.threads.get(native_id).is_some_and(|it| it.is_open)
    }

    /// Looks for an offer that another process was given to a conversation that is open here.
    pub fn watch_for(&self, offer: &str, native_id: &str) -> Option<Watch> {
        let path = self.threads.get(native_id)?.path.clone()?;
        Some(Watch::new(offer.to_owned(), path, 0))
    }

    /// What to look at now. It has to come back with [`Talk::looked`].
    pub fn to_look(&mut self) -> Vec<Watch> {
        let sent = self.sent.values_mut();
        sent.filter_map(|it| it.watch.take()).collect()
    }

    pub fn waits_for_files(&self) -> bool {
        !self.sent.is_empty()
    }

    pub fn looked(&mut self, watch: Watch, has_server_ended: bool) {
        let Some(sent) = self.sent.get(watch.offer()) else {
            return;
        };
        if let Some(thread) = self.threads.get_mut(&sent.native_id) {
            let (path, at) = watch.place();
            if thread.path.as_ref() == Some(path) {
                thread.read = at;
            }
        }
        let has_ended = match &sent.within {
            Within::Unanswered => false,
            Within::These(turns) => turns.iter().all(|it| watch.has_end_of(it)),
        };
        let offer = watch.offer().to_owned();
        if watch.is_whole() {
            return self.settle(offer, Some(true));
        }
        if !has_ended && !has_server_ended {
            if let Some(sent) = self.sent.get_mut(&offer) {
                sent.watch = Some(watch);
            }
            return;
        }
        let is_absent = watch.has_none() && !sent.was_seen;
        if !has_server_ended {
            // Codex took it in, and its text never showed up.
            match (&sent.prompt, &sent.within) {
                (Some(_), _) if is_absent => {}
                (Some(_), _) => self.news.push(News::TakesNothing),
                (None, Within::These(turns)) if !turns.is_empty() => {
                    self.news.push(News::StartsNoTurn);
                }
                (None, _) => {}
            }
        }
        self.settle(offer, is_absent.then_some(false));
    }

    fn settle(&mut self, offer: String, arrived: Option<bool>) {
        if self.sent.remove(&offer).is_some() {
            self.news.push(News::Settled { offer, arrived });
        }
    }

    pub(super) fn on_answer(&mut self, id: &Value, message: &str, now_ms: u64) -> Option<Instead> {
        let parse = || serde_json::from_str::<Value>(message).unwrap_or_default();
        if let Some(offer) = id.as_str().and_then(|it| it.strip_prefix(OURS)) {
            self.on_our_answer(offer, &parse(), now_ms);
            return Some(Instead::Nothing);
        }
        let asked = self.unanswered.remove(&id.to_string())?;
        let answer = parse();
        let error = answer.get("error").filter(|it| !it.is_null());
        let went_along = asked.alone.as_ref().map(|(_, offer)| offer.clone());
        if let Some(offer) = &went_along {
            self.answered(offer, &answer);
        }
        let error = error?;
        if let Some((request, _)) = asked.alone {
            if offer::is_about_entries(error) {
                self.news.push(News::TakesNothing);
                let id = request["id"].to_string();
                self.unanswered.insert(id, Unanswered { alone: None });
                return Some(Instead::ToServer(request.to_string()));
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
            return self.settle(offer.to_owned(), Some(false));
        }
        let turn = text(answer, "/result/turn/id").or(text(answer, "/result/turnId"));
        sent.within = Within::These(match turn {
            Some(turn) => BTreeSet::from([turn.to_owned()]),
            // It names none. What was taken in belongs to a turn that runs now.
            None => {
                let thread = self.threads.get(&sent.native_id);
                thread.map(|it| it.running.clone()).unwrap_or_default()
            }
        });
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
                | "item/completed"
                | "thread/tokenUsage/updated"
                | "serverRequest/resolved"
        )
    }

    pub(super) fn on_event(&mut self, method: &str, params: &Value) {
        let native_id = text(params, "/threadId").unwrap_or_default();
        match method {
            "turn/started" => {
                let Some(turn) = text(params, "/turn/id") else {
                    return;
                };
                let root = text(params, "/turn/rootTurnId").unwrap_or(turn).to_owned();
                let thread = self.threads.entry(native_id.to_owned()).or_default();
                thread.running.insert(turn.to_owned());
                thread.last_root = Some(root.clone());
                self.roots.insert(turn.to_owned(), root);
                if self.is_shown(native_id) {
                    self.unexplained = None;
                    self.news.push(News::Began);
                }
            }
            "turn/completed" => self.on_end(native_id, &params["turn"]),
            "item/completed" => self.on_item(params),
            "thread/tokenUsage/updated" => {
                let tokens = params.pointer("/tokenUsage/last/totalTokens");
                if let Some(thread) = self.threads.get_mut(native_id) {
                    thread.context_tokens = tokens.and_then(Value::as_u64);
                }
            }
            "serverRequest/resolved" => {
                self.asked.remove(&params["requestId"].to_string());
            }
            _ => {}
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
        self.news.push(News::Ended {
            native_id: native_id.to_owned(),
            is_by_itself: !has_failed && self.stopped.is_none(),
            context_tokens,
        });
        self.news.push(News::Look);
    }

    fn on_item(&mut self, params: &Value) {
        let item = &params["item"];
        let root = self.root_of(params);
        match text(item, "/type") {
            Some("userMessage") => {
                let Some(prompt) = text(item, "/clientId") else {
                    return;
                };
                let Some(sent_at) = self.prompts.remove(prompt) else {
                    return;
                };
                if let Some(root) = root {
                    self.ours.remove(&root);
                }
                let mut sent = self.sent.values_mut();
                if let Some(sent) = sent.find(|it| it.prompt.as_deref() == Some(prompt)) {
                    sent.was_seen = true;
                    self.news.push(News::Look);
                }
                if self.stopped.is_none_or(|at| at < sent_at) {
                    self.stopped = None;
                    self.news.push(News::Wrote);
                }
            }
            Some("functionCallOutput") => {
                let output = item["output"].to_string();
                let mut sent = self.sent.iter_mut();
                let is_it = |offer: &str| output.contains(&offer::automation(offer));
                let shown = sent.find(|(offer, it)| it.prompt.is_none() && is_it(offer));
                if let Some((_, sent)) = shown {
                    let is_new = !std::mem::replace(&mut sent.was_seen, true);
                    // The answer to our request may have got lost.
                    self.ours.extend(root.filter(|_| is_new));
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

    /// What to answer a request of the server's with, if the person isn't to be asked.
    pub(super) fn answer_to(
        &mut self,
        id: &Value,
        method: &str,
        params: impl Fn() -> Value,
    ) -> Option<String> {
        let approval = Approval::of(method)?;
        let params = &params();
        let is_ours = self
            .root_of(params)
            .is_some_and(|it| self.ours.contains(&it));
        // The server asks again on a new connection.
        let asked = self.asked.entry(id.to_string());
        let (_, is_declined) = asked.or_insert((approval, is_ours && DECLINES_IN_OUR_TURN));
        is_declined.then(|| {
            let result = approval.answer(params, false, None);
            json!({ "id": id, "result": result }).to_string()
        })
    }
}

#[cfg(test)]
mod tests;
