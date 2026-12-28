//! Two machines that speak with each other through a real `hub serve`.

use super::serving::Hub;
use super::{Mine, in_runtime};
use meridian::hub::frame::CircuitEnd;
use meridian::hub::peer::{self, Failed, Peer};
use meridian::hub::socket::{Ended, Outbox, Socket};
use meridian::hub::stream::{Circuits, Line};
use std::io;
use std::rc::Rc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, split};
use tokio::join;
use tokio::task::{JoinHandle, spawn_local};
use tokio::time::sleep;

const MIB: usize = 1 << 20;

/// A machine that is connected to the hub, as a daemon would be.
struct Here {
    mine: Mine,
    circuits: Circuits,
    link: JoinHandle<Ended>,
}

impl Here {
    async fn new(hub: &Hub, name: &str) -> Self {
        let mine = Mine::new(name);
        mine.enroll(hub, &hub.token(&[])).await.unwrap();
        Self::connect(hub, mine).await
    }

    async fn connect(hub: &Hub, mine: Mine) -> Self {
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
        // Before that, the hub tells the others that this machine isn't there.
        while !circuits.is_ready() {
            sleep(Duration::from_millis(1)).await;
        }
        Self {
            mine,
            circuits,
            link,
        }
    }

    async fn call(&self, other: &Mine) -> Result<Peer, Failed> {
        let Mine { key, identity, .. } = &self.mine;
        peer::connect(&self.circuits, key, identity, &other.identity).await
    }

    async fn answer(&self, other: &Mine) -> Result<Peer, Failed> {
        let incoming = self.circuits.accept().await.unwrap();
        assert_eq!(incoming.from(), other.id());
        let Mine { key, identity, .. } = &self.mine;
        peer::accept(incoming, key, identity, &other.identity).await
    }

    async fn meet(&self, other: &Self) -> (Peer, Peer) {
        let (one, two) = join!(self.call(&other.mine), other.answer(&self.mine));
        (one.unwrap(), two.unwrap())
    }
}

/// Says this much and that this is all, while it reads until the other side does.
async fn exchange(peer: Peer, with: u8, length: usize) -> Vec<u8> {
    let (mut reader, mut writer) = split(peer);
    let write = async {
        writer.write_all(&vec![with; length]).await.unwrap();
        writer.shutdown().await.unwrap();
    };
    let mut heard = Vec::new();
    let (_, read) = join!(write, reader.read_to_end(&mut heard));
    read.unwrap();
    heard
}

fn why(problem: &io::Error) -> Option<CircuitEnd> {
    CircuitEnd::of(problem)
}

#[test]
fn both_directions_carry_more_than_a_window_at_once() {
    in_runtime(async {
        let hub = Hub::start();
        let (a, b) = (Here::new(&hub, "a").await, Here::new(&hub, "b").await);
        // Either one opens.
        for (one, two) in [(&a, &b), (&b, &a)] {
            let (one, two) = one.meet(two).await;
            let (heard, other) = join!(exchange(one, 1, 4 * MIB), exchange(two, 2, 4 * MIB));
            assert!(heard == vec![2; 4 * MIB] && other == vec![1; 4 * MIB]);
        }
    });
}

#[test]
fn a_reader_that_waits_holds_up_only_its_own_connection() {
    in_runtime(async {
        let hub = Hub::start();
        let (a, b) = (Here::new(&hub, "a").await, Here::new(&hub, "b").await);
        let (mut slow, mut slow_reader) = a.meet(&b).await;
        let (fast, fast_reader) = a.meet(&b).await;
        let slow = spawn_local(async move {
            slow.write_all(&vec![3; 2 * MIB]).await.unwrap();
            slow.shutdown().await.unwrap();
        });
        let (heard, other) = join!(exchange(fast, 1, 8 * MIB), exchange(fast_reader, 2, MIB));
        assert!(heard.len() == MIB && other.len() == 8 * MIB);
        assert!(!slow.is_finished(), "nobody has read it");
        let mut heard = Vec::new();
        slow_reader.read_to_end(&mut heard).await.unwrap();
        slow.await.unwrap();
        assert!(heard == vec![3; 2 * MIB]);
    });
}

#[test]
fn connections_end_with_the_hub_and_none_goes_on_over_a_new_one() {
    in_runtime(async {
        let mut hub = Hub::start();
        let (a, b) = (Here::new(&hub, "a").await, Here::new(&hub, "b").await);
        let (mut one, mut two) = a.meet(&b).await;
        hub.kill();
        for peer in [&mut one, &mut two] {
            let problem = peer.read_u8().await.unwrap_err();
            assert_eq!(why(&problem), Some(CircuitEnd::HubGone));
        }
        let made = a.call(&b.mine).await.map(drop);
        assert!(matches!(made, Err(Failed::Circuit(CircuitEnd::HubGone))));
        assert!(b.circuits.accept().await.is_none());

        hub.restart();
        let (a, b) = join!(Here::connect(&hub, a.mine), Here::connect(&hub, b.mine));
        a.meet(&b).await;
        let problem = one.write_all(&[1; MIB]).await.unwrap_err();
        assert_eq!(why(&problem), Some(CircuitEnd::HubGone));
    });
}

#[test]
fn a_revoked_machine_loses_its_connections_and_no_others_do() {
    in_runtime(async {
        let hub = Hub::start();
        let [lost, b, c] = ["lost", "b", "c"].map(|name| Here::new(&hub, name));
        let (lost, b, c) = join!(lost, b, c);
        let (_one, mut two) = lost.meet(&b).await;
        let (three, four) = b.meet(&c).await;
        hub.admin(&["revoke", "lost"]);
        let problem = two.read_u8().await.unwrap_err();
        assert_eq!(why(&problem), Some(CircuitEnd::MachineGone));
        assert!(matches!(lost.link.await.unwrap(), Ended::Closed(_)));
        let made = b.call(&lost.mine).await.map(drop);
        assert!(matches!(
            made,
            Err(Failed::Circuit(CircuitEnd::UnknownMachine))
        ));
        let (heard, other) = join!(exchange(three, 1, MIB), exchange(four, 2, MIB));
        assert!(heard.len() == MIB && other.len() == MIB);
    });
}

#[test]
fn nobody_is_reached_who_isnt_there_or_isnt_who_was_meant() {
    in_runtime(async {
        let hub = Hub::start();
        let (a, b) = (Here::new(&hub, "a").await, Here::new(&hub, "b").await);
        let away = Mine::new("away");
        away.enroll(&hub, &hub.token(&[])).await.unwrap();
        let ended = |made: Result<Peer, Failed>| match made.map(drop) {
            Err(Failed::Circuit(end)) => end,
            other => panic!("{other:?}"),
        };
        assert_eq!(ended(a.call(&away).await), CircuitEnd::Offline);
        let nobody = Mine::new("nobody");
        assert_eq!(ended(a.call(&nobody).await), CircuitEnd::UnknownMachine);
        assert!(matches!(
            a.call(&a.mine).await.map(drop),
            Err(Failed::Itself)
        ));
        let (made, ()) = join!(a.call(&b.mine), async {
            drop(b.circuits.accept().await.unwrap());
        });
        assert_eq!(ended(made), CircuitEnd::Refused);

        // The machines that the hub knows, with another key than the caller requires.
        let [other_a, other_b] = [&a, &b].map(|here| Mine::with_id(here.mine.id(), "other"));
        let (one, two) = join!(a.call(&other_b), b.answer(&a.mine));
        // They don't even mean the same two machines.
        let one = one.map(drop);
        assert!(matches!(one, Err(Failed::Disagree)), "{one:?}");
        let two = two.map(drop);
        assert!(matches!(two, Err(Failed::Disagree)), "{two:?}");
        let (one, two) = join!(a.call(&b.mine), b.answer(&other_a));
        let one = one.map(drop);
        assert!(matches!(one, Err(Failed::Disagree)), "{one:?}");
        let two = two.map(drop);
        assert!(matches!(two, Err(Failed::Disagree)), "{two:?}");
        // And the hub's connections are none the worse for it.
        a.meet(&b).await;
    });
}
