//! What is done to a running thread, and who may do it: to interrupt it, to cancel it, or to let it finish without its
//! own spawns.

use super::requests::{Asked, invalid};
use super::state::{Fact, Rearm};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::{Authority, Caller};
use crate::wire::ClientResponse;
use std::io;

/// Without `--long`: before a prompt cache of five minutes expires.
const ASKED_AFTER: u64 = 270;
/// Of why it stays open.
const LONGEST_REASON: usize = 4 << 10;

impl Daemon {
    pub fn is_own(&self, caller: &Caller, handle: &str) -> io::Result<bool> {
        Ok(caller.is_owner() || self.is_below(handle, &caller.key())?)
    }

    /// A running thread, within the caller's limits.
    pub fn controlled(&self, asked: &Asked, handle: &str) -> io::Result<Shared> {
        let thread = self.thread(handle)?;
        may_control(&asked.caller, &thread.borrow())?;
        if thread.borrow().state.process.ended.is_some() {
            return Err(invalid(format!("{handle} isn't running")));
        }
        Ok(thread)
    }

    pub fn interrupt(&self, asked: &Asked, handle: &str) -> io::Result<ClientResponse> {
        let thread = self.controlled(asked, handle)?;
        let done = ClientResponse::Done;
        {
            let mut thread = thread.borrow_mut();
            // A chat has none, and is its person's to interrupt.
            if thread.state.open_assignment().is_none()
                || thread.state.is_closing(&thread.state.process)
            {
                return Err(invalid(format!("{handle} has nothing left to interrupt")));
            }
            let fact = match thread.state.interrupt_target() {
                Some(command) => Fact::Command { command },
                None => Fact::AssignmentInterrupted,
            };
            thread.record_request(vec![fact], asked.record(&done)?)?;
        }
        self.follow_up();
        Ok(done)
    }

    /// One line, in this thread's journal, covers every process of it and of all below it.
    pub fn cancel(&self, handle: &str, asked: Option<&Asked>) -> io::Result<()> {
        let target = self.thread(handle)?;
        let mut covers = Vec::new();
        for thread in self.in_memory() {
            let thread = thread.borrow();
            let runs = thread.state.process.ended.is_none();
            if runs && (thread.handle == handle || self.is_below(&thread.handle, handle)?) {
                covers.push((thread.handle.clone(), thread.state.process.proc_num));
            }
        }
        if covers.is_empty() {
            return Ok(());
        }
        let record = asked
            .map(|it| it.record(&ClientResponse::Done))
            .transpose()?;
        let covered = covers.clone();
        target
            .borrow_mut()
            .record_request(vec![Fact::CancelRequested { covers }], record.flatten())?;
        self.mark_cancelled(&covered);
        Ok(())
    }

    /// `spawn done`: a thread may say it of itself.
    pub fn waive(&self, asked: &Asked, handle: &str) -> io::Result<ClientResponse> {
        let thread = self.thread(handle)?;
        may_control(&asked.caller, &thread.borrow())?;
        if thread.borrow().state.open_assignment().is_none() {
            return Err(invalid(format!("{handle} has no open assignment")));
        }
        // First, so that a crash in between leaves the assignment open, and doing it again finishes it. What the
        // thread is owed by a spawn that is another's by now is only let go of: that one works for the other.
        for spawn in self.running_below(handle) {
            self.cancel(&spawn, None)?;
        }
        let done = ClientResponse::Done;
        let record = asked.record(&done)?;
        let debts = self.holds(&thread.borrow().state)?;
        thread
            .borrow_mut()
            .record_request(vec![Fact::AssignmentWaived { debts }], record)?;
        self.follow_up();
        Ok(done)
    }

    /// `spawn rearm`: its assignment stays open past the end of its turn, until the agent is asked about it, or says or is
    /// told that it is over.
    pub fn rearm(
        &self,
        asked: &Asked,
        handle: &str,
        reason: &str,
        long: bool,
    ) -> io::Result<ClientResponse> {
        let reason = reason.trim();
        if reason.len() > LONGEST_REASON {
            return Err(invalid(format!(
                "say why it stays open in {LONGEST_REASON} bytes at most"
            )));
        }
        let reason = match reason {
            "" => "something not named",
            _ => reason,
        };
        let thread = self.controlled(asked, handle)?;
        let is_open = {
            let state = &thread.borrow().state;
            state.open_assignment().is_some() && !state.is_closing(&state.process)
        };
        if !is_open {
            return Err(invalid(format!(
                "{handle} has no open assignment. Only a spawn can stay open, and only before its turn has ended"
            )));
        }
        let config = self.project_of(&thread)?.config;
        let limit = config.effective_config.timeouts.child_idle_seconds;
        let rearm = Rearm {
            reason: reason.to_owned(),
            idle_seconds: if long { limit } else { limit.min(ASKED_AFTER) },
        };
        let done = ClientResponse::Done;
        let kept_open = Fact::AssignmentKeptOpen { rearm: Some(rearm) };
        let record = asked.record(&done)?;
        thread
            .borrow_mut()
            .record_request(vec![kept_open], record)?;
        self.follow_up();
        Ok(done)
    }
}

/// A running process can be told what to do only by whoever could have started it as it runs.
pub fn may_control(caller: &Caller, thread: &Thread) -> io::Result<()> {
    let process = &thread.state.process;
    let Some(limits) = thread.state.limits().filter(|_| process.ended.is_none()) else {
        return Ok(());
    };
    // The machine that it was started for knows the limits of its agents, and has looked at them. This one's stay.
    if let (Authority::Stranger, Some(machine)) = (&caller.authority, &caller.machine)
        && let Some(started_for) = thread.state.runs_for(process.proc_num)
        && started_for.machine == machine.machine_id
    {
        return Ok(());
    }
    caller.may_control(limits)
}
