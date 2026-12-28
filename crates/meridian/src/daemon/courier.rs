//! Asking another machine by itself, for no client: the start or the cancel of a spawn there, and the report of one here.
//! **Whoever owes something asks until it is answered, and the answer is the acknowledgement.** So nothing here says that
//! something was done unless that machine has said so on a connection made while it was trusted as it is now.

use super::Daemon;
use super::remote::finish;
use crate::hub::peer::Trusted;
use crate::limits::{Origin, Who};
use crate::transport::Connection;
use crate::wire::{ClientRequest, ClientResponse, Opening};
use std::cell::Cell;
use std::io;
use std::time::Duration;
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep_until, timeout};

/// For an answer. A start has it wait for a login shell and for Mars.
const ANSWER_LIMIT: Duration = Duration::from_secs(120);

/// How it stands with another machine, as far as asking it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Standing {
    connection: Option<u64>,
    trusted: Option<Trusted>,
}

/// When to ask a machine next. While it is away that is never, and once it is back, at once.
#[derive(Default)]
pub struct Turns {
    standing: Option<Standing>,
    /// How often it was found to have changed: its machine may be another one since, set back to an older copy.
    changes: u32,
    failures: u32,
    next: Option<Instant>,
}

impl Turns {
    /// Of a machine that is there and still doesn't answer.
    const LONGEST: Duration = Duration::from_secs(30);

    /// Whether it is there or not.
    pub fn again(&self) -> Instant {
        self.next.unwrap_or_else(Instant::now)
    }

    /// Says nothing twice while this stays the same.
    pub fn changes(&self) -> u32 {
        self.changes
    }

    pub fn answered(&mut self) {
        (self.failures, self.next) = (0, None);
    }

    pub fn failed(&mut self) {
        let pause = Duration::from_secs(1 << self.failures.min(5)).min(Self::LONGEST);
        self.failures += 1;
        self.next = Some(Instant::now() + pause);
    }
}

pub async fn until(moment: Option<Instant>) {
    match moment {
        Some(moment) => sleep_until(moment).await,
        None => std::future::pending().await,
    }
}

impl Daemon {
    /// From when the machine can be asked. `None` until there is news of it.
    pub fn next_turn(&self, turns: &mut Turns, machine_id: &str) -> Option<Instant> {
        let standing = Standing {
            connection: self.link.connection_of(machine_id),
            trusted: self.trusts(machine_id),
        };
        let is_there = standing.connection.is_some();
        if turns.standing.as_ref() != Some(&standing) {
            *turns = Turns {
                standing: Some(standing),
                changes: turns.changes + 1,
                ..Turns::default()
            };
        }
        is_there.then(|| turns.again())
    }

    /// Ask once. An error means that there was no connection, so nothing was sent; `None` that nobody can tell what
    /// became of it. `sent` is set before anything goes out.
    pub async fn ask_machine(
        &self,
        machine_id: &str,
        who: &Who,
        key: Option<String>,
        request: ClientRequest,
        sent: &Cell<bool>,
    ) -> io::Result<Option<ClientResponse>> {
        let trusted = self.trusts(machine_id);
        let mut asking = Connection::new(self.reach(machine_id).await?);
        sent.set(true);
        let opening = Opening::client(Origin::elsewhere(who.clone()), key, request);
        // Whatever comes of that, the answer shows.
        let _ = asking.send(&opening).await;
        let answer = timeout(ANSWER_LIMIT, asking.receive::<ClientResponse>()).await;
        let Ok(Ok(Some(answer))) = answer else {
            return Ok(None);
        };
        spawn_local(finish(asking));
        // It could have come before its machine was shut out, and be heard only now.
        Ok((self.trusts(machine_id) == trusted).then_some(answer))
    }
}
