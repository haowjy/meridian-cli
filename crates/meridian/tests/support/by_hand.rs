//! A machine that a test plays by hand: it speaks the protocols itself, and says and leaves out what it likes.

#![allow(dead_code, reason = "not every test needs all of it")]

use super::serving::Hub;
use meridian::hub::dial::{self, Welcomed};
use meridian::hub::frame::{Named, Names, Status};
use meridian::hub::keys::{Device, Identity, Kind, SigningKey, Token};
use meridian::hub::peer::{self, Failed, Peer, Trusted};
use meridian::hub::socket::{Address, Ended, Outbox, Socket};
use meridian::hub::stream::{Circuits, Line};
use meridian::machine::Machine;
use meridian::transport::{Home, random_id};
use std::rc::Rc;
use std::sync::Arc;
use tokio::task::{JoinHandle, spawn_local};

pub fn address(hub: &Hub) -> Address {
    Address::parse(&hub.url()).unwrap()
}

/// A machine, as its files make it.
#[derive(Clone)]
pub struct Mine {
    pub key: Arc<SigningKey>,
    pub identity: Identity,
    pub names: Names,
    pub instance: String,
}

impl Mine {
    pub fn new(name: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let home = Home::open(home.path()).unwrap();
        let machine = Machine::read_or_create(&home).unwrap();
        assert_eq!(machine, Machine::read_or_create(&home).unwrap());
        Self::with_id(&machine.id, name)
    }

    pub fn with_id(id: &str, name: &str) -> Self {
        let key = SigningKey::generate();
        Self {
            identity: Identity::sign(&key, id, Kind::Machine),
            key: Arc::new(key),
            names: Names {
                name: name.to_owned(),
                was: Vec::new(),
            },
            instance: random_id().unwrap(),
        }
    }

    /// The same files on another machine.
    pub fn copied(&self) -> Self {
        Self {
            instance: random_id().unwrap(),
            ..self.clone()
        }
    }

    pub fn id(&self) -> &str {
        &self.identity.machine_id
    }

    pub async fn enroll(&self, hub: &Hub, token: &Token) -> Result<Named, Ended> {
        let greeted = dial::greet(&address(hub), None, token.hub_id).await?;
        let (key, identity) = (self.key.clone(), self.identity.clone());
        greeted
            .enroll(key, token.clone(), identity, self.names.clone())
            .await
    }

    pub async fn connect(&self, hub: &Hub) -> Result<Connected, Ended> {
        let greeted = dial::greet(&address(hub), None, hub.id).await?;
        let (key, id, run) = (
            self.key.clone(),
            self.id().to_owned(),
            self.instance.clone(),
        );
        let status = Status::default();
        let hello = greeted.hello(key, id, run, self.names.clone(), status);
        let Welcomed { socket, named } = hello.await?;
        Ok(Connected { socket, named })
    }
}

pub struct Connected {
    pub socket: Socket,
    pub named: Named,
}

impl Mine {
    pub fn device(&self) -> Device {
        Device {
            key: self.key.clone(),
            identity: self.identity.clone(),
        }
    }

    pub fn trusted(&self) -> Trusted {
        Trusted {
            machine_id: self.id().to_owned(),
            fingerprint: self.identity.fingerprint(),
        }
    }
}

/// A machine that is connected to the hub, as a daemon would be.
pub struct Here {
    pub mine: Mine,
    pub circuits: Circuits,
    pub link: JoinHandle<Ended>,
}

impl Here {
    pub async fn new(hub: &Hub, name: &str) -> Self {
        Self::of_kind(hub, name, Kind::Machine).await
    }

    pub async fn of_kind(hub: &Hub, name: &str, kind: Kind) -> Self {
        let mut mine = Mine::new(name);
        mine.identity = Identity::sign(&mine.key, mine.id(), kind);
        let token = hub.token(&["--kind", kind.name()]);
        mine.enroll(hub, &token).await.unwrap();
        Self::connect(hub, mine).await
    }

    pub async fn connect(hub: &Hub, mine: Mine) -> Self {
        let socket = mine.connect(hub).await.unwrap().socket;
        let outbox = Rc::new(Outbox::default());
        let line = Line::new(outbox.clone());
        let circuits = line.circuits();
        let link = spawn_local(async move {
            let Socket {
                mut sender,
                mut receiver,
            } = socket;
            let listen = async {
                loop {
                    let received = receiver.receive_any().await;
                    if let Err(ended) = received.and_then(|it| line.take(it)) {
                        return ended;
                    }
                }
            };
            tokio::select! {
                ended = listen => ended,
                ended = sender.work(&outbox, || line.next()) => ended.unwrap_err(),
            }
        });
        Self {
            mine,
            circuits,
            link,
        }
    }

    pub async fn call(&self, other: &Mine) -> Result<Peer, Failed> {
        self.call_trusted(&other.trusted()).await
    }

    pub async fn call_trusted(&self, other: &Trusted) -> Result<Peer, Failed> {
        peer::connect(&self.circuits, &self.mine.device(), other).await
    }
}
