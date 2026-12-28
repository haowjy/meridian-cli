//! What another machine asks. Each request is a connection of its own through the hub (`hub/peer.rs`), and what is said
//! on it are the JSON lines that a client on this machine speaks. It is answered as one from here is, once it is settled
//! whom it is from and what they may do. Asking another machine is `forward.rs`.
//!
//! **A machine that fails handshakes waits for its next** (`AFTER_FAILED`). A hub can repeat a trusted machine's
//! opening without end, and each takes the daemon's one thread up to a millisecond.

use super::guests::Guest;
use super::peers::TrustedPeer;
use super::{Daemon, refusal};
use crate::config::schema::RemoteAccess;
use crate::hub::keys::{Device, Kind};
use crate::hub::peer::{self, Trusted};
use crate::hub::stream::{Circuits, Incoming};
use crate::limits::{
    Authority, Caller, Claim, Elsewhere, Limits, Origin, Sandbox, Who, is_handle, refused,
};
use crate::registry::{OperationSpec, lookup};
use crate::transport::{Connection, is_random_id};
use crate::wire::{ClientHello, ClientRequest, Opening, RemoteScope, refused_as};
use serde_json::Value;
use std::io;
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

/// How long one that failed keeps its turn. A hub can repeat a trusted machine's opening as fast as it likes, and
/// answering each takes this thread about a millisecond.
const AFTER_FAILED: Duration = Duration::from_secs(1);
/// For a request to come once there is a connection, and for all that follows the answer.
const REQUEST_LIMIT: Duration = Duration::from_secs(10);

/// How a request came, which is what decides whose it can be.
pub enum Via {
    /// A client on this machine.
    Local,
    /// The connection with a machine, as it was trusted when it proved its key.
    Machine { trusted: Trusted, kind: Kind },
}

impl From<&TrustedPeer> for Trusted {
    fn from(peer: &TrustedPeer) -> Self {
        Self {
            machine_id: peer.machine_id.clone(),
            fingerprint: peer.fingerprint,
        }
    }
}

/// Said in full before it is dropped, or the other side takes the answer for cut off.
pub async fn finish(connection: Connection<impl AsyncRead + AsyncWrite + Unpin>) {
    let _ = timeout(REQUEST_LIMIT, connection.finish()).await;
}

impl Daemon {
    /// Until the connection to the hub is over.
    pub async fn take_circuits(self: Rc<Self>, circuits: Circuits, device: Rc<Device>) {
        while let Some(incoming) = circuits.accept().await {
            // Dropped, it is refused.
            if self.trusts(incoming.from()).is_none() {
                continue;
            }
            let guest = self.guests.get(incoming.from());
            let Some(place) = guest.admit() else {
                continue;
            };
            let answering = self.clone().answer_machine(incoming, device.clone(), guest);
            spawn_local(async move {
                answering.await;
                drop(place);
            });
        }
    }

    /// As its owner has it now. Nobody is, when the file can't be read.
    pub fn trusts(&self, machine_id: &str) -> Option<Trusted> {
        let trusted = self.hub_files().trusted().ok()?;
        let peer = trusted.iter().find(|it| it.machine_id == machine_id);
        peer.map(Trusted::from)
    }

    /// Whoever loses its trust meanwhile loses the circuit ([`Circuits::cut`]), and with that all of this ends.
    async fn answer_machine(
        self: Rc<Self>,
        incoming: Incoming,
        device: Rc<Device>,
        guest: Rc<Guest>,
    ) {
        let (trusted, peer) = {
            let Ok(_turn) = guest.handshakes.acquire().await else {
                return;
            };
            let Some(trusted) = self.trusts(incoming.from()) else {
                return;
            };
            let Ok(peer) = peer::accept(incoming, &device, &trusted).await else {
                return sleep(AFTER_FAILED).await;
            };
            (trusted, peer)
        };
        let kind = peer.kind();
        let mut connection = Connection::new(peer);
        let asked = timeout(REQUEST_LIMIT, connection.receive::<Value>()).await;
        let Ok(Ok(Some(asked))) = asked else {
            return;
        };
        let answered = match readable(asked) {
            Ok(hello) => {
                let via = Via::Machine { trusted, kind };
                self.clone()
                    .serve_client(&mut connection, hello, via, None)
                    .await
            }
            Err(error) => connection.send(&refusal(&error)).await,
        };
        if answered.is_ok() {
            finish(connection).await;
        }
        self.forget_closed();
    }

    /// Who asks from another machine, and what they may do here now. That machine says which of its callers it is, and
    /// is believed as far as it is trusted: one whose program is taken over can ask as its owner.
    pub fn identify_elsewhere(
        &self,
        from: &Trusted,
        kind: Kind,
        origin: &Origin,
        operation: &OperationSpec,
    ) -> io::Result<Caller> {
        let trusted = self.hub_files().trusted().unwrap_or_default();
        let peer = trusted.iter().find(|it| Trusted::from(*it) == *from);
        let peer = peer.ok_or_else(|| {
            refused_as("not_trusted", "this machine doesn't trust yours any more")
        })?;
        let who = match &origin.claim {
            Claim::Elsewhere(who) if who.is_plain() => who.clone(),
            _ => return Err(refused("the request doesn't say which of its callers asks")),
        };
        Ok(Caller {
            authority: match operation.remote_scope {
                // Whatever the settings say, or neither machine could ever be done with the other. A start may be one that
                // was asked for before, and goes by them once it is known to be new.
                RemoteScope::Agreed | RemoteScope::Spawn => Authority::Stranger { ceiling: None },
                scope => self.remote_policy()?.authority(scope, kind, &who)?,
            },
            who,
            machine: Some(Elsewhere {
                machine_id: peer.machine_id.clone(),
                name: peer.name.clone(),
            }),
        })
    }

    /// Not by what was read before: that could allow what the owner has just forbidden.
    pub fn remote_policy(&self) -> io::Result<Policy> {
        let config = self.configuration(None).map_err(|_| {
            refused_as(
                "remote_policy_unknown",
                "this machine's configuration can't be read, so it doesn't know what others may do here",
            )
        })?;
        let hub = &config.user_config.hub;
        Ok(Policy::new(hub.remote_access, hub.remote_sandbox_ceiling))
    }
}

/// What this machine's owner lets others do here. **Everything that goes by those settings asks here**: a request to
/// look or to change something, a start, and what was accepted, right before its CLI begins.
pub struct Policy {
    access: RemoteAccess,
    ceiling: Option<Sandbox>,
}

fn denied(why: &str) -> io::Error {
    refused_as("remote_policy_denied", why)
}

impl Policy {
    fn new(access: RemoteAccess, ceiling: Option<Sandbox>) -> Self {
        Self {
            access,
            // What a harness does by default counts as the widest, too.
            ceiling: ceiling.filter(|it| *it < Sandbox::DangerFullAccess),
        }
    }

    /// Whether anybody on another machine may ask for something of this kind.
    fn lets(&self, scope: RemoteScope) -> io::Result<()> {
        match (scope, self.access) {
            (_, RemoteAccess::Off) => {
                Err(denied("this machine lets no other one ask for anything"))
            }
            (RemoteScope::None | RemoteScope::Agreed, _) => {
                Err(denied("no other machine may ask for this here"))
            }
            (RemoteScope::Read, _) | (_, RemoteAccess::Full) => Ok(()),
            (_, RemoteAccess::ReadOnly) => Err(denied(
                "this machine lets other ones only look (`hub.remote_access` is read-only)",
            )),
        }
    }

    /// What this caller may do, if they may ask for something of this kind at all.
    pub fn authority(&self, scope: RemoteScope, kind: Kind, who: &Who) -> io::Result<Authority> {
        self.lets(scope)?;
        let ceiling = self.ceiling;
        match (who, kind) {
            // Whatever runs in it can say that it is the owner.
            (Who::Owner, Kind::Sandbox) => Err(denied(
                "your machine is trusted as a sandbox, and only an agent asks from one",
            )),
            (Who::Owner, Kind::Machine) => Ok(Authority::Owner { ceiling }),
            (Who::Thread(_) | Who::Python(_), _) => Ok(Authority::Stranger { ceiling }),
        }
    }

    /// Whether what was accepted with these limits may still begin.
    pub fn may_begin(&self, limits: &Limits) -> io::Result<()> {
        self.lets(RemoteScope::Spawn)?;
        if self.ceiling.is_some_and(|it| it < limits.sandbox) {
            return Err(denied(
                "this machine holds what others start to a narrower sandbox by now (`hub.remote_sandbox_ceiling`)",
            ));
        }
        Ok(())
    }
}

/// A newer build may ask for what this one has never heard of.
fn readable(asked: Value) -> io::Result<ClientHello> {
    let op = asked["client"]["request"]["op"].as_str();
    if let Some(op) = op.filter(|it| lookup(it).is_none()) {
        let message = format!(
            "this machine's Meridian ({}) doesn't know {op:?}: it is older than the one that asks. Upgrade it",
            crate::wire::BUILD
        );
        return Err(refused_as("unknown_operation", message));
    }
    let Opening::Client(mut hello) = serde_json::from_value(asked)? else {
        return Err(refused("another machine only asks as a client"));
    };
    // They are kept here, so they are what every Meridian makes and nothing else.
    let named = match &hello.request {
        ClientRequest::RemoteStart(start) => is_handle(&start.handle),
        ClientRequest::RemoteCancel { start } | ClientRequest::RemoteKnown { start } => {
            is_random_id(start)
        }
        _ => true,
    };
    if !named || !hello.key.as_deref().is_none_or(is_random_id) {
        return Err(refused("the request's key isn't one that a Meridian makes"));
    }
    let target = hello.request.target_mut();
    if hello.machine.is_some() || target.is_some_and(|it| it.contains('/')) {
        return Err(refused("this machine passes nothing on to a third one"));
    }
    Ok(*hello)
}

#[cfg(test)]
mod tests {
    use super::Policy;
    use crate::config::schema::RemoteAccess;
    use crate::hub::keys::Kind;
    use crate::limits::{Authority, Sandbox, Who};
    use crate::registry::lookup;

    /// What each of an operation's callers gets: the owner of a machine, its agent, and a sandbox's two.
    fn of(op: &str, access: RemoteAccess, ceiling: Option<Sandbox>) -> [String; 4] {
        let agent = Who::Thread("p1".to_owned());
        let callers = [
            (Kind::Machine, Who::Owner),
            (Kind::Machine, agent.clone()),
            (Kind::Sandbox, Who::Owner),
            (Kind::Sandbox, agent),
        ];
        callers.map(|(kind, who)| {
            let policy = Policy::new(access, ceiling);
            match policy.authority(lookup(op).unwrap().remote_scope, kind, &who) {
                Ok(Authority::Owner { ceiling: None }) => "owner".to_owned(),
                Ok(Authority::Owner { ceiling: Some(it) }) => format!("owner to {it:?}"),
                Ok(Authority::Stranger { ceiling: None }) => "agent".to_owned(),
                Ok(Authority::Stranger { ceiling: Some(it) }) => format!("agent to {it:?}"),
                Ok(Authority::Agent(_)) => "agent of here".to_owned(),
                Err(_) => "-".to_owned(),
            }
        })
    }

    #[test]
    fn what_another_machine_may_do_follows_from_its_kind_the_operation_and_the_settings() {
        use RemoteAccess::{Full, Off, ReadOnly};
        let writes = Some(Sandbox::WorkspaceWrite);
        for (op, access, ceiling, expected) in [
            ("spawn.show", Full, None, ["owner", "agent", "-", "agent"]),
            (
                "spawn.show",
                ReadOnly,
                None,
                ["owner", "agent", "-", "agent"],
            ),
            ("spawn.show", Off, None, ["-"; 4]),
            (
                "thread.message",
                Full,
                None,
                ["owner", "agent", "-", "agent"],
            ),
            ("thread.message", ReadOnly, None, ["-"; 4]),
            ("spawn.cancel", Full, None, ["owner", "agent", "-", "agent"]),
            (
                "spawn.cancel",
                Full,
                writes,
                [
                    "owner to WorkspaceWrite",
                    "agent to WorkspaceWrite",
                    "-",
                    "agent to WorkspaceWrite",
                ],
            ),
            (
                "spawn.cancel",
                Full,
                Some(Sandbox::DangerFullAccess),
                ["owner", "agent", "-", "agent"],
            ),
            (
                "spawn.cancel",
                Full,
                Some(Sandbox::Default),
                ["owner", "agent", "-", "agent"],
            ),
            ("spawn.cancel", ReadOnly, None, ["-"; 4]),
            ("spawn.create", Full, None, ["-"; 4]),
            ("remote.start", Full, None, ["owner", "agent", "-", "agent"]),
            ("remote.start", ReadOnly, None, ["-"; 4]),
            ("remote.start", Off, None, ["-"; 4]),
            ("daemon.stop", Full, None, ["-"; 4]),
            ("config.show", Full, None, ["-"; 4]),
            ("hub.trust", Full, None, ["-"; 4]),
        ] {
            assert_eq!(
                of(op, access, ceiling),
                expected,
                "{op} {access:?} {ceiling:?}"
            );
        }
    }
}
