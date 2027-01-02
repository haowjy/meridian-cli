//! What follows from how things stand ([`Daemon::follow_up`]). For each headless thread that is one [`Step`]: what it is
//! given next, or that its assignment ends.
//!
//! **A report is owed from the message that asked for the work**, to whoever sent that, also when another thread goes on
//! with the spawn. The index finds the reports that are ready; what became of each is in the journal of the one who is
//! owed it (`receipts.rs`).
//!
//! **No report starts a CLI**: a spawn is given any only while its assignment is open, and a chat while its client is
//! there. A spawn is sent a message for each kind, and a chat gets an offer (`offers.rs`), which has to fit into
//! [`LONGEST`] whole.

use super::chats::{self, Process};
use super::held::HeldMessage;
use super::offers::ChatOffer;
use super::openings::{Opening, OpeningKind, Taker};
use super::receipts::Receipts;
use super::room::Rest;
use super::state::{Debt, Fact, Message, Outcome, Rearm, State};
use super::thread::Thread;
use super::waits::is_of_wait;
use super::{Daemon, Shared};
use crate::limits::{Audience, Caller};
use crate::transport::random_id;
use crate::wire::{Awaited, RefusedBy, Status, ThreadState, duration, now_ms};
use serde_json::json;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::io;

/// In one message.
const MOST_REPORTS: usize = 32;
/// That are named as still running.
const MOST_NAMED: usize = 20;
/// Of the whole message.
pub const LONGEST: usize = 64 << 10;
/// Of one text in an offer to a chat: with what stands between them, and the mark at the end.
pub const MOST_IN_CHAT: usize = LONGEST - 64;
/// Of each report in an offer, if it is that long. With less, it goes in the next.
const LEAST_OF_REPORT: usize = 1 << 10;
/// Of why one failed.
const LONGEST_REASON: usize = 1 << 10;

/// A report that a thread is owed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    pub debt: Debt,
    /// Absent while its assignment is open.
    pub ready_ms: Option<u64>,
}

/// What a thread comes to next.
enum Step {
    Give(Opening, Given),
    End(Outcome, Option<String>),
}

/// What a thread is given at once, each in its order. Only an offer has more than one kind.
#[derive(Default)]
struct Given {
    /// The messages that were held for it: their IDs and texts. Only a chat has any.
    held: (Vec<String>, Vec<String>),
    reports: Vec<Debt>,
    /// Those that it is still owed when it has these, as they aren't ready.
    open: Vec<Debt>,
    /// What it kept its assignment open for, whose time is up. It comes alone.
    rearm: Option<Rearm>,
}

impl Given {
    fn is_empty(&self) -> bool {
        self.held.0.is_empty() && self.reports.is_empty() && self.rearm.is_none()
    }
}

/// The reports that one who has been idle since then is given now. Once one was ready before that, it gets all that are;
/// otherwise it waits for all of them, so that it isn't started for each.
fn due(receipts: &Receipts, idle_since: u64, owed: &[Owed]) -> Vec<Debt> {
    if receipts.open_intents().next().is_some() {
        return Vec::new();
    }
    let owed = owed.iter().filter(|it| receipts.keeps_open(&it.debt));
    let owed: Vec<_> = owed.collect();
    let was_ready = |it: &&Owed| it.ready_ms.is_some_and(|at| at <= idle_since);
    let is_ready = |it: &&Owed| it.ready_ms.is_some();
    match owed.iter().any(was_ready) || owed.iter().all(is_ready) {
        true => ready(owed.into_iter()),
        false => Vec::new(),
    }
}

/// Those of them that are ready, the first ones first, as many as go at once.
fn ready<'a>(owed: impl Iterator<Item = &'a Owed>) -> Vec<Debt> {
    let ready = owed.filter_map(|it| Some((it.ready_ms?, &it.debt)));
    let mut ready: Vec<_> = ready.collect();
    ready.sort();
    let ready = ready.into_iter().take(MOST_REPORTS);
    ready.map(|(_, debt)| debt.clone()).collect()
}

/// The reports that keep an assignment open.
fn holds_of(receipts: &Receipts, owed: &[Owed]) -> Vec<Debt> {
    let debts = owed.iter().map(|it| &it.debt);
    let holds = debts.filter(|it| receipts.keeps_open(it));
    holds.cloned().collect()
}

/// One report in a message.
struct Part {
    head: String,
    body: String,
    /// In place of what there is no room for.
    cut: String,
    /// For a person, in Markdown.
    shown: String,
}

impl Part {
    fn new(debt: &Debt, state: io::Result<Box<ThreadState>>, may_have_arrived: bool) -> Self {
        let spawn = &debt.spawn;
        // An agent that has all of it would run this to read it again.
        let all_of_it = format!("All of it: {}", debt.show_command());
        let status = state.as_ref().map(|it| json!(it.status));
        let status = match status {
            Ok(status) => status.as_str().unwrap_or_default().replace('_', " "),
            Err(_) => "it can't be read now".to_owned(),
        };
        let shown = format!("The report of **{spawn}** is in ({status}).");
        let (mut head, body) = match state {
            Err(error) => {
                let head =
                    format!("## {spawn}\nIts report can't be read now: {error}\n{all_of_it}");
                (head, String::new())
            }
            Ok(state) => (head_of(spawn, &state), body_of(*state)),
        };
        if may_have_arrived {
            head +=
                "\nYou may have had this report before: nobody could tell whether it reached you.";
        }
        let cut = format!("[Cut here. {all_of_it}]");
        Self {
            head,
            body,
            cut,
            shown,
        }
    }

    /// Without the body, and as if that had to be cut.
    fn length(&self) -> usize {
        self.head.len() + self.cut.len() + 6
    }

    fn text(&self, room: usize) -> String {
        let Self {
            head, body, cut, ..
        } = self;
        match body.len() {
            0 => head.clone(),
            length if length <= room => format!("{head}\n\n{body}"),
            _ => {
                let kept = &body[..body.floor_char_boundary(room)];
                format!("{head}\n\n{kept}\n\n{cut}")
            }
        }
    }
}

fn head_of(spawn: &str, state: &ThreadState) -> String {
    let status = json!(state.status);
    let status = status.as_str().unwrap_or_default();
    let mut head = format!("## {spawn}: {status}");
    if let Some(reason) = state.reason.as_ref().filter(|it| *it != status) {
        let at = reason.floor_char_boundary(LONGEST_REASON);
        head += &format!(", {}", &reason[..at]);
    }
    if state.status == Status::Cancelled {
        head += "\nIt was stopped. Don't start it again unless you are asked to.";
    }
    if state.status == Status::Failed
        && state.native_id.is_some()
        && state.cannot_continue.is_none()
        && state.machine.is_none()
    {
        let program = Audience::Agent.program();
        head += &match state.refusals.iter().any(|it| it.by == RefusedBy::Cli) {
            true => format!(
                "\nIt can be continued without the refused action: `{program} spawn --continue {spawn} --prompt <text>`"
            ),
            false => {
                format!("\nTo go on with it: `{program} spawn --continue {spawn} --prompt <text>`")
            }
        };
    }
    if let Some(machine) = &state.machine {
        head += &format!("\nIt ran on {machine}, where the files that it names are.");
    }
    head
}

fn body_of(state: ThreadState) -> String {
    let mut parts = vec![state.report];
    if !state.unfinished_text.is_empty() {
        let text = state.unfinished_text;
        parts.push(format!("Unfinished, not its answer:\n{text}"));
    }
    let leftovers = state.leftovers.iter().map(|it| {
        let (name, pid) = (&it.name, it.pid);
        format!("Still running and may change files: {name} (PID {pid})")
    });
    parts.extend(leftovers);
    let uncertain = state.uncertain_reports.into_iter().map(|it| {
        let Awaited { handle, assignment } = it;
        let debt = Debt {
            spawn: handle,
            assignment,
        };
        let command = debt.show_command();
        format!(
            "The report of {} may not have reached it: {command}",
            debt.spawn
        )
    });
    parts.extend(uncertain);
    parts.retain(|it| !it.is_empty());
    match parts.is_empty() {
        true => "It wrote no report.".to_owned(),
        false => parts.join("\n\n"),
    }
}

/// How many bytes each text gets, when all of them get no more than `room`: the short ones are whole, and the long ones
/// share what is left.
fn share(lengths: &[usize], mut room: usize) -> Vec<usize> {
    let mut by_length: Vec<_> = (0..lengths.len()).collect();
    by_length.sort_by_key(|at| lengths[*at]);
    let mut shares = vec![0; lengths.len()];
    let mut left = lengths.len();
    for at in by_length {
        shares[at] = lengths[at].min(room / left);
        room -= shares[at];
        left -= 1;
    }
    shares
}

fn heading_of(reports: usize) -> String {
    match reports {
        1 => "[Meridian] Report of a spawn that you started.".to_owned(),
        _ => format!("[Meridian] {reports} reports of spawns that you started."),
    }
}

fn still_running(running: &[String]) -> String {
    match running {
        [] => String::new(),
        running => format!(
            "\n\nStill running: {}{}. What you are still owed comes to you by itself: end your turn instead of waiting for it \
             or asking how it stands.",
            running[..running.len().min(MOST_NAMED)].join(", "),
            match running.len().saturating_sub(MOST_NAMED) {
                0 => String::new(),
                others => format!(" and {others} more"),
            }
        ),
    }
}

/// How many of these an offer with this much room takes.
fn how_many_fit(parts: &[Part], running: &[String], room: usize) -> usize {
    let mut length = heading_of(MOST_REPORTS).len() + still_running(running).len();
    let fits = |it: &&Part| {
        length += it.length() + it.body.len().min(LEAST_OF_REPORT);
        length <= room
    };
    parts.iter().take_while(fits).count()
}

fn put_together(parts: &[Part], running: &[String], room: usize) -> String {
    let (heading, running) = (heading_of(parts.len()), still_running(running));
    let fixed = heading.len() + running.len() + parts.iter().map(Part::length).sum::<usize>();
    let lengths: Vec<_> = parts.iter().map(|it| it.body.len()).collect();
    let shares = share(&lengths, room.saturating_sub(fixed));
    let mut text = heading;
    for (part, room) in parts.iter().zip(shares) {
        text += "\n\n";
        text += &part.text(room);
    }
    text + &running
}

/// What an agent reads that said it would stay.
fn rearm_text(rearm: &Rearm) -> String {
    let (reason, idle) = (&rearm.reason, duration(rearm.idle_seconds));
    let program = Audience::Agent.program();
    format!(
        "[Meridian] You kept this spawn open with this reason: {reason}\n\nYou have had nothing to do for {idle}. See how it \
         stands. If you are done, answer with your whole report and end your turn: that answer replaces what you wrote \
         before, and the spawn ends. To stay open for longer, run `{program} spawn rearm --reason \"...\"` again before you \
         end your turn, with --long for something that takes more than a few minutes."
    )
}

impl Daemon {
    /// The spawns of a thread that have something to do now, whoever gave it to them.
    pub fn running_below(&self, handle: &str) -> Vec<String> {
        let threads = self.threads.borrow();
        let threads = threads.values().map(|it| it.borrow());
        let running = threads.filter(|it| {
            it.state.parent.as_deref() == Some(handle) && it.state.open_assignment().is_some()
        });
        let mut running: Vec<_> = running.map(|it| it.handle.clone()).collect();
        running.sort();
        running
    }

    /// What the threads in memory say of the reports that they are to give, by who is owed them. The index has the others.
    fn owed_in_memory(&self) -> HashMap<String, Vec<Owed>> {
        let mut owed: HashMap<_, Vec<_>> = HashMap::new();
        for thread in self.threads.borrow().values() {
            for (it, recipients) in thread.borrow().reports_owed() {
                for recipient in recipients {
                    owed.entry(recipient).or_default().push(it.clone());
                }
            }
        }
        owed
    }

    /// Every report that a thread is owed and that isn't over.
    fn owed_to(&self, state: &State, in_memory: Option<Vec<Owed>>) -> io::Result<Vec<Owed>> {
        let is_over = |it: &Debt| state.receipts.is_over(it);
        let indexed = self.index.owed_to(&state.handle, is_over)?.into_iter();
        let in_memory = in_memory.into_iter().flatten();
        let in_memory = in_memory.filter(|it| !is_over(&it.debt));
        let all = indexed.chain(in_memory);
        let all: BTreeMap<_, _> = all.map(|it| (it.debt, it.ready_ms)).collect();
        let all = all.into_iter();
        Ok(all
            .map(|(debt, ready_ms)| Owed { debt, ready_ms })
            .collect())
    }

    /// The reports that keep a thread's assignment open.
    pub fn holds(&self, state: &State) -> io::Result<Vec<Debt>> {
        if state.open_assignment().is_none() {
            return Ok(Vec::new());
        }
        let owed = self.all_owed_to(state)?;
        Ok(holds_of(&state.receipts, &owed))
    }

    /// The same, for one thread.
    pub fn all_owed_to(&self, state: &State) -> io::Result<Vec<Owed>> {
        self.owed_to(state, self.owed_in_memory().remove(&state.handle))
    }

    /// Whether this caller is owed a report that it may have been given before, of which nobody can tell.
    pub fn is_unsure_of(&self, caller: &Caller, is_it: impl Fn(&Debt) -> bool) -> bool {
        let threads = self.threads.borrow();
        let thread = caller.handle().and_then(|it| threads.get(it));
        thread.is_some_and(|it| it.borrow().state.receipts.unsure().any(is_it))
    }

    /// Everything that follows from how things stand. Called after any change. It goes by no change in particular, so the
    /// next call also does what an earlier one couldn't write.
    ///
    /// First what is over is settled and what chats show is looked at, then assignments end, as the end of one may be
    /// what another waits for, and then each thread is given what it comes to next.
    pub fn follow_up(&self) {
        let failed = Cell::new(false);
        let note = |handle: &str, error: &io::Error| {
            failed.set(true);
            if !self.unwritten.get() {
                super::daemon_log!("can't write what became of {handle}: {error}");
            }
        };
        let act = |thread: &Shared, act: &dyn Fn(&mut Thread) -> io::Result<()>| {
            let mut thread = thread.borrow_mut();
            let done = act(&mut thread);
            done.inspect_err(|error| note(&thread.handle, error))
                .is_ok()
        };
        for thread in self.in_memory() {
            if thread.borrow().is_unindexed() {
                act(&thread, &Thread::index_again);
            }
            let (lost, covers) = {
                let state = &thread.borrow().state;
                (self.lost(state), state.cancel.clone())
            };
            for id in lost {
                act(&thread, &|it| {
                    let (id, never_arrived) = (id.clone(), false);
                    it.record(vec![Fact::ReportsLost { id, never_arrived }])
                });
            }
            if covers.is_some_and(|covers| !covers.iter().any(|it| self.is_running(&it.0, it.1))) {
                act(&thread, &|it| it.record(vec![Fact::CancelCompleted]));
            }
        }
        self.look_at_chats(&note);
        self.rearm_due_ms.set(u64::MAX);
        let mut more = true;
        while std::mem::take(&mut more) {
            for (thread, step) in self.next_steps(&note) {
                if let Step::End(outcome, reason) = step {
                    let running = self.running_below(&thread.borrow().handle);
                    more |= act(&thread, &|it| {
                        it.record(vec![Fact::AssignmentEnded {
                            outcome,
                            reason: reason.clone(),
                            running: running.clone(),
                        }])
                    });
                }
            }
        }
        for (thread, step) in self.next_steps(&note) {
            if let Step::Give(opening, given) = step {
                let done = match &opening.taker {
                    Taker::Chat { word } => {
                        let given = self.offer(&thread, &opening.process, word, given);
                        given.map(drop)
                    }
                    Taker::Spawn => {
                        let facts = self.facts_of(&thread.borrow(), given);
                        thread.borrow_mut().record(facts)
                    }
                };
                if let Err(error) = done {
                    note(&thread.borrow().handle, &error);
                }
            }
        }
        self.unwritten.set(failed.get());
    }

    /// Of every thread that comes to one now.
    fn next_steps(&self, note: &dyn Fn(&str, &io::Error)) -> Vec<(Shared, Step)> {
        let all = self.in_memory();
        let mut in_memory = self.owed_in_memory();
        let steps = all.into_iter().filter_map(|thread| {
            let handle = thread.borrow().handle.clone();
            let owed = in_memory.remove(&handle);
            let step = self.next_step(&thread, owed);
            let step = step.unwrap_or_else(|error| {
                note(&handle, &error);
                None
            });
            Some((thread, step?))
        });
        steps.collect()
    }

    /// **The one place that decides what a thread is sent and when its assignment ends**, the first that applies: one that
    /// went wrong or was interrupted ends; then come what is held for it and the reports that it is owed; and when none of
    /// that is left it ends well. A chat's conversation has no assignment, and so no end.
    fn next_step(&self, thread: &Shared, in_memory: Option<Vec<Owed>>) -> io::Result<Option<Step>> {
        let it = thread.borrow();
        let state = &it.state;
        let opening = match state.open_assignment() {
            Some(_) => Opening::of_spawn(state),
            None => match self.chats.opening(&it.handle, state.held.begins()) {
                None => return Ok(None),
                opening => opening,
            },
        };
        if it.behind {
            return Ok(None);
        }
        let (owed, ending, rearm) = match state.process.execution {
            // None is asked for before it has ended.
            Some(_) => (Vec::new(), None, None),
            None => {
                let owed = self.owed_to(state, in_memory)?;
                let holds = holds_of(&state.receipts, &owed);
                let rearm = state.rearm_due(&holds);
                (owed, state.ending(&holds), rearm)
            }
        };
        let went_wrong = matches!(ending, Some((Outcome::Failed | Outcome::Cancelled, _)));
        if let Some(opening) = opening.filter(|_| !went_wrong) {
            let mut given = self.next_given(thread, &opening, owed)?;
            if let Some((due_ms, rearm)) = rearm.filter(|_| given.is_empty()) {
                if due_ms <= now_ms() {
                    given.rearm = Some(rearm.clone());
                } else {
                    self.rearm_due_ms.set(self.rearm_due_ms.get().min(due_ms));
                }
            }
            if !given.is_empty() && !self.is_shared(&it.handle) {
                return Ok(Some(Step::Give(opening, given)));
            }
        }
        Ok(ending.map(|(outcome, reason)| Step::End(outcome, reason)))
    }

    /// Of the first kind that there is any of.
    fn next_given(&self, thread: &Shared, opening: &Opening, owed: Vec<Owed>) -> io::Result<Given> {
        let mut given = Given {
            held: self.next_held(thread, opening)?,
            ..Given::default()
        };
        // It goes into the person's own turn, and there is no second one.
        if given.is_empty() || opening.kind == OpeningKind::Prompt {
            (given.reports, given.open) = self.next_reports(&thread.borrow(), opening, owed);
        }
        Ok(given)
    }

    /// Gives a person's prompt what it takes along, of every kind at once: there is no second one. False when that is
    /// nothing.
    pub fn offer_along(&self, thread: &Shared, process: &Process, word: &str) -> io::Result<bool> {
        let opening = &Opening {
            kind: OpeningKind::Prompt,
            process: process.clone(),
            taker: Taker::Chat {
                word: word.to_owned(),
            },
        };
        let given = {
            let it = thread.borrow();
            if it.behind || it.state.open_assignment().is_some() || self.is_shared(&it.handle) {
                return Ok(false);
            }
            let owed = self.all_owed_to(&it.state)?;
            let (reports, open) = self.next_reports(&it, opening, owed);
            Given {
                held: self.next_held(thread, opening)?,
                reports,
                open,
                rearm: None,
            }
        };
        self.offer(thread, process, word, given)
    }

    /// As much of this as fits goes to the client in this process, in answer to its word. It is journaled first, so that whoever is
    /// asked later knows what was in it.
    fn offer(
        &self,
        thread: &Shared,
        process: &Process,
        word: &str,
        given: Given,
    ) -> io::Result<bool> {
        let id = format!("{}.{}", thread.borrow().handle, &random_id()?[..12]);
        let mark = format!("[meridian:{id}]");
        // The reports' own states are made from any thread's, this one's too.
        let (given, text, shown) = self.fitted(&thread.borrow(), given, LONGEST - mark.len());
        if given.is_empty() {
            return Ok(false);
        }
        let offer = ChatOffer {
            thread: process.0.clone(),
            proc_num: process.1,
            native_id: thread.borrow().state.native_id.clone().unwrap_or_default(),
            held: given.held.0,
        };
        thread.borrow_mut().record(vec![Fact::ReportsGiven {
            id: id.clone(),
            debts: given.reports,
            offer: Some(offer),
        }])?;
        let given = chats::Given {
            offer: id,
            text: text + &mark,
            shown,
        };
        self.chats.send_offer(process, word, given);
        Ok(true)
    }

    /// What of this has room, its text, and its lines for the person: held messages whole, then reports.
    fn fitted(
        &self,
        thread: &Thread,
        mut given: Given,
        mut room: usize,
    ) -> (Given, String, String) {
        const BETWEEN: &str = "\n\n";
        let mut text = String::new();
        let mut add = |part: &str| {
            let left = room.checked_sub(part.len() + BETWEEN.len());
            if let Some(left) = left {
                room = left;
                text += part;
                text += BETWEEN;
            }
            left.is_some()
        };
        let (ids, texts) = &mut given.held;
        let fitting = texts.iter().take_while(|it| add(it)).count();
        ids.truncate(fitting);
        texts.truncate(fitting);
        let parts = self.parts_of(thread, &given.reports);
        let open = Debt::spawns(&given.open);
        let left = room.saturating_sub(BETWEEN.len());
        let fitting = how_many_fit(&parts, &open, left);
        given.reports.truncate(fitting);
        if fitting > 0 {
            text += &put_together(&parts[..fitting], &open, left);
            text += BETWEEN;
        }
        let held = &thread.state.held;
        let messages = given.held.0.iter().filter_map(|id| held.named(id));
        let messages = messages.map(HeldMessage::line);
        let reports = parts[..fitting].iter().map(|it| it.shown.clone());
        let shown: Vec<_> = messages.chain(reports).collect();
        (given, text, shown.join("\n\n"))
    }

    /// Those that go now, and those that aren't ready. An open `spawn wait` for one of them gets them instead. One that may
    /// have arrived isn't among them while a client can still say so.
    fn next_reports(
        &self,
        thread: &Thread,
        opening: &Opening,
        mut owed: Vec<Owed>,
    ) -> (Vec<Debt>, Vec<Debt>) {
        let receipts = &thread.state.receipts;
        let in_question = self.in_question(thread);
        owed.retain(|it| !in_question.contains(&it.debt));
        let is_waited_for = |it: &Owed| self.waits.is_waited_for(&thread.handle, &it.debt);
        let given = match opening.kind {
            OpeningKind::Busy => Vec::new(),
            OpeningKind::Idle { since_ms } => {
                let mut free = owed.iter().filter(|it| receipts.is_free(&it.debt));
                match free.any(is_waited_for) {
                    true => Vec::new(),
                    false => due(receipts, since_ms, &owed),
                }
            }
            // It begins an execution anyway, so nothing is put off until the others are ready.
            OpeningKind::Prompt => {
                let may_go = |it: &&Owed| {
                    receipts.is_free(&it.debt)
                        && receipts.keeps_open(&it.debt)
                        && !is_waited_for(it)
                };
                ready(owed.iter().filter(may_go))
            }
        };
        if given.is_empty() {
            return Default::default();
        }
        let open = owed.into_iter().filter(|it| it.ready_ms.is_none());
        (given, open.map(|it| it.debt).collect())
    }

    /// What a spawn is sent. With the question about its rearm, that is over, so that it is asked once.
    fn facts_of(&self, thread: &Thread, given: Given) -> Vec<Fact> {
        let id = thread.state.next_id();
        match &given.rearm {
            Some(rearm) => {
                let message = Message::of_reports(id, Vec::new(), rearm_text(rearm));
                let over = Fact::AssignmentKeptOpen { rearm: None };
                vec![over, Fact::Message(message)]
            }
            None => {
                let text = self.reports_text(thread, &given.reports, &given.open);
                vec![Fact::Message(Message::of_reports(id, given.reports, text))]
            }
        }
    }

    fn reports_text(&self, thread: &Thread, given: &[Debt], open: &[Debt]) -> String {
        let parts = self.parts_of(thread, given);
        put_together(&parts, &Debt::spawns(open), LONGEST)
    }

    /// For that thread to read.
    fn parts_of(&self, thread: &Thread, given: &[Debt]) -> Vec<Part> {
        let parts = given.iter().map(|debt| {
            let may_have_arrived = thread.state.receipts.may_have_arrived(debt);
            Part::new(debt, self.report_of(debt), may_have_arrived)
        });
        parts.collect()
    }

    fn report_of(&self, debt: &Debt) -> io::Result<Box<ThreadState>> {
        let is_known = self.threads.borrow().contains_key(&debt.spawn);
        let thread = self.thread(&debt.spawn)?;
        let state = self.stands(&thread.borrow(), Some(&debt.assignment), Rest::InFiles);
        if !is_known {
            self.threads.borrow_mut().remove(&debt.spawn);
        }
        state
    }

    /// What nobody will say anything of any more: answers to a `spawn wait` that were given by a daemon or on a connection
    /// that is gone, and offers to a chat whose process has ended.
    fn lost(&self, state: &State) -> Vec<String> {
        let threads = self.threads.borrow();
        let runs = |it: &ChatOffer| {
            let thread = threads.get(&it.thread);
            thread.is_some_and(|thread| {
                let state = &thread.borrow().state;
                state.running_process(it.proc_num).is_some()
            })
        };
        let intents = state.receipts.open_intents();
        let waits = intents.filter(|it| is_of_wait(it) && !self.waits.is_open(&state.handle, it));
        let offers = state.offers.open().filter(|it| !runs(it.1));
        waits
            .chain(offers.map(|it| it.0))
            .map(str::to_owned)
            .collect()
    }
}
