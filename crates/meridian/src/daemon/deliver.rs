//! What follows from how things stand ([`Daemon::follow_up`]). For each headless thread that is one [`Step`]: what it is
//! given next, or that its assignment ends.
//!
//! **A report is owed from the message that asked for the work**, to whoever sent that, also when another thread goes on
//! with the spawn. The index finds the reports that are ready; what became of each is in the journal of the one who is
//! owed it (`receipts.rs`).
//!
//! **No report starts a CLI**, so only a thread with an open assignment is given any.

use super::offers::ChatOffer;
use super::openings::{Opening, OpeningKind};
use super::permissions::{self, asks_of};
use super::receipts::Receipts;
use super::state::{Debt, Fact, Message, Outcome, State};
use super::thread::Thread;
use super::waits::is_of_wait;
use super::{Daemon, Shared};
use crate::limits::Caller;
use crate::wire::{Awaited, Permission, Status, ThreadState};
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
const CUT: &str = "[Cut here]";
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
    Give(Given),
    End(Outcome, Option<String>),
}

/// What a thread is given at once, each in its order. For more than one kind there is no message yet.
#[derive(Default)]
struct Given {
    /// What its spawns ask permission for.
    asks: Vec<(String, Permission)>,
    /// The messages that were held for it: their IDs and texts.
    held: (Vec<String>, Vec<String>),
    reports: Vec<Debt>,
    /// Those that it is still owed when it has these, as they aren't ready.
    open: Vec<Debt>,
}

impl Given {
    fn is_empty(&self) -> bool {
        self.asks.is_empty() && self.held.0.is_empty() && self.reports.is_empty()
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
    let ready = owed.iter().filter_map(|it| Some((it.ready_ms?, &it.debt)));
    let mut ready: Vec<_> = ready.collect();
    let was_ready = ready.iter().any(|(at, _)| *at <= idle_since);
    if !was_ready && ready.len() < owed.len() {
        return Vec::new();
    }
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
}

impl Part {
    fn new(debt: &Debt, state: io::Result<Box<ThreadState>>, may_have_arrived: bool) -> Self {
        let spawn = &debt.spawn;
        let (mut head, body) = match state {
            Err(error) => {
                let head = format!("## {spawn}\nIts report can't be read now: {error}");
                (head, String::new())
            }
            Ok(state) => (head_of(spawn, &state), body_of(*state)),
        };
        head += &format!("\nAll of it: {}", debt.show_command());
        if may_have_arrived {
            head +=
                "\nYou may have had this report before: nobody could tell whether it reached you.";
        }
        Self { head, body }
    }

    /// Without the body, and as if that had to be cut.
    fn length(&self) -> usize {
        self.head.len() + CUT.len() + 6
    }

    fn text(&self, room: usize) -> String {
        let Self { head, body } = self;
        match body.len() {
            0 => head.clone(),
            length if length <= room => format!("{head}\n\n{body}"),
            _ => {
                let kept = &body[..body.floor_char_boundary(room)];
                format!("{head}\n\n{kept}\n\n{}", CUT)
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

fn put_together(parts: &[Part], running: &[String]) -> String {
    let heading = match parts {
        [_] => "[Meridian] Report of a spawn that you started.".to_owned(),
        _ => format!(
            "[Meridian] {} reports of spawns that you started.",
            parts.len()
        ),
    };
    let running = match running {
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
    };
    let fixed = heading.len() + running.len() + parts.iter().map(Part::length).sum::<usize>();
    let lengths: Vec<_> = parts.iter().map(|it| it.body.len()).collect();
    let shares = share(&lengths, LONGEST.saturating_sub(fixed));
    let mut text = heading;
    for (part, room) in parts.iter().zip(shares) {
        text += "\n\n";
        text += &part.text(room);
    }
    text + &running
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
    /// First what is over is settled, then assignments end, as the end of one may be what another waits for, and then
    /// each thread is given what it comes to next.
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
            if let Step::Give(given) = step {
                let message = self.message_of(&thread.borrow(), given);
                let mut thread = thread.borrow_mut();
                if let Err(error) = thread.record(vec![Fact::Message(message)]) {
                    note(&thread.handle, &error);
                }
            }
        }
        self.unwritten.set(failed.get());
    }

    /// Of every thread that comes to one now.
    fn next_steps(&self, note: &dyn Fn(&str, &io::Error)) -> Vec<(Shared, Step)> {
        let all = self.in_memory();
        let asks = |it: &&Shared| !it.borrow().permissions().is_empty();
        let asking: Vec<_> = all.iter().filter(asks).cloned().collect();
        let mut in_memory = self.owed_in_memory();
        let steps = all.into_iter().filter_map(|thread| {
            let handle = thread.borrow().handle.clone();
            let owed = in_memory.remove(&handle);
            let step = self.next_step(&thread, owed, &asking);
            let step = step.unwrap_or_else(|error| {
                note(&handle, &error);
                None
            });
            Some((thread, step?))
        });
        steps.collect()
    }

    /// **The one place that decides what a thread is sent and when its assignment ends**, the first that applies: one that
    /// went wrong or was interrupted ends; then come what its spawns ask for, what is held for it, and the reports that
    /// it is owed; and when none of that is left it ends well.
    fn next_step(
        &self,
        thread: &Shared,
        in_memory: Option<Vec<Owed>>,
        asking: &[Shared],
    ) -> io::Result<Option<Step>> {
        let it = thread.borrow();
        let state = &it.state;
        if it.behind || state.open_assignment().is_none() {
            return Ok(None);
        }
        let (owed, ending) = match state.process.execution {
            // Neither is asked for before it has ended.
            Some(_) => (Vec::new(), None),
            None => {
                let owed = self.owed_to(state, in_memory)?;
                let ending = state.ending(&holds_of(&state.receipts, &owed));
                (owed, ending)
            }
        };
        let went_wrong = matches!(ending, Some((Outcome::Failed | Outcome::Cancelled, _)));
        let given = match Opening::of_spawn(state).filter(|_| !went_wrong) {
            Some(opening) => self.next_given(thread, &opening, owed, asking)?,
            None => Given::default(),
        };
        // Two programs in one conversation write over each other.
        Ok(
            match given.is_empty() || !self.conflicts(&it.handle).is_empty() {
                true => ending.map(|(outcome, reason)| Step::End(outcome, reason)),
                false => Some(Step::Give(given)),
            },
        )
    }

    /// Of the first kind that there is any of.
    fn next_given(
        &self,
        thread: &Shared,
        opening: &Opening,
        owed: Vec<Owed>,
        asking: &[Shared],
    ) -> io::Result<Given> {
        let mut given = Given {
            asks: self.next_asks(&thread.borrow(), opening, asking)?,
            ..Given::default()
        };
        if given.is_empty() {
            given.held = self.next_held(thread, opening)?;
        }
        if given.is_empty() {
            (given.reports, given.open) = self.next_reports(&thread.borrow(), opening, owed);
        }
        Ok(given)
    }

    /// Those that go now, and those that aren't ready. An open `spawn wait` for one of them gets them instead.
    fn next_reports(
        &self,
        thread: &Thread,
        opening: &Opening,
        owed: Vec<Owed>,
    ) -> (Vec<Debt>, Vec<Debt>) {
        let OpeningKind::Idle { since_ms } = opening.kind else {
            return Default::default();
        };
        let receipts = &thread.state.receipts;
        let given = due(receipts, since_ms, &owed);
        let mut free = owed.iter().filter(|it| receipts.is_free(&it.debt));
        if given.is_empty() || free.any(|it| self.waits.is_waited_for(&thread.handle, &it.debt)) {
            return Default::default();
        }
        let open = owed.into_iter().filter(|it| it.ready_ms.is_none());
        (given, open.map(|it| it.debt).collect())
    }

    fn message_of(&self, thread: &Thread, given: Given) -> Message {
        let id = thread.state.next_id();
        let Given {
            asks,
            held: (ids, texts),
            reports,
            open,
        } = given;
        if !asks.is_empty() {
            Message::of_permissions(id, asks_of(&asks), permissions::text_of(&asks))
        } else if !ids.is_empty() {
            Message::of_held(id, ids, texts.join("\n\n"))
        } else {
            let text = self.reports_text(&thread.state.receipts, &reports, &open);
            Message::of_reports(id, reports, text)
        }
    }

    fn reports_text(&self, receipts: &Receipts, given: &[Debt], open: &[Debt]) -> String {
        let parts = given.iter().map(|debt| {
            let may_have_arrived = receipts.may_have_arrived(debt);
            Part::new(debt, self.report_of(debt), may_have_arrived)
        });
        put_together(&parts.collect::<Vec<_>>(), &Debt::spawns(open))
    }

    fn report_of(&self, debt: &Debt) -> io::Result<Box<ThreadState>> {
        let is_known = self.threads.borrow().contains_key(&debt.spawn);
        let thread = self.thread(&debt.spawn)?;
        let state = self.stands(&thread.borrow(), Some(&debt.assignment));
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
