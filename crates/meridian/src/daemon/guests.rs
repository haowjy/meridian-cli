//! What this machine keeps for others. **Whatever another machine, or the hub in its name, makes this one keep counts
//! against that machine until this one has let go of it**: not until the hub says that it is over, nor until the
//! connection to the hub ends. At the limit new things are refused in a way that settles nothing, and nothing that was
//! said to be final is forgotten. Work of this machine's own never waits behind another's.

use crate::wire::{ClientResponse, NOT_NOW, refused_as};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Requests of one machine, from its opening of a circuit until nothing here holds anything of it. An honest hub passes
/// on no more than these at a time.
const MOST_REQUESTS: usize = crate::hub::frame::MOST_FROM_ONE;
/// Handshakes with one machine at a time. One more waits its turn.
const MOST_HANDSHAKES: usize = 8;
/// Login shells and Mars at a time, for one machine and for all. Each has a thread of its own meanwhile, and Mars may
/// never be done.
const MOST_STARTING: usize = 2;
pub const MOST_STARTING_FOR_ALL: usize = 8;
/// Starts of one machine that never came to run here. They are a few hundred bytes each.
const MOST_SETTLED: usize = 10_000;
/// Characters of a refusal, which can repeat what was asked.
const LONGEST_REASON: usize = 400;

/// One other machine.
pub struct Guest {
    requests: Arc<Semaphore>,
    pub handshakes: Semaphore,
    starting: Semaphore,
    /// What became of its starts that never came to run here, by their key.
    settled: RefCell<HashMap<String, ClientResponse>>,
}

impl Guest {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            requests: Arc::new(Semaphore::new(MOST_REQUESTS)),
            handshakes: Semaphore::new(MOST_HANDSHAKES),
            starting: Semaphore::new(MOST_STARTING),
            settled: RefCell::default(),
        })
    }

    /// Room for one more request, for as long as anything of it is held. `None` when there is none.
    pub fn admit(&self) -> Option<OwnedSemaphorePermit> {
        self.requests.clone().try_acquire_owned().ok()
    }

    pub fn settled(&self, start: &str) -> Option<ClientResponse> {
        self.settled.borrow().get(start).cloned()
    }

    /// Before a start is settled, or could turn out to be.
    pub fn has_room(&self) -> io::Result<()> {
        if self.settled.borrow().len() < MOST_SETTLED {
            return Ok(());
        }
        Err(refused_as(
            NOT_NOW,
            format!(
                "this machine remembers {MOST_SETTLED} starts of yours that it refused or that were cancelled, and has no \
                 room for more until its daemon starts again"
            ),
        ))
    }

    /// The answer to this start from now on.
    pub fn settle(&self, start: String, mut answer: ClientResponse) -> ClientResponse {
        if let ClientResponse::Error { message, .. } = &mut answer
            && let Some((end, _)) = message.char_indices().nth(LONGEST_REASON)
        {
            message.truncate(end);
            message.push('…');
            message.shrink_to_fit();
        }
        self.settled.borrow_mut().insert(start, answer.clone());
        answer
    }
}

pub struct Guests {
    /// By ID, those that were trusted at some time.
    machines: RefCell<HashMap<String, Rc<Guest>>>,
    starting: Semaphore,
}

impl Default for Guests {
    fn default() -> Self {
        Self {
            machines: RefCell::default(),
            starting: Semaphore::new(MOST_STARTING_FOR_ALL),
        }
    }
}

impl Guests {
    /// Only one that is trusted: a hub can make up any number of others.
    pub fn get(&self, machine_id: &str) -> Rc<Guest> {
        let mut machines = self.machines.borrow_mut();
        let guest = machines.entry(machine_id.to_owned());
        guest.or_insert_with(Guest::new).clone()
    }

    /// Run what a start of this machine's waits for, once it is its turn.
    pub async fn in_turn<T>(&self, guest: &Guest, what: impl Future<Output = T>) -> T {
        let _turn = guest.starting.acquire().await;
        let _turn_of_all = self.starting.acquire().await;
        what.await
    }
}

#[cfg(test)]
mod tests {
    use super::{Guests, LONGEST_REASON, MOST_REQUESTS, MOST_SETTLED, MOST_STARTING};
    use crate::daemon::refusal;
    use crate::daemon::requests::invalid;
    use crate::daemon::run_for::is_final;
    use crate::wire::ClientResponse;
    use std::cell::Cell;
    use std::future::{pending, ready};
    use std::pin::pin;
    use std::task::{Context, Waker};

    #[test]
    fn what_is_held_for_one_machine_leaves_no_less_room_for_another() {
        let guests = Guests::default();
        let [busy, other] = ["a", "b"].map(|it| guests.get(it));
        let mut held: Vec<_> = (0..MOST_REQUESTS).map_while(|_| busy.admit()).collect();
        assert_eq!(held.len(), MOST_REQUESTS);
        assert!(guests.get("a").admit().is_none());
        assert!(other.admit().is_some());
        held.pop();
        assert!(busy.admit().is_some());
    }

    #[test]
    fn at_the_limit_nothing_final_is_forgotten_and_nothing_new_is_settled() {
        let guest = Guests::default().get("a");
        let said = |code: ClientResponse| serde_json::to_value(code).unwrap();
        for number in 0..MOST_SETTLED {
            guest.has_room().unwrap();
            let long = refusal(&invalid("é".repeat(100_000)));
            let kept = guest.settle(number.to_string(), long);
            assert_eq!(
                said(guest.settled(&number.to_string()).unwrap()),
                said(kept)
            );
        }
        let ClientResponse::Error { message, .. } = guest.settled("0").unwrap() else {
            panic!("it was refused");
        };
        assert_eq!(message.chars().count(), LONGEST_REASON + 1);
        assert!(!is_final(&refusal(&guest.has_room().unwrap_err())));
    }

    #[test]
    fn a_machine_whose_starts_hang_holds_up_only_its_own() {
        let guests = Guests::default();
        let [busy, other] = ["a", "b"].map(|it| guests.get(it));
        let context = &mut Context::from_waker(Waker::noop());
        let mut hanging: Vec<_> = (0..MOST_STARTING)
            .map(|_| Box::pin(guests.in_turn(&busy, pending::<()>())))
            .collect();
        for it in &mut hanging {
            assert!(it.as_mut().poll(context).is_pending());
        }
        let begun = Cell::new(false);
        let mut next = pin!(guests.in_turn(&busy, async { begun.set(true) }));
        assert!(next.as_mut().poll(context).is_pending() && !begun.get());
        assert!(
            pin!(guests.in_turn(&other, ready(())))
                .poll(context)
                .is_ready()
        );
        hanging.pop();
        assert!(next.as_mut().poll(context).is_ready());
    }
}
