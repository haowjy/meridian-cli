//! Requests between this machine and the others that it trusts. Each is a connection of its own through the hub
//! (`hub/peer.rs`), and what is said on it are the JSON lines that a client on this machine speaks.

use super::hub_problems::{failed, invalid, problem};
use super::link::Phase;
use super::peers::{Known, TrustedPeer};
use super::{Daemon, refusal};
use crate::hub::frame::CircuitEnd;
use crate::hub::keys::Device;
use crate::hub::peer::{self, Failed, Peer, Trusted};
use crate::hub::stream::{Circuits, Incoming};
use crate::limits::Origin;
use crate::transport::Connection;
use crate::wire::{self, ClientRequest, ClientResponse, Opening, refused_as, unix};
use serde::de::IgnoredAny;
use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, timeout};

/// With one machine at a time. One more waits its turn.
const MOST_HANDSHAKES: usize = 8;
/// How long one that failed keeps its turn. A hub can repeat a trusted machine's opening as fast as it likes, and
/// answering each takes this thread about a millisecond.
const AFTER_FAILED: Duration = Duration::from_secs(1);
/// For a request to come once there is a connection, and for all that follows the answer.
const REQUEST_LIMIT: Duration = Duration::from_secs(10);
/// How long a ping may take once there is a connection.
const PING_LIMIT: Duration = Duration::from_secs(10);
/// How long a caller waits for a machine that was there a moment ago.
const COMING_BACK: Duration = Duration::from_secs(5);
const AGAIN: Duration = Duration::from_millis(200);

impl From<&TrustedPeer> for Trusted {
    fn from(peer: &TrustedPeer) -> Self {
        Self {
            machine_id: peer.machine_id.clone(),
            fingerprint: peer.fingerprint,
        }
    }
}

/// Said in full before it is dropped, or the other side takes the answer for cut off.
async fn finish(connection: Connection<impl AsyncRead + AsyncWrite + Unpin>) {
    let _ = timeout(REQUEST_LIMIT, connection.finish()).await;
}

impl Daemon {
    /// Until the connection to the hub is over.
    pub async fn take_circuits(self: Rc<Self>, circuits: Circuits, device: Rc<Device>) {
        let mut turns = HashMap::new();
        while let Some(incoming) = circuits.accept().await {
            // Dropped, it is refused.
            if self.trusts(incoming.from()).is_none() {
                continue;
            }
            let from = incoming.from().to_owned();
            let turns = turns.entry(from);
            let turns = turns.or_insert_with(|| Rc::new(Semaphore::new(MOST_HANDSHAKES)));
            spawn_local(
                self.clone()
                    .answer_machine(incoming, device.clone(), turns.clone()),
            );
        }
    }

    /// As its owner has it now. Nobody is, when the file can't be read.
    fn trusts(&self, machine_id: &str) -> Option<Trusted> {
        let trusted = self.hub_files().trusted().ok()?;
        let peer = trusted.iter().find(|it| it.machine_id == machine_id);
        peer.map(Trusted::from)
    }

    /// Whoever loses its trust meanwhile loses the circuit ([`Circuits::cut`]), and with that all of this fails.
    async fn answer_machine(
        self: Rc<Self>,
        incoming: Incoming,
        device: Rc<Device>,
        turns: Rc<Semaphore>,
    ) {
        let peer = {
            let Ok(_turn) = turns.acquire().await else {
                return;
            };
            let Some(trusted) = self.trusts(incoming.from()) else {
                return;
            };
            let Ok(peer) = peer::accept(incoming, &device, &trusted).await else {
                return sleep(AFTER_FAILED).await;
            };
            peer
        };
        let mut connection = Connection::new(peer);
        let asked = timeout(REQUEST_LIMIT, connection.receive::<IgnoredAny>()).await;
        if matches!(asked, Err(_) | Ok(Ok(None))) {
            return;
        }
        let refused = refused_as(
            "nothing_remote",
            "this machine's Meridian does nothing for other machines yet",
        );
        if connection.send(&refusal(&refused)).await.is_ok() {
            finish(connection).await;
        }
    }

    /// Whether the daemon of a trusted machine can be asked, and what it says.
    pub async fn ping_machine(&self, who: &str) -> io::Result<ClientResponse> {
        let (name, peer) = self.reach(who).await?;
        let mut connection = Connection::new(peer);
        let ask = async {
            let ping = ClientRequest::Ping { machine: None };
            connection
                .send(&Opening::client(Origin::owner(), None, ping))
                .await?;
            connection.receive().await
        };
        let late = |_| {
            let message = format!("{name} is connected and doesn't answer");
            io::Error::new(io::ErrorKind::TimedOut, message)
        };
        let answer: Option<_> = timeout(PING_LIMIT, ask).await.map_err(late)??;
        let answer = answer.ok_or_else(|| {
            let message = format!("{name} left without an answer");
            io::Error::new(io::ErrorKind::UnexpectedEof, message)
        })?;
        spawn_local(finish(connection));
        match answer {
            ClientResponse::Error { message, code } => {
                Err(wire::refusal(format!("{name} answers: {message}"), code))
            }
            answer => Ok(answer),
        }
    }

    /// A connection to a machine that is trusted, and what it is called here. Until there is one nothing has been
    /// asked, so failing to get one can be tried again.
    ///
    /// A machine that has just come back can still look offline, and so can all of them just after this one has. So
    /// one that the hub shows as online, as it does for up to 45 seconds after it was lost, is waited for a moment. One
    /// that has been away for longer isn't.
    pub async fn reach(&self, who: &str) -> io::Result<(String, Peer)> {
        let until = Instant::now() + COMING_BACK;
        loop {
            // Each time, as it may have been removed.
            let trusted = self.hub_files().trusted()?;
            let peer = trusted.iter().find(|it| it.is_meant_by(who));
            let peer = peer.ok_or_else(|| {
                invalid(format!(
                    "no machine {who} is trusted here. `meridian-next hub list` shows those that are"
                ))
            })?;
            let gone = Failed::Circuit(CircuitEnd::HubGone);
            let failed = match self.link.online() {
                None => gone,
                Some((circuits, device)) => {
                    match peer::connect(&circuits, &device, &peer.into()).await {
                        Ok(connected) => return Ok((peer.name.clone(), connected)),
                        Err(failed) => failed,
                    }
                }
            };
            let left = until.saturating_duration_since(Instant::now());
            if !self.may_come(&peer.machine_id, &failed, left) {
                return Err(self.unreachable(&peer.name, &failed));
            }
            sleep(AGAIN).await;
        }
    }

    /// Whether what is missing may be there within this time.
    fn may_come(&self, machine_id: &str, failed: &Failed, left: Duration) -> bool {
        use CircuitEnd::{HubGone, MachineGone, Offline};
        if left.is_zero() || !matches!(failed, Failed::Circuit(HubGone | MachineGone | Offline)) {
            return false;
        }
        let view = self.link.view();
        match view.phase {
            Phase::Off | Phase::Unusable => false,
            Phase::Dialing => true,
            Phase::Waiting { next_try } => next_try <= unix() + left.as_secs(),
            Phase::Connected { .. } => match view.known.get(machine_id) {
                Some(Known::Machine(it)) => it.online,
                _ => false,
            },
        }
    }

    fn unreachable(&self, name: &str, why: &Failed) -> io::Error {
        if !self.link.is_connected() {
            return self.not_connected();
        }
        // The person gets no reason that a hub could have made up. It may still help whoever looks for the fault.
        if let Some(source) = why.source() {
            super::daemon_log!("no connection with {name}: {source}");
        }
        let code = match why {
            Failed::Circuit(CircuitEnd::Offline | CircuitEnd::MachineGone) => "machine_offline",
            Failed::Unproven(_) => "machine_unproven",
            _ => "machine_unreachable",
        };
        let message = format!("there is no connection with {name}: {why}");
        failed(&problem(code, message, "Nothing was sent to it."))
    }
}
