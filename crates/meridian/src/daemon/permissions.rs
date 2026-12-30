//! What a spawn asks permission for, and who decides: its parent, or else the person.
//!
//! **Only an agent that could do the same itself, unasked, decides for another** ([`may_allow`]). Everything
//! else is for the person, who sees it in `spawn list`, `live`, `spawn show` and `attach`, and at once in the chat above it
//! all ([`Daemon::ask_persons`]). No agent is told of it: it would look for a way around what it may not answer.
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
use crate::plain::plain_line;
use crate::wire::{AsksPerson, ChatAnswer, ClientResponse, CommandKind, Permission, now_ms, utc};
use meridian_engine::adapter::{asked_input, may_hold_back};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

/// Of what one is asked for.
const LONGEST_DETAIL: usize = 4 << 10;
/// The same, where a person sees it beside what they type.
const LONGEST_SHOWN: usize = 200;
/// How many requests a chat shows at once.
const MOST_SHOWN: usize = 3;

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

/// A request that a person is asked, and when it opened.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Asking {
    opened_ms: u64,
    ask: Ask,
}

impl Asking {
    pub fn until_ms(&self) -> u64 {
        self.opened_ms + ANSWER_LIMIT_MS
    }
}

/// One that nobody answered in time may still be there: its shim can be away, or its machine.
fn is_in_time(it: &Permission) -> bool {
    now_ms() < it.opened_ms + ANSWER_LIMIT_MS
}

/// As long as it may be, and what is said where it goes on.
fn cut(mut text: String, longest: usize, rest: &str) -> String {
    if text.len() > longest {
        text.truncate(text.floor_char_boundary(longest));
        text += rest;
    }
    text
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
        let rest = format!("… [cut here. All of it: {program} spawn show {spawn}]");
        let detail = cut(detail.to_string(), LONGEST_DETAIL, &rest);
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
    let own = parent.limits();
    let its = spawn.state.process.limits();
    // What is allowed may leave the spawn's sandbox, and with it one that the parent is kept in.
    let is_within = its.is_some_and(|its| !own.sandbox().is_limited() && own.cover(&its));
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

    /// What the persons at these conversations are asked now, each request at the highest of them above its spawn: a chat
    /// that shows it has its person. What the spawn's own parent decides isn't among it.
    pub fn ask_persons(
        &self,
        shown: &BTreeSet<String>,
        note: &dyn Fn(&str, &io::Error),
    ) -> BTreeMap<String, Vec<Asking>> {
        let mut asked: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for spawn in self.in_memory() {
            let spawn = spawn.borrow();
            let mut open = spawn.permissions().iter().filter(|it| is_in_time(it));
            let Some(first) = open.next() else {
                continue;
            };
            let person = self.person_above(&spawn, shown).unwrap_or_else(|error| {
                note(&spawn.handle, &error);
                None
            });
            let asking = |it: &Permission| Asking {
                opened_ms: it.opened_ms,
                ask: ask_of(&spawn.handle, it),
            };
            if let Some(person) = person {
                let asked = asked.entry(person).or_default();
                asked.extend(std::iter::once(first).chain(open).map(asking));
            }
        }
        asked.values_mut().for_each(|it| it.sort());
        asked
    }

    fn person_above(&self, spawn: &Thread, shown: &BTreeSet<String>) -> io::Result<Option<String>> {
        let Some(parent) = spawn.state.parent.clone() else {
            return Ok(None);
        };
        let mut highest = None;
        let mut at = Some(parent.clone());
        while let Some(above) = at {
            at = self.parent_of(&above)?;
            if shown.contains(&above) {
                highest = Some(above);
            }
        }
        match highest.is_some() && self.may_agent_allow(&parent, spawn)? {
            true => Ok(None),
            false => Ok(highest),
        }
    }

    /// The oldest of these, as the person reads them.
    pub fn text_for_person(&self, native_id: Option<String>, asked: &[Asking]) -> ChatAnswer {
        let program = Audience::Person.program();
        let text = |it: &Asking| {
            let Ask { spawn, id } = &it.ask;
            let thread = self.threads.borrow().get(spawn).cloned()?;
            let thread = thread.borrow();
            let request = thread.permissions().iter().find(|it| it.id == *id)?;
            let rest = format!("… [cut. All of it: {program} spawn show {spawn}]");
            let line = |text: &str| cut(plain_line(text), LONGEST_SHOWN, &rest);
            let detail = match thread.harness() {
                Some(harness) => asked_input(harness, &request.detail),
                None => request.detail.to_string(),
            };
            let answer = plain_line(&format!("{program} spawn answer {spawn} {id} --allow"));
            Some(AsksPerson {
                spawn: plain_line(spawn),
                tool: line(&request.tool),
                detail: line(&detail),
                answer: format!("{answer}    (or --deny \"<why>\")"),
                until_ms: it.until_ms(),
            })
        };
        ChatAnswer::Permissions {
            native_id,
            open: asked.iter().take(MOST_SHOWN).filter_map(text).collect(),
            others: asked.len().saturating_sub(MOST_SHOWN),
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
        let is_open = |it: &&Permission| it.id == id && is_in_time(it);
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
            asks.extend(
                new.filter(|(spawn, it)| !thread.state.told.0.contains_key(&ask_of(spawn, it))),
            );
        }
        Ok(asks)
    }
}

pub fn asks_of(asks: &[(String, Permission)]) -> Vec<Ask> {
    asks.iter().map(|(spawn, it)| ask_of(spawn, it)).collect()
}

fn ask_of(spawn: &str, it: &Permission) -> Ask {
    Ask {
        spawn: spawn.to_owned(),
        id: it.id.clone(),
    }
}
