//! Machines and a real `hub serve`, which is killed, asked twice and lied to.

use meridian::hub::dial::{self, Welcomed};
use meridian::hub::frame::{
    HubFrame, MachineFrame, Named, Names, PROTOCOL_VERSION, Peer, Refusal, Status,
};
use meridian::hub::keys::{HubId, Identity, Kind, Nonce, Session, SigningKey, Token};
use meridian::hub::socket::{self, Address, Ended, Socket};
use meridian::machine::Machine;
use meridian::transport::{Home, random_id};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::{LocalSet, spawn_local};
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(30);

fn command(data: &tempfile::TempDir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_meridian-next"));
    command
        .args(args)
        .arg("--json")
        .arg("--data-dir")
        .arg(data.path().join("hub"))
        .stdin(Stdio::null());
    command
}

/// The process, killed at the end.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Hub {
    data: tempfile::TempDir,
    process: Option<Process>,
    listen: String,
    id: HubId,
}

impl Hub {
    fn start() -> Self {
        let data = tempfile::tempdir().unwrap();
        let (process, listen, id) = serve(&data, "127.0.0.1:0");
        Self {
            data,
            process: Some(process),
            listen,
            id,
        }
    }

    fn kill(&mut self) {
        self.process = None;
    }

    /// In the same place, as the same hub.
    fn restart(&mut self) {
        self.kill();
        let (process, listen, id) = serve(&self.data, &self.listen);
        assert_eq!((&listen, id), (&self.listen, self.id));
        self.process = Some(process);
    }

    fn address(&self) -> Address {
        Address::parse(&format!("ws://{}", self.listen)).unwrap()
    }

    fn admin(&self, args: &[&str]) -> Value {
        let args: Vec<_> = ["hub"].iter().chain(args).copied().collect();
        let output = command(&self.data, &args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn token(&self, args: &[&str]) -> Token {
        let args: Vec<_> = ["token", "create"].iter().chain(args).copied().collect();
        Token::parse(self.admin(&args)["token"].as_str().unwrap()).unwrap()
    }

    fn file(&self, machine: &Mine) -> PathBuf {
        let name = format!("hub/machines/{}.json", machine.identity.machine_id);
        self.data.path().join(name)
    }
}

fn serve(data: &tempfile::TempDir, listen: &str) -> (Process, String, HubId) {
    let mut command = command(data, &["hub", "serve", "--listen", listen]);
    let mut process = Process(command.stdout(Stdio::piped()).spawn().unwrap());
    let mut line = String::new();
    let stdout = process.0.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let ready: Value = serde_json::from_str(&line).expect("the hub starts");
    let listen = ready["listen"].as_str().unwrap().to_owned();
    (
        process,
        listen,
        HubId::parse(ready["hub_id"].as_str().unwrap()).unwrap(),
    )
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
        let greeted = dial::greet(&hub.address(), None, token.hub_id).await?;
        let (key, identity) = (self.key.clone(), self.identity.clone());
        greeted
            .enroll(key, token.clone(), identity, self.names.clone())
            .await
    }

    /// Ask to be enrolled, and hear no answer.
    async fn ask_to_enroll(&self, hub: &Hub, token: &Token) -> Socket {
        let mut socket = socket::connect(&hub.address(), None).await.unwrap();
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
            token: token.clone(),
            identity: self.identity.clone(),
            names: self.names.clone(),
            sig: session.sign_enroll(&self.key, token, &self.identity),
        };
        socket.sender.send(&enroll).await.unwrap();
        socket
    }

    async fn connect(&self, hub: &Hub) -> Result<Connected, Ended> {
        let greeted = dial::greet(&hub.address(), None, hub.id).await?;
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

    async fn hear_peer(&mut self, is_it: impl Fn(&Peer) -> bool) -> Peer {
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
        while !hub.file(&machine).exists() {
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
            written += usize::from(hub.file(&machine).exists());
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
        while !std::fs::read_to_string(hub.file(&machine))
            .unwrap()
            .contains(r#""quarantined":true"#)
        {
            assert!(begun.elapsed() < LIMIT);
            sleep(Duration::from_millis(1)).await;
        }
        hub.restart();
        refused(copies[1].connect(&hub).await, Refusal::Duplicate);
        assert_eq!(hub.admin(&["unquarantine", "laptop"])["changed"], true);
        copies[1].connect(&hub).await.unwrap();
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
