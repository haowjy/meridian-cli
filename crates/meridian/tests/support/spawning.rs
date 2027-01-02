//! Spawns of the fake agent, and the test itself in the place of a shim.

#![allow(dead_code, reason = "not every test needs all of it")]

use super::home::{Home, LIMIT, kill_all, text};
use meridian::ShimLock;
use meridian::limits::Claim;
use meridian::transport::{self, ClientStream, Connection};
use meridian::wire::{Accepted, ClientRequest, ClientResponse, Status, ThreadState};
use meridian_engine::{AttemptFile, CleanupOutcome, cleanup_record, read_attempt};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

impl Home {
    pub fn start(&self, prompt: &str, agent: &[&str]) -> String {
        self.run(&spawn(prompt, agent))
    }

    /// Start an agent whose execution takes `hold`, and wait until it runs.
    pub fn start_execution(
        &self,
        prompt: &str,
        hold: &str,
        agent: &[&str],
    ) -> (String, ThreadState) {
        let handle = self.start(prompt, &[&["--hold-ms", hold], agent].concat());
        let state = self.wait_until(&handle, |state| !state.unfinished_text.is_empty());
        assert_eq!(state.status, Status::Running);
        (handle, state)
    }

    pub fn message(&self, handle: &str, words: &str) -> Accepted {
        serde_json::from_str(&self.run(&["message", handle, words, "--json"])).unwrap()
    }

    /// Once it has begun to work.
    pub fn begun(&self, handle: &str) -> ThreadState {
        wait_for(|| self.log(handle).exists());
        self.wait_until(handle, |state| !state.unfinished_text.is_empty())
    }

    /// What such an agent has said by its end.
    pub fn report(&self, prompt: &str, agent: &[&str]) -> String {
        let mut args = spawn(prompt, agent);
        args.retain(|arg| *arg != "--bg");
        text(&self.output(&args).stdout)
    }

    /// How often this kind of fact is in its journal, whose every line has to be whole.
    pub fn count(&self, handle: &str, fact: &str) -> usize {
        let journal = std::fs::read_to_string(self.journal(handle)).unwrap();
        let lines = journal.lines().map(serde_json::from_str);
        let lines: Vec<serde_json::Value> = lines.map(Result::unwrap).collect();
        let facts = lines.iter().flat_map(|it| it["facts"].as_array().unwrap());
        facts.filter(|it| it["type"] == fact).count()
    }

    /// Its first one. Known by its start as well, since Windows soon gives a PID to another program.
    pub fn has_running_cli(&self, handle: &str) -> bool {
        let Ok(AttemptFile::Started(record)) =
            read_attempt(&self.log(handle).with_extension("pid"))
        else {
            panic!("{handle} never started one");
        };
        match cleanup_record(&record, LIMIT) {
            Ok(CleanupOutcome::Clean { cli_was_alive, .. }) => cli_was_alive,
            other => panic!("{other:?}"),
        }
    }

    pub fn cancel(&self, handle: &str) {
        let handle = handle.to_owned();
        let answer = self.ask(
            Claim::Owner,
            None,
            ClientRequest::Cancel {
                handle,
                give_up: false,
            },
        );
        assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
    }

    pub fn index(&self) -> PathBuf {
        let files = std::fs::read_dir(self.state()).unwrap();
        let mut files = files.map(|it| it.unwrap().path());
        let index = files.find(|it| it.extension().is_some_and(|it| it == "sqlite3"));
        index.expect("a daemon has run")
    }

    /// Only while no daemon runs. Returns where it was.
    pub fn delete_index(&self) -> PathBuf {
        let index = self.index();
        for suffix in ["-wal", "-shm"] {
            let mut file = index.clone().into_os_string();
            file.push(suffix);
            let _ = std::fs::remove_file(file);
        }
        std::fs::remove_file(&index).unwrap();
        index
    }
}

pub fn spawn<'a>(prompt: &'a str, agent: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", prompt]);
    args.extend(agent.iter().flat_map(|arg| ["--arg", arg]));
    args
}

/// The same as an agent's own command, for `--run-meridian`.
pub fn nested(prompt: &str, agent: &[&str]) -> String {
    json(&spawn(prompt, agent))
}

pub fn json(args: &[&str]) -> String {
    serde_json::to_string(args).unwrap()
}

pub fn is_free(log: &Path) -> bool {
    ShimLock::is_free(log).unwrap()
}

/// The panic names the caller's line, where the condition is.
#[track_caller]
pub fn wait_for(mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < LIMIT, "it never came");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn cli(state: &ThreadState) -> u32 {
    let native_id = state.native_id.as_ref().unwrap();
    native_id.strip_prefix("fake-").unwrap().parse().unwrap()
}

/// The test itself as the shim of a spawn's first process, which lets it stop between any two steps.
/// It goes on with the log and conversation of a real one.
pub struct ShimByHand {
    place: transport::Home,
    hello: serde_json::Value,
    lock: ShimLock,
    lines: usize,
    runtime: tokio::runtime::Runtime,
    daemon: Option<Connection<ClientStream>>,
}

impl ShimByHand {
    /// Kills the daemon and the real shim. It isn't connected yet.
    pub fn take_over(home: &Home, handle: &str, build: &str, commands: &[&str]) -> Self {
        kill_all(&[home.daemon(), home.shim(handle)]);
        Self::of(home, handle, build, commands)
    }

    /// The real one is gone.
    pub fn of(home: &Home, handle: &str, build: &str, commands: &[&str]) -> Self {
        let log = home.log(handle);
        let start = Instant::now();
        let lock = loop {
            if let Some(lock) = ShimLock::try_acquire(&log).unwrap() {
                break lock;
            }
            assert!(start.elapsed() < LIMIT);
            std::thread::sleep(Duration::from_millis(20));
        };
        let place = transport::Home::open(home.root.path()).unwrap();
        let key = transport::DaemonKey::load(&place, &[]).unwrap();
        let hello = serde_json::json!({"shim": {
            "thread_handle": handle,
            "proc_num": 1,
            "shim_key": key.shim_key(handle, 1),
            "build": build,
            "commands": commands,
        }});
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        Self {
            place,
            hello,
            lock,
            lines: std::fs::read_to_string(log).unwrap().lines().count(),
            runtime: runtime.enable_all().build().unwrap(),
            daemon: None,
        }
    }

    /// To the daemon that runs now.
    pub fn connect(&mut self) {
        assert!(self.introduce(), "it was turned away");
    }

    /// Whether the daemon goes on with it.
    pub fn introduce(&mut self) -> bool {
        let daemon = self.runtime.block_on(self.place.connect()).unwrap();
        self.daemon = Some(daemon);
        self.send(&self.hello.clone());
        self.try_receive().is_some_and(|it| it["build"].is_string())
    }

    pub fn send(&mut self, message: &serde_json::Value) {
        let daemon = self.daemon.as_mut().unwrap();
        self.runtime.block_on(daemon.send(message)).unwrap();
    }

    pub fn receive(&mut self) -> serde_json::Value {
        self.try_receive().unwrap()
    }

    fn try_receive(&mut self) -> Option<serde_json::Value> {
        let daemon = self.daemon.as_mut().unwrap();
        let received = async { tokio::time::timeout(LIMIT, daemon.receive()).await };
        let received = self.runtime.block_on(received).expect("in time");
        received.unwrap()
    }

    pub fn write(&mut self, event: serde_json::Value) {
        self.lines += 1;
        let line = serde_json::json!({"line": self.lines, "ts_ms": 0, "event": event});
        writeln!(self.lock.file(), "{line}").unwrap();
    }

    /// The daemon reads the log only when it is told to.
    pub fn notify(&mut self) {
        self.send(&serde_json::json!({"notify": "log"}));
    }

    pub fn write_taken(&mut self, command: &serde_json::Value) {
        self.write(serde_json::json!({
            "type": "command.taken", "id": command["id"], "seq": command["seq"],
        }));
    }

    /// The next command, once the log says that it is taken.
    pub fn take(&mut self) -> serde_json::Value {
        let command = self.receive();
        self.write_taken(&command);
        command["kind"].clone()
    }
}
