//! A machine's side of the beginning of a connection: which hub this is, and then enrolling there, coming in or
//! leaving.
//!
//! **Leaving is a signed frame on a connection opened for it**, in place of `hello`. A proxy that ends TLS can't
//! forge it, and a copy can leave without connecting as the machine, which would drive out the original.

use super::frame::{HubFrame, MachineFrame, Named, Names, PROTOCOL_VERSION, Status};
use super::keys::{HubId, Identity, Nonce, Session, SigningKey, Token};
use super::socket::{self, Address, Ended, Socket};
use crate::transport::error;
use crate::wire::BUILD;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

/// For each of the two halves: reaching the hub, and what is said then.
const LIMIT: Duration = Duration::from_secs(10);

async fn within<T>(what: impl Future<Output = Result<T, Ended>>) -> Result<T, Ended> {
    let late = |_| error(io::ErrorKind::TimedOut, "the hub doesn't answer");
    timeout(LIMIT, what).await.map_err(late)?
}

/// Signing takes up to some milliseconds, and the daemon has one thread for everyone.
async fn aside<T: Send + 'static>(what: impl FnOnce() -> T + Send + 'static) -> Result<T, Ended> {
    Ok(spawn_blocking(what).await.map_err(io::Error::other)?)
}

/// A hub that has proved which one it is.
pub struct Greeted {
    socket: Socket,
    session: Session,
}

/// Reach the hub and see that it is this one. `certificates` are trusted besides the system's.
pub async fn greet(
    address: &Address,
    certificates: Option<&Path>,
    hub_id: HubId,
) -> Result<Greeted, Ended> {
    let mut socket = within(socket::connect(address, certificates)).await?;
    let nonce = Nonce::random();
    let ask = async {
        let open = MachineFrame::Open {
            protocol_version: PROTOCOL_VERSION,
            build: BUILD.to_owned(),
            nonce: nonce.clone(),
        };
        socket.sender.send(&open).await?;
        let HubFrame::Challenge {
            protocol_version,
            hub_key,
            nonce: hub_nonce,
            sig,
            ..
        } = socket.receiver.receive().await?
        else {
            return Err(Ended::BadFrame);
        };
        let session = Session {
            hub_id,
            machine_nonce: nonce.clone(),
            hub_nonce,
            protocol_version,
        };
        let signed = session.clone();
        match aside(move || signed.is_challenge(&hub_key, &sig)).await? {
            true => Ok(session),
            false => Err(Ended::WrongHub),
        }
    };
    let session = within(ask).await?;
    Ok(Greeted { socket, session })
}

/// What an enrolled machine gets.
pub struct Welcomed {
    pub socket: Socket,
    pub named: Named,
}

impl Greeted {
    /// The key and the identity must be on disk before this, or a lost reply loses the machine. It can be repeated.
    pub async fn enroll(
        mut self,
        key: Arc<SigningKey>,
        token: Token,
        identity: Identity,
        names: Names,
    ) -> Result<Named, Ended> {
        within(async {
            let session = self.session;
            let enroll = aside(move || MachineFrame::Enroll {
                token_id: token.id(),
                proof: session.prove(&token, &identity),
                sig: session.sign_enroll(&key, &token.id(), &identity),
                identity,
                names,
            })
            .await?;
            self.socket.sender.send(&enroll).await?;
            match self.socket.receiver.receive().await? {
                HubFrame::Enrolled(named) => Ok(named),
                _ => Err(Ended::BadFrame),
            }
        })
        .await
    }

    /// Returns once the hub has it on disk.
    pub async fn leave(mut self, key: Arc<SigningKey>, machine_id: String) -> Result<(), Ended> {
        within(async {
            let session = self.session;
            let leave = aside(move || MachineFrame::Leave {
                sig: session.sign_leave(&key, &machine_id),
                machine_id,
            })
            .await?;
            self.socket.sender.send(&leave).await?;
            match self.socket.receiver.receive().await? {
                HubFrame::Left => Ok(()),
                _ => Err(Ended::BadFrame),
            }
        })
        .await
    }

    /// The other machines follow on the socket.
    pub async fn hello(
        mut self,
        key: Arc<SigningKey>,
        machine_id: String,
        instance_id: String,
        names: Names,
        status: Status,
    ) -> Result<Welcomed, Ended> {
        within(async {
            let session = self.session;
            let (id, instance) = (machine_id.clone(), instance_id.clone());
            let sig = aside(move || session.sign_hello(&key, &id, &instance)).await?;
            let hello = MachineFrame::Hello {
                machine_id,
                instance_id,
                names,
                status,
                sig,
            };
            self.socket.sender.send(&hello).await?;
            match self.socket.receiver.receive().await? {
                HubFrame::Welcome(named) => Ok(Welcomed {
                    socket: self.socket,
                    named,
                }),
                _ => Err(Ended::BadFrame),
            }
        })
        .await
    }
}
