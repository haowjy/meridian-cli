//! Homes that are machines at a hub, and what can go wrong on the way there.

#![allow(dead_code, reason = "not every test needs all of it")]

use super::home::{Home, LIMIT, text};
use super::serving::Hub;
use meridian::hub::keys::Token;
use meridian::limits::Origin;
use meridian::machine::Machine;
use meridian::transport;
use meridian::wire::{ClientRequest, ClientResponse};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::process::Output;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// A home whose machine has this name.
pub fn machine(name: &str) -> Home {
    let home = Home::new();
    let opened = transport::Home::open(home.root.path()).unwrap();
    Machine::read_or_create(&opened).unwrap();
    call_it(&home, name);
    home
}

pub fn call_it(home: &Home, name: &str) {
    let path = home.root.path().join("machine.json");
    let mut machine: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    machine["name"] = json!(name);
    std::fs::write(&path, machine.to_string()).unwrap();
}

/// Two that trust each other.
pub fn trusting(hub: &Hub) -> [Home; 2] {
    let both = ["laptop", "desk"].map(machine);
    both.iter().for_each(|it| drop(it.join(hub)));
    let [laptop, desk] = &both;
    laptop.trust(desk);
    desk.trust(laptop);
    both
}

#[track_caller]
pub fn until(what: &str, mut check: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !check() {
        assert!(begun.elapsed() < LIMIT, "{what} never came");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The code and the message of a refusal.
pub fn error_of(output: &Output) -> (String, String) {
    let answer = json_of(output);
    let word = |name: &str| {
        let word = answer["error"][name].as_str();
        word.unwrap_or_else(|| panic!("{answer}")).to_owned()
    };
    (word("code"), word("message"))
}

fn json_of(output: &Output) -> Value {
    serde_json::from_str(&text(&output.stdout)).unwrap_or_else(|_| panic!("{output:?}"))
}

impl Home {
    /// Whatever its exit code says of how that went.
    #[track_caller]
    pub fn json(&self, args: &[&str]) -> Value {
        json_of(&self.output(&[args, &["--json"]].concat()))
    }

    #[track_caller]
    pub fn error(&self, args: &[&str]) -> (String, String) {
        error_of(&self.output(&[args, &["--json"]].concat()))
    }

    #[track_caller]
    pub fn hub(&self, args: &[&str]) -> Value {
        let args = [&["hub"], args, &["--json"]].concat();
        serde_json::from_str(&self.run(&args)).unwrap()
    }

    #[track_caller]
    pub fn hub_refusal(&self, args: &[&str]) -> String {
        self.refusal(&[&["hub"], args].concat())
    }

    pub fn join(&self, hub: &Hub) -> Value {
        self.join_with(&hub.url(), &hub.token(&[]))
    }

    pub fn join_with(&self, url: &str, token: &Token) -> Value {
        let (token, join) = (token.text(), ["hub", "join", url, "--token"]);
        let args = [&join[..], &[&token, "--no-service", "--json"]].concat();
        // As the refusal says to. A busy machine may stand still for longer than the hub waits for a greeting.
        let first = self.output(&args);
        let status = match first.status.success() {
            true => text(&first.stdout),
            false if error_of(&first).0 == "too_slow" => self.run(&args),
            false => panic!("{first:?}"),
        };
        let status: Value = serde_json::from_str(&status).unwrap();
        assert_eq!(status["connection"], "connected", "{status}");
        status
    }

    pub fn status(&self) -> Value {
        self.hub(&["status"])
    }

    pub fn id(&self) -> String {
        self.status()["machine_id"].as_str().unwrap().to_owned()
    }

    pub fn fingerprint(&self) -> String {
        self.status()["fingerprint"].as_str().unwrap().to_owned()
    }

    pub fn until(&self, args: &[&str], check: impl Fn(&Value) -> bool) -> Value {
        let begun = Instant::now();
        loop {
            let answer = self.hub(args);
            if check(&answer) {
                return answer;
            }
            assert!(begun.elapsed() < LIMIT, "timed out at {answer}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The row of another machine, once it is as it should be.
    pub fn sees(&self, machine_id: &str, check: impl Fn(&Value) -> bool) -> Value {
        let find = |list: &Value| {
            let mut rows = list["machines"].as_array().unwrap().iter();
            rows.find(|it| it["machine_id"] == machine_id && check(it))
                .cloned()
        };
        find(&self.until(&["list"], |list| find(list).is_some())).unwrap()
    }

    pub fn trust(&self, other: &Home) -> Value {
        let (id, fingerprint) = (other.id(), other.fingerprint());
        self.sees(&id, |it| it["presence"] == "online");
        self.hub(&["trust", &id, "--fingerprint", &fingerprint])
    }

    /// `[hub]` without what it had of what others may do, and with this.
    pub fn configure(&self, hub: &str) {
        let path = self.file("config.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        let (before, after) = config.split_once("[hub]\n").unwrap();
        let after: Vec<_> = after
            .lines()
            .filter(|it| !it.starts_with("remote_") && !it.starts_with("sandbox_"))
            .collect();
        let config = format!("{before}[hub]\n{hub}\n{}\n", after.join("\n"));
        std::fs::write(&path, config).unwrap();
        // By itself it is read within a moment.
        self.run(&["config", "reload"]);
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

impl Home {
    /// Whether the daemon of a machine that is trusted here answers this one's, or the code of why it doesn't.
    pub fn ping(&self, machine: &str) -> Result<(), String> {
        match self.ask_of(Some(machine), Origin::owner(), None, ClientRequest::Ping) {
            ClientResponse::Pong { .. } => Ok(()),
            ClientResponse::Error { code, .. } => Err(code.unwrap()),
            other => panic!("{other:?}"),
        }
    }
}

/// Passes on what a machine and its hub say, piece by piece, and after so many pieces no more.
pub struct Relay {
    pub url: String,
    left: Arc<AtomicUsize>,
    /// Something is held back: all that comes before it has been done.
    pub held: Receiver<()>,
    /// How often [`Self::cut`] was called.
    cuts: Arc<AtomicUsize>,
}

impl Relay {
    pub fn start(hub: &Hub, pieces: usize) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let left = Arc::new(AtomicUsize::new(pieces));
        let (say, held) = channel();
        let cuts = Arc::new(AtomicUsize::new(0));
        let (hub, may) = (hub.url().replace("ws://", ""), left.clone());
        let all_cuts = cuts.clone();
        std::thread::spawn(move || {
            for machine in listener.incoming() {
                let machine = machine.unwrap();
                let Ok(hub) = TcpStream::connect(&hub) else {
                    continue;
                };
                let back = (hub.try_clone().unwrap(), machine.try_clone().unwrap());
                for (from, to) in [(machine, hub), back] {
                    let (may, say, cuts) = (may.clone(), say.clone(), all_cuts.clone());
                    std::thread::spawn(move || pass_on(from, to, &may, &say, &cuts));
                }
            }
        });
        Self {
            url,
            left,
            held,
            cuts,
        }
    }

    pub fn let_all_pass(&self) {
        self.let_pass(usize::MAX);
    }

    /// So many pieces more.
    pub fn let_pass(&self, pieces: usize) {
        while self.held.try_recv().is_ok() {}
        self.left.store(pieces, Ordering::SeqCst);
    }

    /// End every connection on which something is held back.
    pub fn cut(&self) {
        self.cuts.fetch_add(1, Ordering::SeqCst);
    }
}

fn pass_on(
    mut from: TcpStream,
    mut to: TcpStream,
    left: &AtomicUsize,
    say: &Sender<()>,
    cuts: &AtomicUsize,
) {
    let mut piece = [0; 16 << 10];
    while let Ok(length @ 1..) = from.read(&mut piece) {
        // Before it is held back, so that no cut comes unseen in between.
        let before = cuts.load(Ordering::SeqCst);
        let one_less = |it: usize| it.checked_sub(1);
        if left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, one_less)
            .is_err()
        {
            let _ = say.send(());
            // Neither side hears that the connection is over.
            while cuts.load(Ordering::SeqCst) == before {
                std::thread::sleep(Duration::from_millis(2));
            }
            break;
        }
        if to.write_all(&piece[..length]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(Shutdown::Both);
}
