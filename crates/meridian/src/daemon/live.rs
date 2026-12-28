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
use super::heard::{Other, When};
use super::hub_problems::{failed, invalid, problem, told};
use super::hub_trust::row;
use super::link::Phase;
use super::peers::TrustedPeer;
use super::refusal;
use super::remote::finish;
use super::views::Scope;
use crate::limits::{Origin, Who};
use crate::transport::Connection;
use crate::wire::{
    ClientRequest, ClientResponse, HubPresence, HubProblem, Opening, OtherMachine, ThreadList,
    ThreadSummary,
};
use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::task::spawn_local;
use tokio::time::timeout;

/// How long an answer waits for the others. All of `live` may take 50 ms.
const MOMENT: Duration = Duration::from_millis(25);
/// How long another machine may take.
const LONGEST: Duration = Duration::from_secs(8);
/// How long `--refresh` waits, also when somebody is asking already.
const REFRESH: Duration = Duration::from_secs(10);
/// For whoever looks again and again.
const STILL_NEW: Duration = Duration::from_secs(1);
/// How to look.
pub struct Look {
    pub global: bool,
    pub machine: Option<String>,
    pub local: bool,
    pub refresh: bool,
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
        self.join_others(&mut list, shown, &scope);
        let is_said = |it: &HubProblem| {
            let mut of_machines = list.other_machines.iter().map(|it| &it.problem);
            of_machines.any(|of_machine| of_machine.as_ref() == Some(it))
                || problems.iter().any(|said| said.code == it.code)
        };
        let of_rows = std::mem::take(&mut list.problems).into_iter();
        let of_rows: Vec<_> = of_rows.filter(|it| !is_said(it)).collect();
        list.problems = [problems, of_rows].concat();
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
        let other = self.other(&peer.machine_id, peer.fingerprint);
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
        let (said, answer) = match answer.unwrap_or_else(late) {
            Ok(answer) => answer,
            Err(error) => {
                *other.problem.borrow_mut() = Some(problem_of(refusal(&error), ""));
                return;
            }
        };
        let problem = match answer {
            ClientResponse::Threads(ThreadList { threads, .. }) => {
                self.hear_list(peer, other, said, threads);
                None
            }
            refused => {
                // Somebody else here may be given an answer: from a sandbox only agents are.
                other.asked.set(None);
                self.hear_no_list(peer, other);
                let before = format!("{} answers: ", peer.name);
                Some(problem_of(refused, &before))
            }
        };
        other.problem.replace(problem);
    }

    /// Its answer, and when it was asked.
    async fn what_runs_on(
        &self,
        peer: &TrustedPeer,
        who: Who,
    ) -> io::Result<(When, ClientResponse)> {
        let mut asking = Connection::new(self.reach(&peer.machine_id).await?);
        let said = When::now();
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
        Ok((said, answer.ok_or_else(gone)?))
    }

    /// The one place where the threads of other machines come together with those of this one. A spawn that one of them
    /// runs for this machine is in the list already, by its thread here.
    fn join_others(&self, list: &mut ThreadList, others: Vec<Shown>, scope: &Scope) {
        // Only if it has the same ID on both does an ID mean the same project.
        let is_wanted = |thread: &ThreadSummary| match &scope.id {
            Some(id) => scope.shared && thread.project_shared && thread.project_id == *id,
            None => true,
        };
        for it in others {
            // Its trust may have ended while it was waited for.
            if !self.is_other(&it.peer.machine_id, &it.other) {
                continue;
            }
            let heard = it.other.heard.borrow();
            let own = self.started_there(&it.peer.machine_id);
            let words = heard.words().into_iter().filter(|(handle, word)| {
                !word.is_over && !own.contains_key(*handle) && is_wanted(&word.row)
            });
            let threads = words.map(|(_, word)| ThreadSummary {
                cache_age_seconds: Some(word.age_seconds()),
                ..word.row.clone()
            });
            let mut response = ClientResponse::Threads(ThreadList {
                threads: threads.collect(),
                ..ThreadList::default()
            });
            self.name_threads(&mut response, Some(&it.peer));
            if let ClientResponse::Threads(there) = response {
                list.threads.extend(there.threads);
            }
            for row in &mut list.threads {
                if row.machine.as_ref() == Some(&it.peer.name) {
                    row.machine_presence = Some(it.presence);
                }
            }
            // That there is no connection with the hub is said once, for all of them.
            let silence = self
                .silence(&it.peer.machine_id)
                .filter(|_| self.link.is_connected());
            list.other_machines.push(OtherMachine {
                name: it.peer.name,
                machine_id: it.peer.machine_id,
                presence: it.presence,
                last_seen: it.last_seen.filter(|_| it.presence != HubPresence::Online),
                heard_seconds_ago: heard.listed_seconds_ago(),
                being_asked: it.being_asked,
                problem: silence.or_else(|| it.other.problem.borrow().clone()),
            });
        }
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
