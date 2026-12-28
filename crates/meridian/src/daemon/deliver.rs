//! What follows from how things stand: which assignments end, which threads are given the reports that they are owed
//! and the messages held for them, and which cancels are complete.
//!
//! **A report is owed from the message that asked for the work**, to whoever sent that, also when another thread goes on
//! with the spawn. The index finds the reports that are ready; what became of each is in the journal of the one who is
//! owed it (`receipts.rs`).
//!
//! **No report starts a CLI**, so only a thread with an open assignment is given any.

use super::state::{Debt, Fact, Message, State};
use super::thread::Thread;
use super::waits::is_of_wait;
use super::{Daemon, Shared};
use crate::wire::{Status, ThreadState};
use serde_json::json;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::io;

/// In one message.
const MOST_REPORTS: usize = 32;
/// Of the whole message.
pub const LONGEST: usize = 64 << 10;
/// Of why one failed.
const LONGEST_REASON: usize = 1 << 10;

/// A report that a thread was ever owed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owed {
    pub debt: Debt,
    /// Absent while its assignment is open.
    pub ready_ms: Option<u64>,
}

/// The reports that a thread is given now. Once one was ready before it became idle, it gets all that are; otherwise it
/// waits for all of them, so that it isn't started for each.
fn due(state: &State, owed: &[Owed]) -> Vec<Debt> {
    let Some(idle_since) = state.idle_since() else {
        return Vec::new();
    };
    let receipts = &state.receipts;
    if receipts.open_intents().next().is_some() {
        return Vec::new();
    }
    let held: Vec<_> = owed
        .iter()
        .filter(|it| receipts.is_held(&it.debt))
        .collect();
    let mut ready: Vec<_> = held
        .iter()
        .filter_map(|it| Some((it.ready_ms?, &it.debt)))
        .collect();
    let waited_for = ready.iter().any(|(at, _)| *at <= idle_since);
    if !waited_for && ready.len() < held.len() {
        return Vec::new();
    }
    ready.sort();
    let ready = ready.into_iter().take(MOST_REPORTS);
    ready.map(|(_, debt)| debt.clone()).collect()
}

/// One report in a message.
struct Part {
    head: String,
    body: String,
    /// What prints all of it.
    command: String,
}

impl Part {
    fn new(debt: &Debt, state: io::Result<Box<ThreadState>>, may_have_arrived: bool) -> Self {
        let spawn = &debt.spawn;
        let command = debt.show_command();
        let (mut head, body) = match state {
            Err(error) => {
                let head = format!("## {spawn}\nIts report can't be read now: {error}");
                (format!("{head}\nTo try again: {command}"), String::new())
            }
            Ok(state) => (head_of(spawn, &state), body_of(*state)),
        };
        if may_have_arrived {
            head +=
                "\nYou may have had this report before: nobody could tell whether it reached you.";
        }
        Self {
            head,
            body,
            command,
        }
    }

    /// Without the body, and as if that had to be cut.
    fn length(&self) -> usize {
        self.head.len() + self.cut_note().len() + 6
    }

    fn cut_note(&self) -> String {
        format!("[Cut here. All of it: {}]", self.command)
    }

    fn text(&self, room: usize) -> String {
        let Self { head, body, .. } = self;
        match body.len() {
            0 => head.clone(),
            length if length <= room => format!("{head}\n\n{body}"),
            _ => {
                let kept = &body[..body.floor_char_boundary(room)];
                format!("{head}\n\n{kept}\n\n{}", self.cut_note())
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
            "[Meridian] Reports of {} spawns that you started.",
            parts.len()
        ),
    };
    let running = match running {
        [] => String::new(),
        running => format!(
            "\n\nStill running: {}. What you are still owed comes to you by itself: end your turn instead of waiting for it \
             or asking how it stands.",
            running.join(", ")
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
            for (recipient, it) in thread.borrow().reports_owed() {
                owed.entry(recipient).or_default().push(it);
            }
        }
        owed
    }

    /// Every report that a thread was ever owed.
    fn owed_to(&self, recipient: &str, in_memory: Option<Vec<Owed>>) -> io::Result<Vec<Owed>> {
        let indexed = self.index.owed_to(recipient)?.into_iter();
        let all = indexed.chain(in_memory.into_iter().flatten());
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
        Ok(held(state, &self.all_owed_to(&state.handle)?))
    }

    /// Every report that this thread was ever owed.
    pub fn all_owed_to(&self, handle: &str) -> io::Result<Vec<Owed>> {
        self.owed_to(handle, self.owed_in_memory().remove(handle))
    }

    /// Everything that follows from how things stand. Called after any change. It goes by no change in particular, so the
    /// next call also does what an earlier one couldn't write.
    pub fn follow_up(&self) {
        let failed = Cell::new(false);
        let note = |handle: &str, done: io::Result<()>| {
            if let Err(error) = &done {
                failed.set(true);
                if !self.unwritten.get() {
                    super::daemon_log!("can't write what became of {handle}: {error}");
                }
            }
            done.is_ok()
        };
        let act = |thread: &Shared, act: &dyn Fn(&mut Thread) -> io::Result<()>| {
            let mut thread = thread.borrow_mut();
            let done = act(&mut thread);
            note(&thread.handle, done)
        };
        for thread in self.in_memory() {
            if thread.borrow().is_unindexed() {
                act(&thread, &Thread::index_again);
            }
            let lost = self.lost_waits(&thread.borrow().state);
            for id in lost {
                act(&thread, &|it| {
                    it.record(vec![Fact::ReportsLost { id: id.clone() }])
                });
            }
        }
        // The end of one may be what another waits for.
        let mut more = true;
        while std::mem::take(&mut more) {
            let mut in_memory = self.owed_in_memory();
            for thread in self.in_memory() {
                let ending = {
                    let thread = thread.borrow();
                    let state = &thread.state;
                    if thread.behind
                        || state.process.execution.is_some()
                        || state.open_assignment().is_none()
                    {
                        continue;
                    }
                    let owed = self.owed_to(&thread.handle, in_memory.remove(&thread.handle));
                    match owed {
                        Ok(owed) => state.ending(&held(state, &owed)),
                        Err(error) => {
                            note(&thread.handle, Err(error));
                            continue;
                        }
                    }
                };
                if let Some((outcome, reason)) = ending {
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
        for thread in self.in_memory() {
            let covers = thread.borrow().state.cancel.clone();
            if covers.is_some_and(|covers| !covers.iter().any(|it| self.is_running(&it.0, it.1))) {
                act(&thread, &|it| it.record(vec![Fact::CancelCompleted]));
            }
        }
        if self
            .in_memory()
            .iter()
            .any(|it| !it.borrow().permissions().is_empty())
        {
            for thread in self.in_memory() {
                let given = self.give_permissions(&thread);
                note(&thread.borrow().handle, given);
            }
        }
        for thread in self.in_memory() {
            if thread.borrow().state.held.is_any_waiting() {
                let given = self.give_held(&thread);
                note(&thread.borrow().handle, given);
            }
        }
        let mut in_memory = self.owed_in_memory();
        for thread in self.in_memory() {
            let handle = thread.borrow().handle.clone();
            let given = self.give_reports(&thread, in_memory.remove(&handle));
            note(&handle, given);
        }
        self.unwritten.set(failed.get());
    }

    /// An open `spawn wait` for one of them gets them instead.
    fn give_reports(&self, thread: &Shared, in_memory: Option<Vec<Owed>>) -> io::Result<()> {
        let (reports, text) = {
            let thread = thread.borrow();
            let state = &thread.state;
            if thread.behind || state.idle_since().is_none() {
                return Ok(());
            }
            let owed = self.owed_to(&thread.handle, in_memory)?;
            let reports = due(state, &owed);
            let is_waited_for = owed.iter().any(|it| {
                state.receipts.is_free(&it.debt)
                    && self.waits.is_waited_for(&thread.handle, &it.debt)
            });
            // Two programs in one conversation write over each other.
            if reports.is_empty() || is_waited_for || !self.conflicts(&thread.handle).is_empty() {
                return Ok(());
            }
            let parts: Vec<_> = reports
                .iter()
                .map(|debt| {
                    let may_have_arrived = state.receipts.may_have_arrived(debt);
                    Part::new(debt, self.report_of(debt), may_have_arrived)
                })
                .collect();
            let open = owed.into_iter().filter(|it| it.ready_ms.is_none());
            let open: Vec<_> = open.map(|it| it.debt).collect();
            (reports, put_together(&parts, &Debt::spawns(&open)))
        };
        let mut thread = thread.borrow_mut();
        let id = thread.state.next_id();
        thread.record(vec![Fact::Message(Message::of_reports(id, reports, text))])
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

    /// Answers to a `spawn wait` that were given by a daemon or a connection that is gone.
    fn lost_waits(&self, state: &State) -> Vec<String> {
        let open = state.receipts.open_intents();
        let lost = open.filter(|it| is_of_wait(it) && !self.waits.is_open(&state.handle, it));
        lost.map(str::to_owned).collect()
    }
}

fn held(state: &State, owed: &[Owed]) -> Vec<Debt> {
    let debts = owed.iter().map(|it| &it.debt);
    debts
        .filter(|it| state.receipts.is_held(it))
        .cloned()
        .collect()
}
