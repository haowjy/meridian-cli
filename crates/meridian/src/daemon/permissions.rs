//! What a spawn asks permission for, and who decides: its parent, or else the person.
//!
//! **Only an agent that could do the same itself, unasked, decides for another** ([`may_allow`]). Everything
//! else is for the person, who sees it in `spawn list`, `live`, `spawn show` and `attach`.
//!
//! **Nobody owes a request.** An answer or [`super::process`]'s limit ends it, so a notice that may have arrived isn't
//! given again. The parent is told of each once ([`Told`]): by a message, or by the answer to a `spawn wait`.
//!
//! **A request goes by its process and its line in that process's log** ([`Permission::id`]). A harness may give its
//! own ID again.

use super::openings::{Opening, Taker};
use super::process::ANSWER_LIMIT_MS;
use super::requests::{Asked, invalid};
use super::state::{Ask, Fact, ProcessState, Recipe};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::{Audience, refused};
use crate::wire::{ClientResponse, CommandKind, Permission, now_ms, utc};
use meridian_engine::adapter::may_hold_back;
use std::collections::BTreeMap;
use std::io;

/// Of what one is asked for.
const LONGEST_DETAIL: usize = 4 << 10;

/// The requests that a thread was told of, across all of its processes and assignments, and by which message. One that
/// certainly didn't arrive has told it nothing.
#[derive(Debug, Default)]
pub struct Told(BTreeMap<Ask, Option<String>>);

impl Told {
    /// Without a message, it is certain that it knows.
    pub fn tell(&mut self, by: Option<&str>, asks: Vec<Ask>) {
        let asks = asks.into_iter().map(|it| (it, by.map(str::to_owned)));
        self.0.extend(asks);
    }

    pub fn take_back(&mut self, by: &str) {
        self.0.retain(|_, it| it.as_deref() != Some(by));
    }
}

/// The answer of whoever decides.
pub struct Decision {
    pub handle: String,
    pub id: String,
    pub allow: bool,
    pub message: Option<String>,
}

pub fn text_of(asks: &[(String, Permission)]) -> String {
    let mut text = "[Meridian] A spawn of yours asks for permission. Decide as you would for a step of your own."
        .to_owned();
    let program = Audience::Agent.program();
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
            detail += &format!("… [cut here. All of it: {program} spawn show {spawn}]");
        }
        let until = utc(opened_ms + ANSWER_LIMIT_MS);
        text += &format!(
            "\n\n## {spawn} asks to use {tool}\n{detail}\n{program} spawn answer {spawn} {id} --allow\n\
             {program} spawn answer {spawn} {id} --deny \"<why>\"\nUnanswered, it is declined at {until}."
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
    // What is allowed may leave the spawn's sandbox, and with it one that the parent is kept in.
    let is_within = its.is_some_and(|its| !own.sandbox().is_limited() && own.cover(its));
    is_within && !may_hold_back(parent.harness, &parent.args)
}

impl Daemon {
    /// Its conversation may be shown by another process than its own last one, and a call may come from one that has
    /// left it. So each of them must be one that could do it.
    fn may_agent_allow(&self, agent: &str, spawn: &Thread) -> io::Result<bool> {
        let may_allow = |process: &ProcessState| {
            let recipe = process.recipe();
            recipe.is_some_and(|it| may_allow(it, spawn))
        };
        if !may_allow(&self.thread(agent)?.borrow().state.process) {
            return Ok(false);
        }
        let threads = self.threads.borrow();
        let has_it = |it: &&ProcessState| it.held.iter().any(|it| it.thread == agent);
        let may_all = |it: &Shared| it.borrow().state.running().filter(has_it).all(may_allow);
        Ok(threads.values().all(may_all))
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
                 with `{} spawn answer` or `attach`, and unanswered it is declined after 4 minutes",
                spawn.handle,
                Audience::Person.program()
            ))),
        }
    }

    pub fn decide(
        &self,
        asked: &Asked,
        spawn: &Shared,
        decision: Decision,
    ) -> io::Result<ClientResponse> {
        // It looks at every thread, so none may be borrowed to change it yet.
        self.must_decide(asked, &spawn.borrow())?;
        let mut spawn = spawn.borrow_mut();
        let Decision {
            handle,
            id,
            allow,
            message,
        } = decision;
        let mut open = spawn.state.process.permissions.iter();
        // One that nobody answered in time may still be there: its shim can be away, or paused.
        let is_open = |it: &&Permission| it.id == id && now_ms() < it.opened_ms + ANSWER_LIMIT_MS;
        let request = open.find(is_open).ok_or_else(|| {
            invalid(format!(
                "{handle} has no open permission request {id}. One is over once it was answered, or after 4 minutes: \
                 `{} spawn show {handle}` shows what it asks for now",
                asked.caller.program()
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

    /// What a thread that works on something is to be told that its spawns ask for. One that is busy reads it in its
    /// running execution, and an idle one begins another. `asking` are the threads with an open request.
    ///
    /// A spawn only while its shim is there, so that nothing waits on the way: the request may be over before that is
    /// back.
    pub fn next_asks(
        &self,
        thread: &Thread,
        opening: &Opening,
        asking: &[Shared],
    ) -> io::Result<Vec<(String, Permission)>> {
        if opening.taker == Taker::Spawn && !thread.connections.contains_key(&opening.process.1) {
            return Ok(Vec::new());
        }
        let mut asks = Vec::new();
        for spawn in asking {
            let spawn = spawn.borrow();
            if self.waits.is_waited_on(&thread.handle, &spawn.handle) {
                continue;
            }
            let new = self.to_decide(&thread.handle, &spawn)?.into_iter();
            let new = new.map(|it| (spawn.handle.clone(), it));
            asks.extend(new.filter(|it| !thread.state.told.0.contains_key(&ask_of(it))));
        }
        Ok(asks)
    }
}

pub fn asks_of(asks: &[(String, Permission)]) -> Vec<Ask> {
    asks.iter().map(ask_of).collect()
}

fn ask_of((spawn, it): &(String, Permission)) -> Ask {
    Ask {
        spawn: spawn.clone(),
        id: it.id.clone(),
    }
}
