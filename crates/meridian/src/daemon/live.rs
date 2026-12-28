//! `live`: what runs here, and what the owner's other machines last said that they run.
//!
//! Another machine is asked when somebody looks, and never otherwise. The answer waits for it no longer than nobody
//! notices, and has what it said before if that isn't enough. What it runs is asked of all projects at once, so one
//! answer serves every way of looking.
//!
//! **`live` answers from this daemon, also about other machines** (`daemon/live.rs`), and is never passed on. A
//! machine is asked when somebody looks and not otherwise, for all its projects at once. The answer waits 25 ms for
//! that and has what the machine said last if it isn't enough, with its age, since `live` may take 50 ms whatever the
//! others do. Never wait for the hub or a machine there without that limit; only `--refresh` does.

use super::Daemon;
use super::hub_files::HubFiles;
use super::hub_problems::{failed, invalid, problem, told};
use super::hub_trust::row;
use super::link::Phase;
use super::peers::TrustedPeer;
use super::refusal;
use super::remote::finish;
use super::views::Scope;
use crate::hub::keys::Fingerprint;
use crate::limits::{Origin, Who};
use crate::transport::Connection;
use crate::wire::{
    ClientRequest, ClientResponse, HubPresence, HubProblem, Opening, OtherMachine, ThreadList,
    ThreadSummary, unix,
};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

/// How long an answer waits for the others. All of `live` may take 50 ms.
const MOMENT: Duration = Duration::from_millis(25);
/// How long another machine may take.
const LONGEST: Duration = Duration::from_secs(8);
/// How long `--refresh` waits, also when somebody is asking already.
const REFRESH: Duration = Duration::from_secs(10);
/// For whoever looks again and again.
const STILL_NEW: Duration = Duration::from_secs(1);
/// What was heard is written this long after, and with it what comes meanwhile.
const SAVE_AFTER: Duration = Duration::from_secs(5);

/// How to look.
pub struct Look {
    pub global: bool,
    pub machine: Option<String>,
    pub local: bool,
    pub refresh: bool,
}

/// What a machine said that it runs, its threads named as it names them.
#[derive(Clone, Serialize, Deserialize)]
struct Heard {
    /// Of the key that it proved. Another one's word doesn't count for it.
    fingerprint: Fingerprint,
    at: u64,
    threads: Vec<ThreadSummary>,
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    machines: BTreeMap<String, Heard>,
}

/// One trusted machine, for as long as it is.
struct Other {
    fingerprint: Fingerprint,
    /// Held by whoever asks it.
    turn: Mutex<()>,
    asked: Cell<Option<Instant>>,
    heard: RefCell<Option<Heard>>,
    /// Why it hasn't answered since.
    problem: RefCell<Option<HubProblem>>,
}

impl Other {
    fn new(fingerprint: Fingerprint, heard: Option<Heard>) -> Rc<Self> {
        Rc::new(Self {
            fingerprint,
            turn: Mutex::default(),
            asked: Cell::default(),
            heard: RefCell::new(heard.filter(|it| it.fingerprint == fingerprint)),
            problem: RefCell::default(),
        })
    }
}

#[derive(Default)]
pub struct Others {
    /// By ID. Read from the cache when it is first needed.
    machines: RefCell<Option<BTreeMap<String, Rc<Other>>>>,
    will_save: Cell<bool>,
}

impl Others {
    fn with<T>(
        &self,
        files: &HubFiles,
        what: impl FnOnce(&mut BTreeMap<String, Rc<Other>>) -> T,
    ) -> T {
        let mut machines = self.machines.borrow_mut();
        what(machines.get_or_insert_with(|| {
            let Cache { machines } = files.cache().unwrap_or_default();
            let other = |heard: Heard| Other::new(heard.fingerprint, Some(heard));
            machines
                .into_iter()
                .map(|(id, it)| (id, other(it)))
                .collect()
        }))
    }
}

/// A machine that a list is of, with all that is known of it.
struct Shown {
    peer: TrustedPeer,
    other: Rc<Other>,
    presence: HubPresence,
    last_seen: Option<u64>,
    being_asked: bool,
}

impl Daemon {
    pub async fn live(
        self: &Rc<Self>,
        who: Who,
        scope: Scope,
        look: Look,
    ) -> io::Result<ThreadList> {
        let named = look.machine.as_deref().map(|it| self.machine_called(it));
        let named = named.transpose()?;
        let mut problems = Vec::new();
        let mut peers = match &named {
            Some(Some(_)) if look.local => {
                return Err(invalid("--local and --machine name two machines"));
            }
            Some(Some(_)) if self.link.view().phase == Phase::Off => {
                return Err(self.not_connected());
            }
            Some(peer) => peer.iter().cloned().collect(),
            None if look.local || self.link.view().phase == Phase::Off => Vec::new(),
            None if scope.id.is_none() && !look.global => Vec::new(),
            // A damaged file of the hub's keeps nobody from seeing what runs here.
            None => self.hub_files().trusted().unwrap_or_else(|error| {
                problems.push(told("trusted_unreadable", &error));
                Vec::new()
            }),
        };
        if !peers.is_empty() && scope.id.is_some() && !scope.shared {
            peers.clear();
            problems.push(problem(
                "project_not_shared",
                "other machines aren't listed: this project has no `project.id` in its meridian.toml, so nothing \
                 says which of theirs is the same"
                    .to_owned(),
                "Give it the same ID on each machine, or look with --global.",
            ));
        }
        let mut shown = Vec::new();
        if !peers.is_empty() {
            if look.refresh {
                // A daemon that has only just started doesn't know yet who is there.
                self.link.settled(REFRESH, || true).await;
            }
            shown = self.ask_others(peers, &who, look.refresh).await;
            if !self.link.is_connected() {
                problems.push(problem(
                    "hub_not_connected",
                    "there is no connection with the hub, so nobody knows how the other machines are now"
                        .to_owned(),
                    "`meridian-next hub status` says why.",
                ));
            }
        }
        let mut list = self.list_live(&scope)?;
        match named {
            Some(Some(peer)) => {
                list.threads
                    .retain(|it| it.machine.as_ref() == Some(&peer.name));
                list.machine = peer.name;
            }
            Some(None) => list.threads.retain(|it| it.machine.is_none()),
            None if look.local => list.threads.retain(|it| it.machine.is_none()),
            None => {}
        }
        list.problems = problems;
        self.join_others(&mut list, shown, &scope);
        Ok(list)
    }

    /// Ask those that are online, and wait for them, but no longer than a moment unless they are to be waited for.
    async fn ask_others(
        self: &Rc<Self>,
        peers: Vec<TrustedPeer>,
        who: &Who,
        refresh: bool,
    ) -> Vec<Shown> {
        let now = Instant::now();
        let since = match refresh {
            true => now,
            false => now.checked_sub(STILL_NEW).unwrap_or(now),
        };
        let mut shown: Vec<_> = peers.into_iter().map(|it| self.show_other(it)).collect();
        let mut asking = Vec::new();
        for (at, it) in shown.iter().enumerate() {
            if it.presence == HubPresence::Online {
                let (daemon, peer, other) = (self.clone(), it.peer.clone(), it.other.clone());
                let who = who.clone();
                // It goes on when nobody waits any more, for whoever looks next.
                let ask = async move { daemon.hear(&peer, &other, who, since).await };
                asking.push((at, spawn_local(ask)));
            }
        }
        let limit = if refresh { REFRESH } else { MOMENT };
        let all = async {
            for (_, ask) in &mut asking {
                let _ = ask.await;
            }
        };
        let _ = timeout(limit, all).await;
        for (at, ask) in asking {
            shown[at].being_asked = !ask.is_finished();
        }
        shown
    }

    fn show_other(&self, peer: TrustedPeer) -> Shown {
        let other = self.others.with(&self.hub_files(), |machines| {
            let new = || Other::new(peer.fingerprint, None);
            let other = machines.entry(peer.machine_id.clone()).or_insert_with(new);
            if other.fingerprint != peer.fingerprint {
                *other = new();
            }
            other.clone()
        });
        let view = self.link.view();
        let known = view.known.get(&peer.machine_id);
        let known = row(&peer.machine_id, known, self.link.is_connected());
        Shown {
            peer,
            other,
            presence: known.presence,
            last_seen: known.last_seen,
            being_asked: false,
        }
    }

    /// Ask a machine what it runs, unless somebody has since then.
    async fn hear(self: &Rc<Self>, peer: &TrustedPeer, other: &Other, who: Who, since: Instant) {
        let _turn = other.turn.lock().await;
        if other.asked.get().is_some_and(|it| it >= since) {
            return;
        }
        other.asked.set(Some(Instant::now()));
        let late = |_| {
            let what = format!("{} doesn't answer", peer.name);
            Err(failed(&problem("machine_late", what, "")))
        };
        let answer = timeout(LONGEST, self.what_runs_on(peer, who)).await;
        let (at, answer) = match answer.unwrap_or_else(late) {
            Ok(answer) => answer,
            Err(error) => {
                *other.problem.borrow_mut() = Some(problem_of(refusal(&error), ""));
                return;
            }
        };
        let (heard, problem) = match answer {
            ClientResponse::Threads(ThreadList { threads, .. }) => {
                let fingerprint = other.fingerprint;
                let heard = Heard {
                    fingerprint,
                    at,
                    threads,
                };
                (Some(heard), None)
            }
            // It doesn't want this machine to see it, so what it said before goes as well.
            refused => {
                // Somebody else here may be given an answer: from a sandbox only agents are.
                other.asked.set(None);
                let before = format!("{} answers: ", peer.name);
                (None, Some(problem_of(refused, &before)))
            }
        };
        other.heard.replace(heard);
        other.problem.replace(problem);
        self.save_heard_soon();
    }

    /// Its answer, and when it was asked.
    async fn what_runs_on(
        &self,
        peer: &TrustedPeer,
        who: Who,
    ) -> io::Result<(u64, ClientResponse)> {
        let mut asking = Connection::new(self.reach(&peer.machine_id).await?);
        let at = unix();
        let request = ClientRequest::ThreadListSummary;
        let opening = Opening::client(Origin::elsewhere(who), None, request);
        asking.send(&opening).await?;
        let answer = asking.receive().await.map_err(|error| match error.kind() {
            io::ErrorKind::InvalidData => {
                let what = format!(
                    "{} has answered, and this Meridian can't read what: it may be older than that one",
                    peer.name
                );
                failed(&problem("unreadable_answer", what, ""))
            }
            _ => error,
        })?;
        spawn_local(finish(asking));
        let gone = || io::Error::other(format!("{} went away before it answered", peer.name));
        Ok((at, answer.ok_or_else(gone)?))
    }

    /// The one place where the threads of other machines come together with those of this one. A spawn that one of them
    /// runs for this machine is in the list already, by its thread here, and is only told how it stands there.
    fn join_others(&self, list: &mut ThreadList, others: Vec<Shown>, scope: &Scope) {
        // Only if it has the same ID on both does an ID mean the same project.
        let is_wanted = |thread: &&ThreadSummary| match &scope.id {
            Some(id) => scope.shared && thread.project_shared && thread.project_id == *id,
            None => true,
        };
        for it in others {
            // Its trust may have ended while it was waited for.
            if !self.is_other(&it) {
                continue;
            }
            let heard = it.other.heard.borrow();
            let age = heard.as_ref().map(|it| unix().saturating_sub(it.at));
            let threads = heard.iter().flat_map(|it| &it.threads);
            let mut response = ClientResponse::Threads(ThreadList {
                threads: threads.filter(is_wanted).cloned().collect(),
                ..ThreadList::default()
            });
            self.name_threads(&mut response, Some(&it.peer));
            let from_here = |row: &&mut ThreadSummary| row.machine.as_ref() == Some(&it.peer.name);
            for row in list.threads.iter_mut().filter(from_here) {
                row.machine_presence = Some(it.presence);
            }
            if let ClientResponse::Threads(ThreadList { mut threads, .. }) = response {
                for thread in &mut threads {
                    thread.cache_age_seconds = age;
                    thread.machine_presence = Some(it.presence);
                }
                for thread in threads {
                    if thread.handle.contains('/') {
                        list.threads.push(thread);
                    } else if let Some(own) = list
                        .threads
                        .iter_mut()
                        .find(|it| it.handle == thread.handle)
                    {
                        own.stands_as(thread);
                    }
                }
            }
            list.other_machines.push(OtherMachine {
                name: it.peer.name,
                machine_id: it.peer.machine_id,
                presence: it.presence,
                last_seen: it.last_seen.filter(|_| it.presence != HubPresence::Online),
                heard_seconds_ago: age,
                being_asked: it.being_asked,
                problem: it.other.problem.borrow().clone(),
            });
        }
    }

    fn is_other(&self, shown: &Shown) -> bool {
        self.others.with(&self.hub_files(), |machines| {
            let now = machines.get(&shown.peer.machine_id);
            now.is_some_and(|it| Rc::ptr_eq(it, &shown.other))
        })
    }

    /// This machine isn't trusted any more, or not with that key.
    pub fn end_dealings(self: &Rc<Self>, machine_id: &str) {
        self.link.cut(machine_id);
        self.link.news.notify_waiters();
        self.forget_heard(Some(machine_id));
        self.save_heard_soon();
    }

    /// Of one machine, or of all. The file goes as a whole, since it can be made again and a machine's work can't stay.
    pub fn forget_heard(&self, machine_id: Option<&str>) {
        let files = self.hub_files();
        self.others.with(&files, |machines| match machine_id {
            Some(id) => drop(machines.remove(id)),
            None => machines.clear(),
        });
        if let Err(error) = files.delete_cache() {
            super::daemon_log!("can't delete what other machines were heard to run: {error}");
        }
    }

    fn save_heard_soon(self: &Rc<Self>) {
        if self.others.will_save.replace(true) {
            return;
        }
        let daemon = self.clone();
        spawn_local(async move {
            sleep(SAVE_AFTER).await;
            daemon.others.will_save.set(false);
            if let Err(error) = daemon.save_heard() {
                super::daemon_log!("can't save what other machines were heard to run: {error}");
            }
        });
    }

    fn save_heard(&self) -> io::Result<()> {
        // It has left the hub, and its file with it.
        if self.link.view().phase == Phase::Off {
            return Ok(());
        }
        let files = self.hub_files();
        let trusted = files.trusted()?;
        let machines = self.others.with(&files, |machines| {
            let heard = trusted.iter().filter_map(|peer| {
                let other = machines.get(&peer.machine_id)?;
                let heard = other.heard.borrow().clone()?;
                (heard.fingerprint == peer.fingerprint).then(|| (peer.machine_id.clone(), heard))
            });
            heard.collect()
        });
        files.save_cache(&Cache { machines })
    }
}

/// Of what isn't an answer. It is only shown, and the machine is asked again anyway.
fn problem_of(response: ClientResponse, before: &str) -> HubProblem {
    let ClientResponse::Error { message, code } = response else {
        let what = format!("{before}something else than what it was asked");
        return problem("unreadable_answer", what, "");
    };
    let line = message.lines().next().unwrap_or_default();
    problem(&code.unwrap_or_default(), format!("{before}{line}"), "")
}
