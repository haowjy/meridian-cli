//! `spawn wait`. While one is open, the reports that it waits for don't come to its caller by themselves, and those in
//! its answer never do, once the client has said that it printed them.
//!
//! **A wait is as live as its connection.** What it was about to take is owed as before when that ends early. Once the
//! answer is journaled and nobody says that it was printed, nobody can tell whether the agent has it, so the reports in
//! it are sent once more.

use super::permissions::asks_of;
use super::requests::{Asked, LOOK_AGAIN, Reader, invalid};
use super::state::{Ask, Debt, Fact, State};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::transport::Connection;
use crate::wire::{Awaited, ClientResponse, Printed, ThreadState, WaitEnd};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;
use tokio::task::spawn_local;
use tokio::time::{Instant, interval_at, sleep};

/// The states in one answer, which has to fit in one line.
const LONGEST: usize = 3 << 20;
const INTENT: &str = "wait.";

/// Whether an intent is the answer to a wait, and not a message.
pub fn is_of_wait(intent: &str) -> bool {
    intent.starts_with(INTENT)
}

/// What a client waits for.
pub struct Wanted {
    pub of: Vec<Awaited>,
    pub timeout_ms: Option<u64>,
    pub through_permissions: bool,
    pub takes: bool,
}

/// In place of the whole answer in the journal of the caller. Its receipts say which reports it took, and what else was
/// in it may be otherwise by the time that it is asked for again.
#[derive(Serialize, Deserialize)]
struct Given {
    reason: WaitEnd,
}

struct Open {
    caller: String,
    intent: String,
    debts: Vec<Debt>,
}

/// The waits of this daemon's clients that take reports.
#[derive(Default)]
pub struct Waits {
    open: RefCell<BTreeMap<u64, Open>>,
    last: Cell<u64>,
}

impl Waits {
    pub fn is_waited_for(&self, caller: &str, debt: &Debt) -> bool {
        let open = self.open.borrow();
        let mut open = open.values().filter(|it| it.caller == caller);
        open.any(|it| it.debts.contains(debt))
    }

    /// Whether it gets what this spawn asks for from a wait.
    pub fn is_waited_on(&self, caller: &str, spawn: &str) -> bool {
        let open = self.open.borrow();
        let mut open = open.values().filter(|it| it.caller == caller);
        open.any(|it| it.debts.iter().any(|debt| debt.spawn == spawn))
    }

    /// Whether the client of this one is still there.
    pub fn is_open(&self, caller: &str, intent: &str) -> bool {
        let open = self.open.borrow();
        let mut open = open.values();
        open.any(|it| it.caller == caller && it.intent == intent)
    }
}

/// However a wait ends, its reports are free again.
struct Claim {
    daemon: Rc<Daemon>,
    number: u64,
    caller: String,
    intent: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.daemon.waits.open.borrow_mut().remove(&self.number);
    }
}

struct Answer {
    response: ClientResponse,
    /// It gives the caller reports, under the intent of the wait.
    gives: bool,
    /// It tells the caller of these.
    asks: Vec<Ask>,
    /// The spawns whose machines it says can't be reached.
    out_of_reach: Vec<String>,
}

impl Daemon {
    /// Before anything is awaited, so that none of it is sent meanwhile.
    fn claim(self: &Rc<Self>, asked: &Asked, wanted: &Wanted) -> io::Result<Option<Claim>> {
        let Some(caller) = asked.caller.handle().filter(|_| wanted.takes) else {
            return Ok(None);
        };
        let key = asked.key();
        let key = key.ok_or_else(|| invalid("a wait that takes reports needs a key"))?;
        let intent = format!("{INTENT}{key}");
        let debts = wanted.of.iter().map(|it| Debt {
            spawn: it.handle.clone(),
            assignment: it.assignment.clone(),
        });
        let open = Open {
            caller: caller.to_owned(),
            intent: intent.clone(),
            debts: debts.collect(),
        };
        self.waits.last.update(|it| it + 1);
        let number = self.waits.last.get();
        self.waits.open.borrow_mut().insert(number, open);
        Ok(Some(Claim {
            daemon: self.clone(),
            number,
            caller: caller.to_owned(),
            intent,
        }))
    }

    /// Sends the answer itself, as the client then says whether it was printed. An error is still to be answered with.
    pub async fn serve_wait<S: AsyncRead + AsyncWrite + Unpin>(
        self: &Rc<Self>,
        asked: &mut Asked,
        wanted: Wanted,
        connection: &mut Connection<S>,
    ) -> io::Result<()> {
        let claim = self.claim(asked, &wanted)?;
        let is_claimed = claim.is_some();
        let served = self.serve_claimed(asked, wanted, claim, connection).await;
        if is_claimed {
            // What it didn't take may be due now.
            self.follow_up();
        }
        served
    }

    async fn serve_claimed<S: AsyncRead + AsyncWrite + Unpin>(
        self: &Rc<Self>,
        asked: &mut Asked,
        wanted: Wanted,
        claim: Option<Claim>,
        connection: &mut Connection<S>,
    ) -> io::Result<()> {
        let answer = tokio::select! {
            answer = self.answer_wait(asked, &wanted, claim.as_ref()) => answer?,
            // Whoever leaves before the answer has asked for nothing.
            _ = connection.receive::<IgnoredAny>() => return Ok(()),
        };
        let mut response = answer.response;
        self.name_for(asked, &mut response);
        let sent = connection.send(&response).await;
        if sent.is_ok() {
            // Not before: if this daemon is killed first, the wait that is asked again has to hear it.
            self.note_told(&answer.out_of_reach)?;
        }
        if let Some(claim) = claim.filter(|_| answer.gives || !answer.asks.is_empty()) {
            let is_printed =
                sent.is_ok() && matches!(connection.receive::<Printed>().await, Ok(Some(_)));
            let id = claim.intent.clone();
            let mut facts = Vec::new();
            if answer.gives {
                facts.push(match is_printed {
                    true => Fact::ReportsConfirmed { id },
                    false => Fact::ReportsLost {
                        id,
                        never_arrived: false,
                    },
                });
            }
            if is_printed && !answer.asks.is_empty() {
                facts.push(Fact::PermissionsTold { asks: answer.asks });
            }
            let caller = self.thread(&claim.caller)?;
            // When this can't be written, `follow_up` counts it as lost.
            if let Err(error) = caller.borrow_mut().record(facts) {
                super::daemon_log!("can't write {}'s journal: {error}", claim.caller);
            }
        }
        // The answer is out, so whatever failed since isn't one.
        sent.or(Ok(()))
    }

    /// Somebody was told that the machines of these can't be reached.
    fn note_told(&self, spawns: &[String]) -> io::Result<()> {
        for spawn in spawns {
            let thread = self.thread(spawn)?;
            let mut thread = thread.borrow_mut();
            // It may be over by now, or another wait has told it too.
            if thread.state.process.ended.is_none()
                && !is_told(&thread)
                && let Err(error) = thread.record(vec![Fact::ToldThere])
            {
                super::daemon_log!("can't write {spawn}'s journal: {error}");
            }
        }
        Ok(())
    }

    async fn answer_wait(
        self: &Rc<Self>,
        asked: &mut Asked,
        wanted: &Wanted,
        claim: Option<&Claim>,
    ) -> io::Result<Answer> {
        for it in &wanted.of {
            self.caught_up(asked, &it.handle).await?;
        }
        if let Some(claim) = claim
            && let Some(kept) = self.kept_answer(asked)?
        {
            let Given { reason } = serde_json::from_str(&kept)?;
            let taken: Vec<_> = {
                let caller = self.thread(&claim.caller)?;
                let receipts = &caller.borrow().state.receipts;
                receipts
                    .debts_of(&claim.intent)
                    .iter()
                    .map(Awaited::from)
                    .collect()
            };
            let left = wanted.of.iter().filter(|it| !taken.contains(it));
            let left = left.cloned().collect();
            let states = taken.iter().map(|it| self.awaited(asked, it));
            return Ok(Answer {
                response: answer_with(reason, states.collect::<io::Result<_>>()?, left)?,
                gives: true,
                asks: Vec::new(),
                out_of_reach: Vec::new(),
            });
        }
        self.permit(asked)?;
        let (reason, because) = self.wait(asked, wanted).await?;
        self.admit(asked)?;
        let (states, left) = self.fitting(asked, &wanted.of, because)?;
        let mut out_of_reach = Vec::new();
        if matches!(reason, WaitEnd::Unreachable) {
            for state in &states {
                if self.thread(&state.handle)?.borrow().is_out_of_reach() {
                    out_of_reach.push(state.handle.clone());
                }
            }
        }
        let moved = self.has_moved(asked);
        let mut on_their_way = Vec::new();
        let mut gives = false;
        let mut asks = Vec::new();
        if let Some(claim) = claim.filter(|_| !moved) {
            // Its process may have ended or been cancelled meanwhile.
            self.identify_again(asked)?;
            let is_answered = |debt: &Debt| {
                let is_it =
                    |it: &ThreadState| it.handle == debt.spawn && it.assignment == debt.assignment;
                states.iter().any(|it| is_it(it) && it.status.is_over())
            };
            asks = self.asks_in(&claim.caller, &states)?;
            let caller = self.thread(&claim.caller)?;
            let owed = self.all_owed_to(&caller.borrow().state)?.into_iter();
            // One that is being cancelled shows as over only once it is.
            let owed = owed.filter(|it| it.ready_ms.is_some() && is_answered(&it.debt));
            let mut debts: Vec<_> = owed.map(|it| it.debt).collect();
            let mut caller = caller.borrow_mut();
            let receipts = &caller.state.receipts;
            let coming = debts.iter().filter(|it| receipts.is_on_its_way(it));
            on_their_way = Debt::spawns(&coming.cloned().collect::<Vec<_>>());
            debts.retain(|it| receipts.is_free(it));
            gives = !debts.is_empty();
            if gives {
                let id = claim.intent.clone();
                let record = asked.record_as(serde_json::to_value(Given { reason })?);
                caller.record_request(
                    vec![Fact::ReportsGiven {
                        id,
                        debts,
                        offer: None,
                    }],
                    record,
                )?;
            }
        }
        let mut response = answer_with(reason, states, left)?;
        if let ClientResponse::Waited {
            on_their_way: coming,
            caller_moved,
            ..
        } = &mut response
        {
            (*coming, *caller_moved) = (on_their_way, moved);
        }
        Ok(Answer {
            response,
            gives,
            asks,
            out_of_reach,
        })
    }

    /// The permission requests in these states that are for this agent to answer.
    fn asks_in(&self, agent: &str, states: &[ThreadState]) -> io::Result<Vec<Ask>> {
        let mut asks = Vec::new();
        for state in states.iter().filter(|it| !it.permissions.is_empty()) {
            let spawn = self.thread(&state.handle)?;
            let open = self.to_decide(agent, &spawn.borrow())?.into_iter();
            asks.extend(open.map(|it| (state.handle.clone(), it)));
        }
        Ok(asks_of(&asks))
    }

    fn awaited(&self, asked: &Asked, it: &Awaited) -> io::Result<ThreadState> {
        let thread = self.thread(&it.handle)?;
        let reader = Reader::Caller(&asked.caller);
        Ok(*self.describe(&thread, Some(&it.assignment), reader)?)
    }

    /// As many as one answer holds: the one because of which the wait has ended, then those that are over, and the
    /// others.
    fn fitting(
        &self,
        asked: &Asked,
        wanted: &[Awaited],
        because: Option<usize>,
    ) -> io::Result<(Vec<ThreadState>, Vec<Awaited>)> {
        let states = wanted.iter().map(|it| self.awaited(asked, it));
        let states = states.collect::<io::Result<Vec<_>>>()?;
        let mut states: Vec<_> = states.into_iter().enumerate().collect();
        states.sort_by_key(|(at, it)| (because != Some(*at), !it.status.is_over()));
        let (mut fitting, mut left) = (Vec::new(), Vec::new());
        let mut length = 0;
        for (_, state) in states {
            length += serde_json::to_vec(&state)?.len();
            if length <= LONGEST || fitting.is_empty() {
                fitting.push(state);
            } else {
                left.push(Awaited {
                    handle: state.handle,
                    assignment: state.assignment,
                });
            }
        }
        Ok((fitting, left))
    }

    /// Until all of them are over, or something else of one is to be told: which one, by its place among them.
    async fn wait(
        self: &Rc<Self>,
        asked: &Asked,
        wanted: &Wanted,
    ) -> io::Result<(WaitEnd, Option<usize>)> {
        let threads = wanted.of.iter().map(|it| self.thread(&it.handle));
        let threads: Vec<Shared> = threads.collect::<io::Result<_>>()?;
        let changed: Vec<Rc<Notify>> = threads
            .iter()
            .map(|it| it.borrow().changed.clone())
            .collect();
        let timeout = async {
            match wanted.timeout_ms {
                Some(limit) => sleep(Duration::from_millis(limit)).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(timeout);
        let mut timed_out = false;
        let was_told: Vec<_> = threads.iter().map(|it| is_told(&it.borrow())).collect();
        let look_at_all = || -> Vec<_> {
            let elsewhere = wanted
                .of
                .iter()
                .filter(|it| self.runs_there(&it.handle).is_some());
            let look = elsewhere.map(|it| {
                let (daemon, handle) = (self.clone(), it.handle.clone());
                spawn_local(async move { daemon.look_there(&handle).await })
            });
            look.collect()
        };
        // What was said last may be of before a connection was lost.
        let looked = async {
            for look in look_at_all() {
                look.await.map_err(io::Error::other)??;
            }
            io::Result::Ok(())
        };
        tokio::select! {
            looked = looked => looked?,
            () = &mut timeout => timed_out = true,
        }
        let mut look = interval_at(Instant::now() + LOOK_AGAIN, LOOK_AGAIN);
        loop {
            let mut changes: Vec<_> = changed.iter().map(|it| Box::pin(it.notified())).collect();
            let mut are_over = true;
            let all = wanted.of.iter().zip(&threads).zip(&was_told);
            for (at, ((it, thread), was_told)) in all.enumerate() {
                let thread = thread.borrow();
                if thread
                    .state
                    .status(thread.assignment(&it.assignment)?)
                    .is_over()
                {
                    continue;
                }
                are_over = false;
                let is_asked = match asked.caller.handle() {
                    _ if wanted.through_permissions => false,
                    Some(agent) => !self.to_decide(agent, &thread)?.is_empty(),
                    None => asked.caller.is_owner() && !thread.permissions().is_empty(),
                };
                if is_asked {
                    return Ok((WaitEnd::Permission, Some(at)));
                }
                // Whoever waits again knows it.
                if thread.is_out_of_reach() && !was_told {
                    return Ok((WaitEnd::Unreachable, Some(at)));
                }
            }
            if are_over {
                return Ok((WaitEnd::Finished, None));
            }
            if timed_out {
                return Ok((WaitEnd::Timeout, None));
            }
            tokio::select! {
                () = any(&mut changes) => {}
                () = &mut timeout => timed_out = true,
                // Whoever waits is to learn that nothing comes any more, and nobody but that machine can tell.
                _ = look.tick() => drop(look_at_all()),
            }
        }
    }

    /// What `spawn wait` without a handle waits for.
    pub fn owed(&self, asked: &Asked) -> io::Result<ClientResponse> {
        let caller = asked.caller.handle().ok_or_else(|| {
            invalid(
                "only an agent that Meridian started is owed reports. Name the spawn to wait for",
            )
        })?;
        let caller = self.thread(caller)?;
        let caller = caller.borrow();
        let owed = self.all_owed_to(&caller.state)?;
        let State { receipts, .. } = &caller.state;
        let debts: Vec<_> = owed.into_iter().map(|it| it.debt).collect();
        let coming = debts.iter().filter(|it| receipts.is_on_its_way(it));
        let on_their_way = Debt::spawns(&coming.cloned().collect::<Vec<_>>());
        let free = debts.iter().filter(|it| receipts.is_free(it));
        Ok(ClientResponse::Owed {
            reports: free.map(Awaited::from).collect(),
            on_their_way,
        })
    }
}

/// Whether a wait has said already that its machine can't be reached.
fn is_told(spawn: &Thread) -> bool {
    let remote = spawn.state.process.remote();
    remote.is_some_and(|it| it.is_told)
}

fn answer_with(
    reason: WaitEnd,
    states: Vec<ThreadState>,
    left: Vec<Awaited>,
) -> io::Result<ClientResponse> {
    let mut states = states.into_iter();
    let first = states
        .next()
        .ok_or_else(|| invalid("nothing to wait for"))?;
    Ok(ClientResponse::Waited {
        reason,
        thread: Box::new(first),
        also: states.collect(),
        left,
        on_their_way: Vec::new(),
        caller_moved: false,
    })
}

async fn any<F: Future<Output = ()>>(futures: &mut [Pin<Box<F>>]) {
    std::future::poll_fn(|context| {
        let is_ready = |it: &mut Pin<Box<F>>| it.as_mut().poll(context).is_ready();
        match futures.iter_mut().any(is_ready) {
            true => Poll::Ready(()),
            false => Poll::Pending,
        }
    })
    .await;
}
