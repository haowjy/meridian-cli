//! Who carries on the work of a thread: those that were started `--from` it, those that its person went on in, and its forks.
//! Only whoever sends it a message is told, and nothing of it is written anywhere.
//!
//! **A spawn below any session of the chain is a helper and never named**: it did part of the work for one that carries it on
//! itself. What was started from a helper is found all the same.
//!
//! **It says nothing that `live` and `spawn show` don't tell anyone who asks.** So no description, path or text belongs in a
//! [`Successor`].
//!
//! Another machine's threads aren't looked at. The machine that has the addressed one names its own, and the sender's adds those
//! that began here from there ([`Daemon::add_successors`]).

use super::thread::Thread;
use super::views::work_of;
use super::{Daemon, Shared, daemon_log};
use crate::limits::Caller;
use crate::wire::{
    ClientResponse, HeldUp, Relation, Successor, SuccessorKind, SuccessorStatus, Warmth, now_ms,
    utc,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

const MOST_NAMED: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    /// Those that take messages.
    Live,
    /// These, or else the last ones that the work went on in.
    LastToo,
    /// For a cold chat that is open: those that take messages, unless all of them are forks. A fork was told that the work stays
    /// with the chat.
    InsteadOfChat,
}

/// One on the way through the chain.
struct Reached {
    it: Successor,
    /// The ones that it came from.
    sources: BTreeSet<String>,
}

/// Those that take messages if there are any, the best first.
fn ranked(mut found: Vec<Successor>) -> Vec<Successor> {
    if found.iter().any(|it| it.live) {
        found.retain(|it| it.live);
    }
    let number = |it: &Successor| {
        let digits = it.handle.rsplit('/').next().and_then(|it| it.get(1..));
        digits.and_then(|it| it.parse::<u64>().ok())
    };
    found.sort_by_cached_key(|it| {
        (
            it.kind,
            it.idle == Some(Warmth::Cold),
            Reverse(it.active_at.clone()),
            it.hops,
            Reverse(number(it)),
        )
    });
    found.truncate(MOST_NAMED);
    found
}

impl Daemon {
    /// Who carries this thread's work on, but for whoever asks.
    ///
    /// **It never fails**: what is only said beside a message must not decide whether that goes, nor lose an answer that is there.
    pub fn successors(&self, caller: &Caller, thread: &Thread, wanted: Wanted) -> Vec<Successor> {
        let there = self.name_elsewhere(thread);
        let starts = std::iter::once(thread.handle.clone()).chain(there);
        self.successors_of(caller, starts.collect(), wanted)
    }

    fn successors_of(
        &self,
        caller: &Caller,
        starts: BTreeSet<String>,
        wanted: Wanted,
    ) -> Vec<Successor> {
        self.find_successors(caller, starts, wanted)
            .unwrap_or_else(|error| {
                daemon_log!("who carries the work on can't be told: {error}");
                Vec::new()
            })
    }

    /// What a session that began from a spawn elsewhere may have recorded it as.
    fn name_elsewhere(&self, thread: &Thread) -> Option<String> {
        let remote = thread.state.process.remote()?;
        let handle = remote.handle.as_ref()?;
        Some(format!("{}/{handle}", remote.asked.machine))
    }

    fn find_successors(
        &self,
        caller: &Caller,
        starts: BTreeSet<String>,
        wanted: Wanted,
    ) -> io::Result<Vec<Successor>> {
        let found = self.came_after(&starts)?;
        let mut helpers = BTreeSet::new();
        for handle in found.keys().filter(|it| it.starts_with('p')) {
            let mut seen = BTreeSet::from([handle.clone()]);
            let mut above = self.parent_of(handle)?;
            while let Some(parent) = above {
                if starts.contains(&parent) || found.contains_key(&parent) {
                    helpers.insert(handle.clone());
                    break;
                }
                if !seen.insert(parent.clone()) {
                    break;
                }
                above = self.parent_of(&parent)?;
            }
        }
        let carried_on = carried_on(&found, &helpers);
        let named = found.values().map(|it| &it.it).filter(|it| {
            let is_last = || !carried_on.contains(it.handle.as_str());
            !helpers.contains(&it.handle)
                && caller.handle() != Some(&it.handle)
                && (it.live || wanted == Wanted::LastToo && is_last())
        });
        let mut named: Vec<_> = named.cloned().collect();
        let are_forks = named.iter().all(|it| it.relation == Relation::Fork);
        if wanted == Wanted::InsteadOfChat && are_forks {
            named.clear();
        }
        Ok(ranked(named))
    }

    /// All that came from these. One that isn't over says itself what became of its work, so nobody looks behind it. Each is looked
    /// at once, and only in the index if it is over, so nothing cuts this short: that could leave out the one that still runs.
    fn came_after(&self, starts: &BTreeSet<String>) -> io::Result<BTreeMap<String, Reached>> {
        let mut found: BTreeMap<String, Reached> = BTreeMap::new();
        let mut next: Vec<(String, Relation)> = Vec::new();
        next.extend(starts.iter().map(|it| (it.clone(), Relation::Moved)));
        let mut hops = 0;
        while !next.is_empty() {
            hops += 1;
            let mut reached: BTreeMap<String, (Relation, BTreeSet<String>)> = BTreeMap::new();
            for (source, until) in &next {
                for (handle, relation) in self.index.came_from(source)? {
                    if starts.contains(&handle) {
                        continue;
                    }
                    if let Some(known) = found.get_mut(&handle) {
                        known.sources.insert(source.clone());
                        continue;
                    }
                    // Over several steps it is the weakest of them, and of several ways the strongest.
                    let relation = relation.max(*until);
                    let it = reached.entry(handle);
                    let it = it.or_insert_with(|| (relation, BTreeSet::new()));
                    it.0 = it.0.min(relation);
                    it.1.insert(source.clone());
                }
            }
            next.clear();
            for (handle, (relation, sources)) in reached {
                let Some((it, is_over)) = self.stands_as(&handle, relation, hops)? else {
                    continue;
                };
                if is_over {
                    next.push((handle.clone(), relation));
                }
                found.insert(handle, Reached { it, sources });
            }
        }
        Ok(found)
    }

    /// Also says whether it is over. Absent for one that never got a journal.
    fn stands_as(
        &self,
        handle: &str,
        relation: Relation,
        hops: u32,
    ) -> io::Result<Option<(Successor, bool)>> {
        let Some(row) = self.index.listed(handle)? else {
            return Ok(None);
        };
        let work = self.names_of_works([&row]).remove(&work_of(&row));
        let mut it = Successor {
            handle: handle.to_owned(),
            kind: match row.kind.as_str() {
                "chat" => SuccessorKind::Primary,
                _ => SuccessorKind::Spawn,
            },
            relation,
            hops,
            live: false,
            status: match row.status.as_str() {
                "ok" => SuccessorStatus::Succeeded,
                "failed" => SuccessorStatus::Failed,
                "cancelled" | "cancelling" => SuccessorStatus::Cancelled,
                "unreadable" => SuccessorStatus::Unknown,
                _ => SuccessorStatus::Running,
            },
            idle: None,
            agent: row.agent,
            work,
            active_at: utc(row.ended_at.unwrap_or(row.updated_at)),
        };
        let shown_in = self.shown_in(handle);
        let is_open = shown_in.is_some() || it.kind == SuccessorKind::Spawn && row.alive;
        if !is_open || it.status == SuccessorStatus::Cancelled {
            return Ok(Some((it, true)));
        }
        let thread = match self.thread(handle) {
            Ok(thread) => thread,
            Err(error) => {
                daemon_log!("{handle} can't be told of as a successor: {error}");
                it.status = SuccessorStatus::Unknown;
                return Ok(Some((it, true)));
            }
        };
        let since_ms = match &shown_in {
            Some(chat) => {
                let held_up = self.held_up(&thread.borrow());
                let takes_none = [HeldUp::OpenTwice, HeldUp::NotWithThisCli].map(Some);
                it.live = !takes_none.contains(&held_up);
                let is_known = held_up.is_none_or(HeldUp::is_for_a_prompt);
                let rests = is_known && !self.chats.is_at_work(chat);
                rests.then(|| {
                    thread
                        .borrow()
                        .state
                        .idle
                        .as_ref()
                        .map(|it| it.idle_since_ms)
                })
            }
            None => {
                let thread = thread.borrow();
                let process = &thread.state.process;
                it.live = !process.cancelling && thread.state.cancel.is_none();
                thread.state.idle_since().map(Some)
            }
        };
        it.status = SuccessorStatus::Running;
        if since_ms.is_some() {
            it.status = SuccessorStatus::Idle;
            it.idle = self.warmth(&thread);
        }
        it.active_at = utc(since_ms.flatten().unwrap_or_else(now_ms));
        Ok(Some((it, false)))
    }

    /// The configuration of its project may be unusable.
    fn warmth(&self, thread: &Shared) -> Option<Warmth> {
        let cache = self.cache_of(thread).ok().flatten()?;
        Some(match cache.is_gone && !cache.is_small {
            true => Warmth::Cold,
            false => Warmth::Warm,
        })
    }

    /// To what another machine said of a message to a thread of its own, which is `elsewhere` in journals here. `thread` is this
    /// machine's for it, if it has one.
    pub fn add_successors(
        &self,
        caller: &Caller,
        thread: Option<&Thread>,
        elsewhere: String,
        response: &mut ClientResponse,
    ) {
        let (named, wanted) = match response {
            ClientResponse::Held(held) if held.refused => (&mut held.successors, Wanted::Live),
            ClientResponse::Held(held) if held.is_cold => {
                (&mut held.successors, Wanted::InsteadOfChat)
            }
            ClientResponse::Error {
                code, successors, ..
            } if code == NOT_RUNNING => (successors, Wanted::LastToo),
            _ => return,
        };
        let mut starts = BTreeSet::from([elsewhere]);
        starts.extend(thread.map(|it| it.handle.clone()));
        named.extend(self.successors_of(caller, starts, wanted));
        *named = ranked(std::mem::take(named));
    }
}

/// The code of what is said of a message to a session that has ended, and isn't started again by it.
pub const NOT_RUNNING: &str = "not_running";

/// Those that another one carried on, itself or by way of a helper.
fn carried_on<'a>(
    found: &'a BTreeMap<String, Reached>,
    helpers: &BTreeSet<String>,
) -> BTreeSet<&'a str> {
    let mut carried_on = BTreeSet::new();
    let mut left: Vec<_> = found.keys().filter(|it| !helpers.contains(*it)).collect();
    while let Some(handle) = left.pop() {
        let sources = found.get(handle).into_iter().flat_map(|it| &it.sources);
        for source in sources {
            if carried_on.insert(source.as_str()) && helpers.contains(source) {
                left.push(source);
            }
        }
    }
    carried_on
}
