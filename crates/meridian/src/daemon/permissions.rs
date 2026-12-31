//! What a spawn asks permission for. Only the person who is attached to it decides (`thread.answer` is the owner's alone
//! in `registry.rs`), and only the person is told ([`keep_from_agents`], [`is_kept_from`]).
//!
//! **A request waits for as long as somebody is attached who can answer it, and is declined once nobody has been for
//! [`COMING_BACK`]** ([`Daemon::declines_at`]). Whoever may have been attached before the daemon was started has as long
//! from when it began to take clients.
//!
//! **A request goes by its process and its line in that process's log** ([`Permission::id`]). A harness may give its
//! own ID again.

use super::control::may_control;
use super::remote::Via;
use super::requests::{Asked, invalid};
use super::state::Fact;
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::registry::lookup;
use crate::wire::{ClientResponse, CommandKind, Permission, ThreadState, op};
use serde_json::Value;
use std::io;
use std::time::Duration;
use tokio::time::Instant;

/// How long somebody whose connection broke off has to attach again.
const COMING_BACK: Duration = Duration::from_secs(5);

/// To the agent.
const NOBODY_THERE: &str = "No person is attached to this session to decide, so this was declined. Asking again won't \
                            change that. Do what you can without it, and say in your answer what was refused.";

/// Of each text in a refused tool's arguments.
const SHORT_CHARS: usize = 200;

/// Who is attached to a thread and can answer what it asks for. Nothing of it is on disk.
#[derive(Default)]
pub struct Attendance {
    count: usize,
    left: Option<Instant>,
}

/// One who is attached and says so, until this is dropped, which mustn't be while the thread is borrowed.
pub struct Attending {
    thread: Shared,
    counts: bool,
}

impl Attending {
    pub fn new(thread: &Shared) -> Self {
        Self {
            thread: thread.clone(),
            counts: false,
        }
    }

    fn set(&mut self, counts: bool) {
        if std::mem::replace(&mut self.counts, counts) == counts {
            return;
        }
        let mut thread = self.thread.borrow_mut();
        let attendance = &mut thread.attendance;
        if counts {
            attendance.count += 1;
        } else {
            attendance.count -= 1;
            attendance.left = Some(Instant::now());
        }
        thread.wake();
    }
}

impl Drop for Attending {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// Of all that is said to an agent here, whichever machine it comes from: it could only look for a way around what it may
/// not answer. One on another machine is left to that one's daemon, whose person has to see the request.
pub fn keep_from_agents(asked: &Asked, response: &mut ClientResponse) {
    if asked.caller.is_owner() || !matches!(asked.via, Via::Local) {
        return;
    }
    let clear = |thread: &mut ThreadState| {
        thread.permissions.clear();
        thread.refusals.clear();
    };
    match response {
        ClientResponse::Thread(thread) => clear(thread),
        ClientResponse::Waited { thread, also, .. } => {
            let all = std::iter::once(&mut **thread).chain(also);
            all.for_each(clear);
        }
        ClientResponse::Threads(list) => {
            let all = list.threads.iter_mut();
            all.for_each(|it| it.waiting_permission = false);
        }
        _ => {}
    }
}

/// Whether a line of a thread's log says that it asks, or asked, for a permission, and an agent would read it.
pub fn is_kept_from(asked: &Asked, line: &Value) -> bool {
    let event = &line["event"];
    let kind = event["type"].as_str().unwrap_or_default();
    let is_waiting = kind == "phase" && event["phase"] == "waiting";
    !asked.caller.is_owner() && (is_waiting || kind.starts_with("permission."))
}

/// Enough of a tool's arguments to know them by, for a refusal that is kept as long as its assignment.
pub fn shortened(mut detail: Value) -> Value {
    match &mut detail {
        Value::String(text) => {
            if let Some((end, _)) = text.char_indices().nth(SHORT_CHARS) {
                text.truncate(end);
                text.push('…');
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|it| *it = shortened(it.take())),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|it| *it = shortened(it.take())),
        _ => {}
    }
    detail
}

/// The person's answer.
pub struct Decision {
    pub handle: String,
    pub id: String,
    pub allow: bool,
    pub message: Option<String>,
}

impl Daemon {
    /// When what the thread asks for is declined. Never, while somebody is there to decide.
    fn declines_at(&self, thread: &Thread) -> Option<Instant> {
        if thread.state.process.permissions.is_empty() {
            return None;
        }
        let Attendance { count, left } = thread.attendance;
        let begun = self.takes_clients_since.get();
        let nobody_since = left.map_or(begun, |it| it.max(begun));
        (count == 0).then(|| nobody_since + COMING_BACK)
    }

    /// Declines all that is open if it is time to, or says when that will be. Nothing may `await` in here: whoever attaches
    /// meanwhile would come too late.
    pub fn decline_unattended(&self, thread: &Shared) -> io::Result<Option<Instant>> {
        let mut thread = thread.borrow_mut();
        let at = self.declines_at(&thread);
        if at.is_none_or(|at| Instant::now() < at) {
            return Ok(at);
        }
        let open = thread.state.process.permissions.iter();
        let declined = open.map(|request| Fact::Command {
            command: CommandKind::Answer {
                request_id: request.harness_id.clone(),
                allow: false,
                message: Some(NOBODY_THERE.to_owned()),
                unattended: true,
            },
        });
        let declined = declined.collect();
        thread.record(declined)?;
        Ok(None)
    }

    /// They count for as long as `thread.answer` would be taken from them.
    pub fn attend(&self, asked: &Asked, attending: &mut Attending) {
        let answer = lookup(op::Answer).expect("it has a row");
        let caller = self.identify(&asked.via, &asked.origin, answer);
        let may_answer = caller.is_ok_and(|caller| {
            let policy = answer.caller_policy;
            let is_let = policy.check(&caller, asked.target.as_deref(), false, |_| Ok(false));
            is_let.is_ok() && may_control(&caller, &attending.thread.borrow()).is_ok()
        });
        attending.set(may_answer);
    }

    pub fn decide(
        &self,
        asked: &Asked,
        spawn: &Shared,
        decision: Decision,
    ) -> io::Result<ClientResponse> {
        let mut spawn = spawn.borrow_mut();
        let Decision {
            handle,
            id,
            allow,
            message,
        } = decision;
        let mut open = spawn.state.process.permissions.iter();
        let request = open.find(|it: &&Permission| it.id == id).ok_or_else(|| {
            invalid(format!(
                "{handle} has no open permission request {id}. It was answered already, or withdrawn, or declined while \
                 nobody was attached"
            ))
        })?;
        let command = CommandKind::Answer {
            request_id: request.harness_id.clone(),
            allow,
            message,
            unattended: false,
        };
        let done = ClientResponse::Done;
        spawn.record_request(vec![Fact::Command { command }], asked.record(&done)?)?;
        Ok(done)
    }
}
