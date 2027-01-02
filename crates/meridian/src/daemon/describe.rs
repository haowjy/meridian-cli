//! How a thread stands, as it is said to whoever reads it. **[`Daemon::describe`] is the only way out**: what hasn't
//! reached a thread isn't for everybody.

use super::room::Rest;
use super::state::Debt;
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::Caller;
use crate::wire::{Awaited, HeldUp, Status, ThreadState};
use std::io;

/// For whom it is said how a thread stands. What hasn't reached it isn't for everybody ([`Daemon::withhold`]).
#[derive(Clone, Copy)]
pub enum Reader<'a> {
    Caller(&'a Caller),
    /// The machine that has it run here, which looks itself at who asks.
    Asker,
    /// A new session that is told of it. What that may read isn't known yet, so it is what everybody may.
    Successor,
}

impl Daemon {
    pub fn describe(
        &self,
        thread: &Shared,
        assignment: Option<&str>,
        reader: Reader,
    ) -> io::Result<Box<ThreadState>> {
        let project = self.project_of(thread).ok();
        let thread = thread.borrow();
        let rest = match reader {
            Reader::Caller(caller) => Rest::of(caller),
            Reader::Asker | Reader::Successor => Rest::Nowhere,
        };
        let mut state = self.stands(&thread, assignment, rest)?;
        state.work = state.work.map(|folder| match &project {
            Some(project) => project.name_of_work(&folder),
            None => folder,
        });
        self.withhold(&thread, &mut state, reader)?;
        if let Reader::Caller(caller) = reader {
            let debt = Debt {
                spawn: thread.handle.clone(),
                assignment: state.assignment.clone(),
            };
            state.may_not_have_arrived = self.is_unsure_of(caller, |it| *it == debt);
        }
        self.last_told.update(|it| it + 1);
        state.sequence = Some(self.last_told.get());
        Ok(state)
    }

    /// The only way out for text that hasn't arrived, held or sent: nobody reads any but the thread itself, those above
    /// it, the person, and whoever sent it.
    fn withhold(&self, thread: &Thread, state: &mut ThreadState, reader: Reader) -> io::Result<()> {
        let caller = match reader {
            Reader::Caller(caller) => caller,
            Reader::Asker => return Ok(()),
            Reader::Successor => {
                state.held.clear();
                state.undelivered.clear();
                return Ok(());
            }
        };
        if state.held.is_empty() && state.undelivered.is_empty() {
            return Ok(());
        }
        let is_own = self.is_own(caller, &thread.handle)?;
        let mut key = caller.key();
        if let Some(remote) = thread.state.process.remote()
            && caller.machine.is_none()
        {
            // That machine knows whoever is above it as the one that started it.
            let who = match is_own && !caller.is_owner() {
                true => &remote.asked.who,
                false => &caller.who,
            };
            key = format!("{}/{}", self.own_id(), who.key());
        }
        let may_read_all = is_own || caller.handle() == Some(&thread.handle);
        let may_read = |from: &String| may_read_all || *from == key;
        state.undelivered.retain(|it| may_read(&it.from));
        state.held.retain(|it| may_read(&it.from));
        // Once it is over, only a command on its own machine goes on with it.
        let is_elsewhere = caller.machine.is_some() || thread.state.process.remote().is_some();
        let can_wake = match self.held_up(thread) {
            Some(HeldUp::OpenTwice) => false,
            // Only its person continues a chat.
            Some(HeldUp::NotOpen) => !(state.ended && is_elsewhere) && !thread.state.is_chat(),
            Some(HeldUp::NotWithThisCli) => false,
            Some(
                HeldUp::NoClient
                | HeldUp::WaitsForPerson
                | HeldUp::RequestOpen
                | HeldUp::OnlyWithPrompts,
            )
            | None => true,
        };
        let waits_for_person = self.held_up(thread).is_some_and(HeldUp::is_for_a_prompt);
        for it in &mut state.held {
            // It goes along with the prompt already, and nothing else brings it.
            let can_wake = can_wake && !(waits_for_person && it.goes_along);
            let is_senders = caller.is_owner() || it.from == key;
            it.may_wake = can_wake && is_senders && thread.state.held.named(&it.id).is_some();
        }
        Ok(())
    }

    /// With all that hasn't arrived, so not to be shown to anybody ([`Self::describe`]).
    pub fn stands(
        &self,
        thread: &Thread,
        assignment: Option<&str>,
        rest: Rest,
    ) -> io::Result<Box<ThreadState>> {
        if let Some(id) = assignment
            && let Some(state) = thread.left_behind(id)?
        {
            return Ok(state);
        }
        let handle = &thread.handle;
        let mut state = thread.describe(assignment, &self.holds(&thread.state)?, rest)?;
        state.conflicted_with = self.conflicts(handle);
        let is_in_chat = self.shown_in(handle).is_some();
        for it in &mut state.held {
            it.goes_along &= is_in_chat;
        }
        state.chat_reports = self.chat_reports(thread)?;
        let receipts = &thread.state.receipts;
        let mut in_question = self.in_question(thread);
        in_question.retain(|it| receipts.is_free(it) && receipts.keeps_open(it));
        state
            .uncertain_reports
            .extend(in_question.iter().map(Awaited::from));
        if let Some(covers) = &thread.state.cancel {
            // Its own may be gone, while it still waits for one below it, perhaps one on a machine that is away.
            let left = covers.iter().filter(|it| it.0 != *handle);
            let left = left.filter(|(it, proc_num)| self.is_running(it, *proc_num));
            state.waiting_for = left.map(|it| it.0.clone()).collect();
        }
        self.describe_there(thread, &mut state)?;
        if thread.state.is_chat() {
            // Whichever TUI shows it, or none, though its own may run on elsewhere.
            if !self.open_in(handle).is_empty() {
                if thread.state.process.ended.is_some() {
                    state.reason = None;
                }
                (state.status, state.ended) = (Status::Running, false);
                (state.exit_code, state.exit_signal) = (None, None);
            } else {
                let runs = thread.state.process.ended.is_none();
                if runs {
                    (state.status, state.reason, state.ended) = (Status::Ok, None, true);
                    (state.exit_code, state.exit_signal) = (None, None);
                }
                let shown = thread.state.process.shown.as_ref();
                let shown = shown.filter(|_| runs || thread.state.native_id.is_none());
                state.moved_to = shown.map(|it| it.thread.clone());
            }
        }
        Ok(Box::new(state))
    }
}
