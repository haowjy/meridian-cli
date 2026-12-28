//! Machines and a real `hub serve`, which is killed, asked twice and lied to.

#[allow(dead_code, reason = "one test needs a home")]
#[path = "support/home.rs"]
mod home;
#[path = "hub/peer.rs"]
mod peer;
#[path = "support/hub.rs"]
mod serving;

use meridian::hub::dial::{self, Welcomed};
use meridian::hub::frame::{
    HubFrame, MachineFrame, Named, Names, PROTOCOL_VERSION, Peer, Place, Refusal, Status,
};
use meridian::hub::keys::{Identity, Kind, Nonce, Session, SigningKey, Token};
use meridian::hub::socket::{self, Address, Ended, Socket};
use meridian::machine::Machine;
use meridian::transport::{Home, random_id};
use serving::Hub;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::{LocalSet, spawn_local};
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(30);

fn address(hub: &Hub) -> Address {
    Address::parse(&hub.url()).unwrap()
}

/// A machine, as its files make it.
#[derive(Clone)]
struct Mine {
    key: Arc<SigningKey>,
    identity: Identity,
    names: Names,
    instance: String,
}

impl Mine {
    fn new(name: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let home = Home::open(home.path()).unwrap();
        let machine = Machine::read_or_create(&home).unwrap();
        assert_eq!(machine, Machine::read_or_create(&home).unwrap());
        Self::with_id(&machine.id, name)
    }

    fn with_id(id: &str, name: &str) -> Self {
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
    fn copied(&self) -> Self {
        Self {
            instance: random_id().unwrap(),
            ..self.clone()
        }
    }

    fn id(&self) -> &str {
        &self.identity.machine_id
    }

    async fn enroll(&self, hub: &Hub, token: &Token) -> Result<Named, Ended> {
        let greeted = dial::greet(&address(hub), None, token.hub_id).await?;
        let (key, identity) = (self.key.clone(), self.identity.clone());
        greeted
            .enroll(key, token.clone(), identity, self.names.clone())
            .await
    }

    /// Ask to be enrolled, and hear no answer.
    async fn ask_to_enroll(&self, hub: &Hub, token: &Token) -> Socket {
        let mut socket = socket::connect(&address(hub), None).await.unwrap();
        let machine_nonce = Nonce::random();
        let open = MachineFrame::Open {
            protocol_version: PROTOCOL_VERSION,
            build: "test".to_owned(),
            nonce: machine_nonce.clone(),
        };
        socket.sender.send(&open).await.unwrap();
        let Ok(HubFrame::Challenge { nonce, .. }) = socket.receiver.receive().await else {
            panic!("no challenge");
        };
        let session = Session {
            hub_id: hub.id,
            machine_nonce,
            hub_nonce: nonce,
            protocol_version: PROTOCOL_VERSION,
        };
        let enroll = MachineFrame::Enroll {
            token_id: token.id(),
            proof: session.prove(token, &self.identity),
            identity: self.identity.clone(),
            names: self.names.clone(),
            sig: session.sign_enroll(&self.key, &token.id(), &self.identity),
        };
        socket.sender.send(&enroll).await.unwrap();
        socket
    }

    async fn leave(&self, hub: &Hub) -> Result<Place, Ended> {
        let greeted = dial::greet(&address(hub), None, hub.id).await?;
        let (id, run) = (self.id().to_owned(), self.instance.clone());
        greeted.leave(self.key.clone(), id, run).await
    }

    async fn connect(&self, hub: &Hub) -> Result<Connected, Ended> {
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

struct Connected {
    socket: Socket,
    named: Named,
}

impl Connected {
    async fn next(&mut self) -> Result<HubFrame, Ended> {
        let next = timeout(LIMIT, self.socket.receiver.receive());
        next.await.expect("the hub says something")
    }

    async fn hear_peer(&mut self, mut is_it: impl FnMut(&Peer) -> bool) -> Peer {
        loop {
            match self.next().await.unwrap() {
                HubFrame::Peer(peer) if is_it(&peer) => return *peer,
                _ => {}
            }
        }
    }

    /// Why the hub ended it.
    async fn end(&mut self) -> Ended {
        loop {
            if let Err(ended) = self.next().await {
                return ended;
            }
        }
    }
}

#[track_caller]
fn refused<T>(result: Result<T, Ended>, refusal: Refusal) {
    match result {
        Err(ended) => ended_with(&ended, refusal),
        Ok(_) => panic!("let in despite {refusal:?}"),
    }
}

#[track_caller]
fn ended_with(ended: &Ended, refusal: Refusal) {
    let is_it = matches!(ended, Ended::Closed(closed) if closed.is(refusal));
    assert!(is_it, "{ended:?} isn't {refusal:?}");
}

fn in_runtime(test: impl Future<Output = ()>) {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    LocalSet::new().block_on(&runtime, test);
}

#[test]
fn a_lost_reply_strands_nobody() {
    in_runtime(async {
        let hub = Hub::start();
        let token = hub.token(&[]);
        let machine = Mine::new("laptop");
        let socket = machine.ask_to_enroll(&hub, &token).await;
        let begun = Instant::now();
        while !hub.file(machine.id()).exists() {
            assert!(begun.elapsed() < LIMIT);
            sleep(Duration::from_millis(1)).await;
        }
        drop(socket);
        refused(
            Mine::new("thief").enroll(&hub, &token).await,
            Refusal::TokenUsed,
        );
        assert_eq!(machine.enroll(&hub, &token).await.unwrap().name, "laptop");
        assert_eq!(machine.connect(&hub).await.unwrap().named.name, "laptop");
    });
}

#[test]
fn a_hub_killed_at_any_moment_enrolls_the_machine_once() {
    in_runtime(async {
        let mut hub = Hub::start();
        let mut written = 0;
        for round in 0..16 {
            let token = hub.token(&[]);
            let machine = Mine::new("laptop");
            let _socket = machine.ask_to_enroll(&hub, &token).await;
            sleep(Duration::from_micros(300 * round)).await;
            hub.kill();
            written += usize::from(hub.file(machine.id()).exists());
            hub.restart();
            machine.enroll(&hub, &token).await.unwrap();
            refused(
                Mine::new("thief").enroll(&hub, &token).await,
                Refusal::TokenUsed,
            );
            machine.connect(&hub).await.unwrap();
        }
        println!("[HUB] of 16 enrollments, {written} were written before the kill");
    });
}

#[test]
fn a_token_that_is_used_expired_or_for_another_hub_enrolls_nobody() {
    in_runtime(async {
        let hub = Hub::start();
        let twice = hub.token(&["--uses", "2"]);
        for name in ["one", "two"] {
            Mine::new(name).enroll(&hub, &twice).await.unwrap();
        }
        refused(
            Mine::new("three").enroll(&hub, &twice).await,
            Refusal::TokenUsed,
        );
        let short = hub.token(&["--ttl", "1s"]);
        sleep(Duration::from_millis(1100)).await;
        refused(
            Mine::new("late").enroll(&hub, &short).await,
            Refusal::TokenExpired,
        );
        let made_up = Token::generate(hub.id);
        refused(
            Mine::new("liar").enroll(&hub, &made_up).await,
            Refusal::TokenUnknown,
        );
        let sandbox = hub.token(&["--kind", "sandbox"]);
        refused(
            Mine::new("machine").enroll(&hub, &sandbox).await,
            Refusal::TokenKind,
        );
        // The machine finds that this isn't the hub it was invited to, before the token leaves it.
        let elsewhere = Hub::start().token(&[]);
        let result = Mine::new("lost").enroll(&hub, &elsewhere).await;
        assert!(matches!(result, Err(Ended::WrongHub)), "{result:?}");
    });
}

#[test]
fn an_enrolled_machine_id_takes_no_other_key() {
    in_runtime(async {
        let hub = Hub::start();
        let machine = Mine::new("laptop");
        machine.enroll(&hub, &hub.token(&[])).await.unwrap();
        let taker = Mine::with_id(machine.id(), "laptop");
        let result = taker.enroll(&hub, &hub.token(&[])).await;
        refused(result, Refusal::AlreadyEnrolled);
        refused(taker.connect(&hub).await, Refusal::UnknownMachine);
        refused(
            Mine::new("new").connect(&hub).await,
            Refusal::UnknownMachine,
        );
        machine.connect(&hub).await.unwrap();
    });
}

#[test]
fn two_copies_of_a_machine_are_shut_out_until_the_owner_says_otherwise() {
    in_runtime(async {
        let mut hub = Hub::start();
        let machine = Mine::new("laptop");
        machine.enroll(&hub, &hub.token(&[])).await.unwrap();
        let copies = [machine.clone(), machine.copied()];
        let mut last: Option<Connected> = None;
        for copy in copies.iter().cycle().take(4) {
            let connected = copy.connect(&hub).await.unwrap();
            if let Some(mut before) = last.replace(connected) {
                ended_with(&before.end().await, Refusal::Superseded);
            }
        }
        refused(copies[0].connect(&hub).await, Refusal::Duplicate);
        ended_with(&last.unwrap().end().await, Refusal::Duplicate);
        // Written after the machines are told.
        let begun = Instant::now();
        while !std::fs::read_to_string(hub.file(machine.id()))
            .unwrap()
            .contains(r#""quarantined":true"#)
        {
            assert!(begun.elapsed() < LIMIT);
            sleep(Duration::from_millis(1)).await;
        }
        hub.restart();
        refused(copies[1].connect(&hub).await, Refusal::Duplicate);
        assert_eq!(hub.admin(&["unquarantine", "laptop"])["changed"], true);
        let mut original = copies[0].connect(&hub).await.unwrap();
        assert_eq!(copies[1].leave(&hub).await.unwrap(), Place::Kept);
        hub.restart();
        assert!(matches!(original.end().await, Ended::Broken(_)));
        assert_eq!(copies[1].leave(&hub).await.unwrap(), Place::Kept);
        copies[0].connect(&hub).await.unwrap();
        let log = hub.log();
        for line in [
            "has joined",
            "is shut out",
            "may connect again",
            "one of the homes",
        ] {
            let line = format!("laptop ({}) {line}", machine.id()).replace(") one", "): one");
            assert_eq!(
                log.matches(&line).count(),
                1 + usize::from(line.contains("one of")),
                "{log}"
            );
        }
    });
}

/// Whoever reads the connection, as a proxy does that ends TLS, sees all that the hub is sent.
#[test]
fn what_enrolls_one_machine_enrolls_no_other() {
    in_runtime(async {
        let hub = Hub::start();
        let token = hub.token(&["--uses", "2"]);
        let (machine, thief) = (Mine::new("laptop"), Mine::new("thief"));
        let mut socket = socket::connect(&address(&hub), None).await.unwrap();
        let machine_nonce = Nonce::random();
        let open = MachineFrame::Open {
            protocol_version: PROTOCOL_VERSION,
            build: "test".to_owned(),
            nonce: machine_nonce.clone(),
        };
        socket.sender.send(&open).await.unwrap();
        let Ok(HubFrame::Challenge { nonce, .. }) = socket.receiver.receive().await else {
            panic!("no challenge");
        };
        let session = Session {
            hub_id: hub.id,
            machine_nonce,
            hub_nonce: nonce,
            protocol_version: PROTOCOL_VERSION,
        };
        let sent = MachineFrame::Enroll {
            token_id: token.id(),
            proof: session.prove(&token, &machine.identity),
            sig: session.sign_enroll(&thief.key, &token.id(), &thief.identity),
            identity: thief.identity.clone(),
            names: thief.names.clone(),
        };
        let text = serde_json::to_string(&sent).unwrap();
        assert!(!text.contains(&token.text()[5..]), "{text}");
        socket.sender.send(&sent).await.unwrap();
        let answer = socket.receiver.receive::<HubFrame>().await;
        refused(answer, Refusal::TokenUnknown);
        assert!(!hub.file(thief.id()).exists());
        for file in std::fs::read_dir(hub.data_dir().join("tokens")).unwrap() {
            let kept = std::fs::read_to_string(file.unwrap().path()).unwrap();
            assert!(!kept.contains(&token.text()[5..]) && kept.contains(&token.id().to_string()));
        }
        let log = hub.log();
        assert!(
            !log.contains(token.text().as_str()) && !log.contains("thief"),
            "{log}"
        );
    });
}

#[test]
fn a_revoked_machine_is_cut_off_and_the_others_hear_of_it() {
    in_runtime(async {
        let mut hub = Hub::start();
        let (lost, other) = (Mine::new("lost"), Mine::new("other"));
        let token = hub.token(&["--uses", "5"]);
        for machine in [&lost, &other] {
            machine.enroll(&hub, &token).await.unwrap();
        }
        let mut lost_link = lost.connect(&hub).await.unwrap();
        let mut other_link = other.connect(&hub).await.unwrap();
        other_link.hear_peer(|peer| peer.online).await;
        let answer = hub.admin(&["revoke", "lost"]);
        let note = answer["note"].as_str().unwrap();
        assert!(note.contains("has to remove it itself"), "{note}");
        ended_with(&lost_link.end().await, Refusal::Revoked);
        let tombstone = loop {
            if let HubFrame::Tombstone(tombstone) = other_link.next().await.unwrap() {
                break tombstone;
            }
        };
        assert_eq!(tombstone.machine_id, lost.id());
        hub.restart();
        refused(lost.connect(&hub).await, Refusal::Revoked);
        refused(lost.enroll(&hub, &token).await, Refusal::IdentityRevoked);
        let again = Mine::with_id(lost.id(), "lost");
        again.enroll(&hub, &token).await.unwrap();
        let mut other_link = other.connect(&hub).await.unwrap();
        again.connect(&hub).await.unwrap();
        let peer = other_link.hear_peer(|peer| peer.online).await;
        assert_eq!(peer.identity.fingerprint(), again.identity.fingerprint());
    });
}

#[test]
fn a_revoked_machine_is_cut_off_though_it_reads_nothing() {
    in_runtime(async {
        const MANY: usize = 60;
        let hub = Hub::start();
        let deaf = Mine::new("deaf");
        let token = hub.token(&["--uses", &(MANY + 1).to_string()]);
        deaf.enroll(&hub, &token).await.unwrap();
        let mut others = Vec::new();
        for _ in 0..MANY {
            let other = Mine::new("other");
            other.enroll(&hub, &token).await.unwrap();
            others.push(other.connect(&hub).await.unwrap());
        }
        let mut deaf_link = deaf.connect(&hub).await.unwrap();
        // It is told of each in some 40 KB, and all that is more than the system keeps for it.
        for other in &mut others {
            let status = Status {
                projects: vec!["a".repeat(30_000)],
                ..Status::default()
            };
            let status = MachineFrame::Status(status);
            other.socket.sender.send(&status).await.unwrap();
        }
        sleep(Duration::from_secs(2)).await;
        hub.admin(&["revoke", "deaf"]);
        let still_there = async {
            let status = MachineFrame::Status(Status::default());
            while deaf_link.socket.sender.send(&status).await.is_ok() {
                sleep(Duration::from_millis(50)).await;
            }
        };
        timeout(Duration::from_secs(10), still_there)
            .await
            .expect("the hub ends it");
    });
}

/// Each time goes to every other machine.
#[test]
fn a_machine_that_keeps_changing_is_told_of_once_a_second() {
    in_runtime(async {
        let hub = Hub::start();
        let (busy, other) = (Mine::new("busy"), Mine::new("other"));
        let token = hub.token(&["--uses", "2"]);
        for machine in [&busy, &other] {
            machine.enroll(&hub, &token).await.unwrap();
        }
        let mut busy_link = busy.connect(&hub).await.unwrap();
        let mut other_link = other.connect(&hub).await.unwrap();
        const LAST: i64 = 1_000_000;
        let say = async {
            for turn in 1..=300 {
                let status = Status {
                    retires_in: Some(if turn == 300 { LAST } else { turn * 1000 }),
                    ..Status::default()
                };
                let status = MachineFrame::Status(status);
                busy_link.socket.sender.send(&status).await.unwrap();
                sleep(Duration::from_millis(5)).await;
            }
        };
        let begun = Instant::now();
        let mut count = 0;
        let is_last = |peer: &Peer| {
            count += 1;
            peer.status.retires_in.is_some_and(|it| it > LAST - 100)
        };
        tokio::join!(say, other_link.hear_peer(is_last));
        assert!(count <= 2 + begun.elapsed().as_secs(), "{count}");
    });
}

#[test]
fn a_restarted_hub_knows_its_machines() {
    in_runtime(async {
        let mut hub = Hub::start();
        let machines = [Mine::new("one"), Mine::new("two")];
        let token = hub.token(&["--uses", "2"]);
        for machine in &machines {
            machine.enroll(&hub, &token).await.unwrap();
        }
        let mut before = machines[0].connect(&hub).await.unwrap();
        hub.restart();
        assert!(!before.end().await.is_lasting(), "it dials again soon");
        let mut one = machines[0].connect(&hub).await.unwrap();
        let known = one.hear_peer(|_| true).await;
        assert_eq!((known.names.name.as_str(), known.online), ("two", false));
        let _two = machines[1].connect(&hub).await.unwrap();
        let peer = one.hear_peer(|peer| peer.online).await;
        assert!(peer.identity.is_valid());
        assert_eq!(
            peer.identity.fingerprint(),
            machines[1].identity.fingerprint()
        );
    });
}

#[test]
fn sixty_machines_come_at_once_and_each_hears_of_the_others() {
    const MANY: usize = 60;
    in_runtime(async {
        let hub = Arc::new(Hub::start());
        let token = hub.token(&["--uses", "60"]);
        let begun = Instant::now();
        let tasks: Vec<_> = (0..MANY)
            .map(|_| {
                let (hub, token) = (hub.clone(), token.clone());
                spawn_local(async move {
                    let machine = Mine::new("laptop");
                    machine.enroll(&hub, &token).await.unwrap();
                    let mut link = machine.connect(&hub).await.unwrap();
                    let (mut online, mut knows_all) = (BTreeSet::new(), false);
                    while online.len() < MANY - 1 || !knows_all {
                        match link.next().await.unwrap() {
                            HubFrame::Peer(peer) if peer.online => {
                                online.insert(peer.names.name.clone());
                            }
                            HubFrame::PeersEnd => knows_all = true,
                            _ => {}
                        }
                    }
                    link
                })
            })
            .collect();
        let mut names = BTreeSet::new();
        // Kept, so that nobody leaves before the last one is there.
        let mut links = Vec::new();
        for task in tasks {
            let link = task.await.unwrap();
            assert!(names.insert(link.named.name.clone()), "two have one name");
            links.push(link);
        }
        println!(
            "[HUB] {MANY} machines knew each other after {:?}",
            begun.elapsed()
        );
        let late = Mine::new("late");
        refused(late.enroll(&hub, &token).await, Refusal::TokenUsed);
    });
}
