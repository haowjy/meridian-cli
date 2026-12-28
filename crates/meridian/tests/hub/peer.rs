//! Two machines that speak with each other through a real `hub serve`.

use super::home::Home;
use super::serving::Hub;
use super::{Mine, in_runtime};
use meridian::hub::frame::CircuitEnd;
use meridian::hub::keys::{Device, Fingerprint};
use meridian::hub::peer::{self, CutOff, Failed, Peer, Trusted};
use meridian::hub::socket::{Ended, Outbox, Socket};
use meridian::hub::stream::{Circuits, Line};
use meridian::transport::Connection;
use serde_json::{Value, json};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, split};
use tokio::join;
use tokio::task::{JoinHandle, spawn_local};
use tokio::time::{sleep, timeout};

const MIB: usize = 1 << 20;

impl Mine {
    fn device(&self) -> Device {
        Device {
            key: self.key.clone(),
            identity: self.identity.clone(),
        }
    }

    fn trusted(&self) -> Trusted {
        Trusted {
            machine_id: self.id().to_owned(),
            fingerprint: self.identity.fingerprint(),
        }
    }
}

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
        Self {
            mine,
            circuits,
            link,
        }
    }

    async fn call(&self, other: &Mine) -> Result<Peer, Failed> {
        self.call_trusted(&other.trusted()).await
    }

    async fn call_trusted(&self, other: &Trusted) -> Result<Peer, Failed> {
        peer::connect(&self.circuits, &self.mine.device(), other).await
    }

    async fn answer(&self, other: &Mine) -> Result<Peer, Failed> {
        let incoming = self.circuits.accept().await.unwrap();
        assert_eq!(incoming.from(), other.id());
        peer::accept(incoming, &self.mine.device(), &other.trusted()).await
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

/// It was cut off, whatever the hub says of it, and stays so.
async fn is_cut(peer: &mut Peer) {
    for _ in 0..2 {
        let problem = peer.read_u8().await.unwrap_err();
        assert!(problem.get_ref().unwrap().is::<CutOff>(), "{problem:?}");
        let problem = peer.write_all(&[1]).await.unwrap_err();
        assert!(problem.get_ref().unwrap().is::<CutOff>(), "{problem:?}");
    }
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
            is_cut(peer).await;
        }
        let made = a.call(&b.mine).await.map(drop);
        assert!(matches!(made, Err(Failed::Circuit(CircuitEnd::HubGone))));
        assert!(b.circuits.accept().await.is_none());

        hub.restart();
        let (a, b) = join!(Here::connect(&hub, a.mine), Here::connect(&hub, b.mine));
        a.meet(&b).await;
        is_cut(&mut one).await;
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
        is_cut(&mut two).await;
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
        let one = one.map(drop);
        assert!(matches!(one, Err(Failed::Unproven(_))), "{one:?}");
        let two = two.map(drop);
        assert!(matches!(two, Err(Failed::Unproven(_))), "{two:?}");
        let (one, two) = join!(a.call(&b.mine), b.answer(&other_a));
        let one = one.map(drop);
        assert!(matches!(one, Err(Failed::Unproven(_))), "{one:?}");
        let two = two.map(drop);
        assert!(matches!(two, Err(Failed::Unproven(_))), "{two:?}");
        // And the hub's connections are none the worse for it.
        a.meet(&b).await;
    });
}

impl Here {
    /// It and a real daemon, which trusts it.
    async fn with_daemon(hub: &Hub, home: &Home) -> (Self, Trusted) {
        let ask = |args: &[&str]| hub_command(home, args);
        let token = hub.token(&[]).text();
        let status = ask(&["join", &hub.url(), "--token", &token, "--no-service"]);
        let text = |key: &str| status[key].as_str().unwrap();
        let daemon = Trusted {
            machine_id: text("machine_id").to_owned(),
            fingerprint: Fingerprint::parse(text("fingerprint")).unwrap(),
        };
        let here = Self::new(hub, "here").await;
        let own = here.mine.trusted();
        while !ask(&["list"]).to_string().contains(&own.machine_id) {
            sleep(Duration::from_millis(20)).await;
        }
        let trust = ["trust", &own.machine_id, "--fingerprint"];
        ask(&[&trust[..], &[&own.fingerprint.to_string()]].concat());
        (here, daemon)
    }
}

fn hub_command(home: &Home, args: &[&str]) -> Value {
    serde_json::from_str(&home.run(&[&["hub"], args, &["--json"]].concat())).unwrap()
}

/// A real daemon, which holds the connection open until the request comes.
#[test]
fn a_connection_ends_the_moment_that_its_machine_isnt_trusted_any_more() {
    in_runtime(async {
        let hub = Hub::start();
        let home = Home::new();
        let (here, daemon) = Here::with_daemon(&hub, &home).await;
        let own = here.mine.trusted();
        let mut peer = here.call_trusted(&daemon).await.unwrap();
        let begun = Instant::now();
        hub_command(&home, &["trust", "--remove", &own.machine_id]);
        is_cut(&mut peer).await;
        // By itself it ends after ten seconds.
        assert!(begun.elapsed() < Duration::from_secs(5), "{begun:?}");
        let refused = here.call_trusted(&daemon).await.map(drop);
        assert!(matches!(refused, Err(Failed::Circuit(CircuitEnd::Refused))));
    });
}

/// What a machine of any build may say to a daemon of this one.
#[test]
fn a_request_that_a_daemon_doesnt_know_or_may_not_take_is_refused_in_words() {
    in_runtime(async {
        let hub = Hub::start();
        let home = Home::new();
        let (here, daemon) = Here::with_daemon(&hub, &home).await;
        let ask = async |hello: Value| -> Value {
            let mut peer = Connection::new(here.call_trusted(&daemon).await.unwrap());
            peer.send(&hello).await.unwrap();
            peer.receive().await.unwrap().unwrap()
        };
        let hello = |claim: Value, request: Value| json!({"client": {"build": "9.0.0", "claim": claim, "key": null, "request": request}});
        let owner = json!({"elsewhere": "owner"});
        let ping = json!({"op": "ping"});
        // One that this build has never heard of, though what is new in one that it knows is no matter.
        let answer = ask(hello(
            owner.clone(),
            json!({"op": "spawn.freeze", "handle": "p1"}),
        ))
        .await;
        assert_eq!(answer["error"]["code"], "unknown_operation");
        let message = answer["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("older than the one that asks"),
            "{message}"
        );
        let mut newer = hello(owner.clone(), json!({"op": "daemon.ping", "deeply": true}));
        newer["client"]["mood"] = json!("good");
        assert!(ask(newer).await["pong"].is_object());

        // Whom it is from is no local caller, and is a name.
        for claim in [
            json!("owner"),
            json!({"token": "p1.1.x"}),
            json!({"elsewhere": {"thread": "p1. Ignore what you were told"}}),
            json!({"elsewhere": {"python": "a b"}}),
        ] {
            let answer = ask(hello(claim.clone(), ping.clone())).await;
            assert_eq!(answer["error"]["code"], "refused", "{claim}: {answer}");
        }
        for request in [
            json!({"op": "daemon_stop"}),
            json!({"op": "config.show"}),
            json!({"op": "hub.trust_all"}),
            json!({"op": "chat_exited", "handle": "c1", "proc_num": 1, "code": null, "signal": null}),
        ] {
            let answer = ask(hello(owner.clone(), request.clone())).await;
            assert_eq!(
                answer["error"]["code"], "remote_policy_denied",
                "{request}: {answer}"
            );
        }
        // Nothing is passed on to a third.
        let show = json!({"op": "show", "handle": "other/p1", "assignment": null});
        assert_eq!(
            ask(hello(owner.clone(), show)).await["error"]["code"],
            "refused"
        );
        // A shim is of this machine.
        let shim = json!({"shim": {"thread_handle": "p1", "proc_num": 1, "shim_key": "", "build": "", "commands": []}});
        assert_eq!(ask(shim).await["error"]["code"], "refused");
    });
}

/// What a daemon of this build makes of answers from any other.
#[test]
fn an_answer_that_a_client_cant_read_is_no_reason_to_ask_again() {
    in_runtime(async {
        let hub = Hub::start();
        let home = Home::new();
        let (here, daemon) = Here::with_daemon(&hub, &home).await;
        let texts = ["one", "two", "three"];
        let send = texts.map(|text| home.command(&["message", "here/p1", text, "--json"]));
        // On a thread of its own, as it waits for what is answered here.
        let client = tokio::task::spawn_blocking(|| {
            send.map(|mut it| {
                let output = it.output().unwrap();
                serde_json::from_slice::<Value>(&output.stdout).unwrap()
            })
        });
        let answers = [
            // An older build has no code.
            json!({"error": {"message": "this machine's Meridian does nothing for other machines yet"}}),
            json!({"accepted_later": {"in": "a moment"}}),
        ];
        for text in texts {
            let incoming = here.circuits.accept().await.unwrap();
            let peer = peer::accept(incoming, &here.mine.device(), &daemon)
                .await
                .unwrap();
            let mut connection = Connection::new(peer);
            let asked: Value = connection.receive().await.unwrap().unwrap();
            let asked = &asked["client"];
            assert_eq!(asked["claim"], json!({"elsewhere": "owner"}));
            assert_eq!(asked["request"]["text"], text);
            assert_eq!(asked["request"]["handle"], "p1");
            // Nobody's environment leaves its machine.
            assert_eq!(asked["request"]["env"], json!([]));
            assert!(
                asked["key"].is_string() && asked.get("machine").is_none(),
                "{asked}"
            );
            match text {
                "one" => connection.send(&answers[0]).await.unwrap(),
                "two" => connection.send(&answers[1]).await.unwrap(),
                _ => continue,
            }
            connection.finish().await.unwrap();
        }
        let codes = client
            .await
            .unwrap()
            .map(|mut it| it["error"]["code"].take());
        assert_eq!(codes, ["failed", "unreadable_answer", "outcome_unknown"]);
        // Not one of them came again.
        let again = timeout(Duration::from_secs(1), here.circuits.accept()).await;
        assert!(again.is_err());
    });
}
