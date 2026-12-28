//! What a spawn asks permission for, and who decides: its parent, or else the person.
//!
//! **Only an agent that could do the same itself, unasked, decides for another** ([`may_allow`]). Everything
//! else is for the person, who sees it in `spawn list`, `live`, `spawn show` and `attach`.
//!
//! **Nobody owes a request.** An answer or [`super::process`]'s limit ends it, so a notice that was lost isn't given
//! again. The parent is told of each once: by a message, or by the answer to a `spawn wait`.
//!
//! **A request goes by its process and its line in that process's log** ([`Permission::id`]). A harness may give its
//! own ID again.

use super::process::ANSWER_LIMIT_MS;
use super::requests::{Asked, invalid};
use super::state::{Ask, Fact, Message, Recipe};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::refused;
use crate::wire::{ClientResponse, CommandKind, Permission, utc};
use meridian_engine::adapter::may_hold_back;
use std::io;

/// Of what one is asked for.
const LONGEST_DETAIL: usize = 4 << 10;

/// The answer of whoever decides.
pub struct Decision {
    pub handle: String,
    pub id: String,
    pub allow: bool,
    pub message: Option<String>,
}

fn text_of(asks: &[(String, Permission)]) -> String {
    let mut text = "[Meridian] A spawn of yours asks for permission. Decide as you would for a step of your own."
        .to_owned();
    for (
        spawn,
        Permission {
            id,
            tool,
            detail,
            opened_ms,
            ..
        },
    ) in asks.iter().map(|(spawn, it)| (spawn, it))
    {
        let mut detail = detail.to_string();
        if detail.len() > LONGEST_DETAIL {
            detail.truncate(detail.floor_char_boundary(LONGEST_DETAIL));
            detail += &format!("… [cut here. All of it: meridian-next spawn show {spawn}]");
        }
        let until = utc(opened_ms + ANSWER_LIMIT_MS);
        text += &format!(
            "\n\n## {spawn} asks to use {tool}\n{detail}\nmeridian-next spawn answer {spawn} {id} --allow\n\
             meridian-next spawn answer {spawn} {id} --deny \"<why>\"\nUnanswered, it is declined at {until}."
        );
    }
    text
}

/// Whether an agent whose CLI was started like this may allow what this spawn asks for: only what it could do itself,
/// with nobody asked. That a CLI never asks isn't enough. It may refuse instead, and its agent must not get
/// a spawn to do what is outside its own limits.
fn may_allow(parent: &Recipe, spawn: &Thread) -> bool {
    let own = &parent.limits;
    let its = spawn.state.process.limits();
    let is_within = its
        .is_some_and(|its| own.sandbox >= its.sandbox && its.workspace.starts_with(&own.workspace));
    is_within && !may_hold_back(parent.harness, &parent.args)
}

impl Daemon {
    fn may_agent_allow(&self, agent: &str, spawn: &Thread) -> io::Result<bool> {
        let agent = self.thread(agent)?;
        let agent = agent.borrow();
        let recipe = agent.state.process.recipe();
        Ok(recipe.is_some_and(|it| may_allow(it, spawn)))
    }

    /// What an agent is to decide of this spawn's requests: those of its own spawns that it could do itself.
    pub fn to_decide(&self, agent: &str, spawn: &Thread) -> io::Result<Vec<Permission>> {
        let open = spawn.permissions();
        let is_its = !open.is_empty() && spawn.state.parent.as_deref() == Some(agent);
        match is_its && self.may_agent_allow(agent, spawn)? {
            true => Ok(open.to_vec()),
            false => Ok(Vec::new()),
        }
    }

    /// Whether whoever asks this may answer for a spawn that is theirs.
    pub fn must_decide(&self, asked: &Asked, spawn: &Thread) -> io::Result<()> {
        // Another machine has looked at its own agents.
        if asked.caller.is_owner() || asked.caller.machine.is_some() {
            return Ok(());
        }
        let agent = asked.caller.handle();
        let may_allow = agent
            .map(|it| self.may_agent_allow(it, spawn))
            .transpose()?;
        match may_allow {
            Some(true) => Ok(()),
            _ => Err(refused(format!(
                "what {} asks for is for the person to allow: this session might have to ask for it itself. They answer \
                 with `meridian-next spawn answer` or `attach`, and unanswered it is declined after 4 minutes",
                spawn.handle
            ))),
        }
    }

    pub fn decide(
        &self,
        asked: &Asked,
        spawn: &Shared,
        decision: Decision,
    ) -> io::Result<ClientResponse> {
        let mut spawn = spawn.borrow_mut();
        self.must_decide(asked, &spawn)?;
        let Decision {
            handle,
            id,
            allow,
            message,
        } = decision;
        let mut open = spawn.state.process.permissions.iter();
        let request = open.find(|it| it.id == id).ok_or_else(|| {
            invalid(format!(
                "{handle} has no open permission request {id}. One is over once it was answered, or after 4 minutes: \
                 `meridian-next spawn show {handle}` shows what it asks for now"
            ))
        })?;
        let command = CommandKind::Answer {
            request_id: request.harness_id.clone(),
            allow,
            message,
        };
        let done = ClientResponse::Done;
        spawn.record_request(vec![Fact::Command { command }], asked.record(&done)?)?;
        Ok(done)
    }

    /// Tell a thread that works on something what its spawns ask for. One that is busy reads it in its running
    /// execution, and an idle one begins another.
    ///
    /// Only while its shim is there, so that nothing waits on the way: the request may be over before that is back.
    pub fn give_permissions(&self, thread: &Shared) -> io::Result<()> {
        let asks = {
            let thread = thread.borrow();
            let state = &thread.state;
            let process = &state.process;
            let Some(assignment) = state.open_assignment() else {
                return Ok(());
            };
            let is_there = thread.connections.contains_key(&process.proc_num) && !thread.behind;
            if !is_there || process.exit.is_some() || state.is_closing(process) {
                return Ok(());
            }
            let mut asks = Vec::new();
            for spawn in self.in_memory() {
                let spawn = spawn.borrow();
                if self.waits.is_waited_on(&thread.handle, &spawn.handle) {
                    continue;
                }
                let new = self.to_decide(&thread.handle, &spawn)?.into_iter();
                let new = new.filter(|it| !assignment.is_told_of(&spawn.handle, &it.id));
                asks.extend(new.map(|it| (spawn.handle.clone(), it)));
            }
            if asks.is_empty() || !self.conflicts(&thread.handle).is_empty() {
                return Ok(());
            }
            asks
        };
        let mut thread = thread.borrow_mut();
        let id = thread.state.next_id();
        let text = text_of(&asks);
        let message = Message::of_permissions(id, asks_of(&asks), text);
        thread.record(vec![Fact::Message(message)])
    }
}

pub fn asks_of(asks: &[(String, Permission)]) -> Vec<Ask> {
    let asks = asks.iter().map(|(spawn, it)| Ask {
        spawn: spawn.clone(),
        id: it.id.clone(),
    });
    asks.collect()
}
