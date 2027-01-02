//! A home's daemon as a real service of whoever runs these tests, in temporary homes. Where the system keeps no
//! services for them, each test says so in a `[SKIP <system>]` line and passes.

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;

use home::{Home, LIMIT, in_runtime, kill};
use meridian::limits::{Claim, Origin};
use meridian::wire::{ClientRequest, ClientResponse, LogEvent, LogLine, Opening, ThreadState};
use meridian::{ShimLock, service, transport};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

/// How long a system may wait before it starts a daemon again, and some more.
const STARTED_AGAIN: Duration = Duration::from_secs(12);

/// A home whose service is gone at the end, after a failure too.
struct Served {
    home: Home,
    inner: transport::Home,
}

impl Served {
    /// With a program of its own, which a test can replace.
    fn new() -> Self {
        let mut home = Home::new();
        let name = format!("meridian-next{}", std::env::consts::EXE_SUFFIX);
        let program = home.work.path().join(name);
        if cfg!(unix) {
            // Not by this process: what another test starts meanwhile would have it open for writing for a moment, and
            // Linux runs no such program.
            let mut copy = std::process::Command::new("cp");
            let copied = copy.arg(&home.program).arg(&program).status();
            assert!(copied.unwrap().success());
        } else {
            std::fs::copy(&home.program, &program).unwrap();
        }
        home.program = program;
        let inner = transport::Home::open(home.root.path()).unwrap();
        Self { home, inner }
    }

    /// `None`, having said so, where there can't be a service.
    fn install(&self) -> Option<service::Description> {
        match in_runtime(service::install(&self.inner, &self.home.program)) {
            Err(error) if error.kind() == ErrorKind::Unsupported => {
                println!("[SKIP {}] {error}", std::env::consts::OS);
                assert!(!self.inner.has_service());
                None
            }
            installed => Some(installed.unwrap()),
        }
    }

    fn remove(&self) {
        in_runtime(service::remove(&self.inner)).unwrap();
    }

    fn describe(&self) -> Option<service::Description> {
        let running = self.daemon().is_some_and(|(_, supervised)| supervised);
        in_runtime(service::describe(&self.inner, running)).unwrap()
    }

    /// Its process and whether it is the service's. Never starts one.
    fn daemon(&self) -> Option<(u32, bool)> {
        in_runtime(async {
            let mut daemon = self.inner.connect().await.ok()?;
            let ping = Opening::client(Origin::owner(), None, ClientRequest::Ping);
            daemon.send(&ping).await.ok()?;
            match daemon.receive().await.ok()?? {
                ClientResponse::Pong {
                    pid, supervised, ..
                } => Some((pid, supervised)),
                other => panic!("{other:?}"),
            }
        })
    }

    /// As a person does, which starts a daemon if there is none.
    fn ask_something(&self) {
        let answer = self.home.refusal(&["spawn", "show", "p99"]);
        assert!(answer.contains("p99"), "no daemon has answered: {answer}");
    }

    fn wait_for_daemon(&self, what: &str, check: impl Fn(u32, bool) -> bool) -> u32 {
        let begun = Instant::now();
        loop {
            match self.daemon() {
                Some((pid, supervised)) if check(pid, supervised) => return pid,
                found => assert!(begun.elapsed() < LIMIT, "{what}: found {found:?}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stays_away(&self) {
        let begun = Instant::now();
        while begun.elapsed() < STARTED_AGAIN {
            assert_eq!(self.daemon(), None, "after {:?}", begun.elapsed());
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Start a spawn that works for long, and return its log.
    fn start_spawn(&self, handle: &str) -> PathBuf {
        let args = ["--bg", "--harness", "fake", "--program", AGENT];
        let work = ["--prompt", handle, "--arg", "--hold-ms", "--arg", "25000"];
        let command = [&["spawn"][..], &args[..], &work[..]].concat();
        assert_eq!(self.home.run(&command), handle);
        let works = |state: &ThreadState| !state.unfinished_text.is_empty();
        self.home.wait_until(handle, works);
        self.home.threads().join(handle).join("procs/1.log")
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Err(error) = in_runtime(service::remove(&self.inner)) {
            eprintln!("{} is left: {error}", self.inner.service_name());
        }
    }
}

#[test]
fn stop_waits_until_the_index_is_closed() {
    let home = Home::new();
    home.refusal(&["spawn", "show", "p99"]);
    let place = transport::Home::find(home.root.path()).unwrap();
    assert!(in_runtime(service::ask_to_stop(&place, Origin::owner())).unwrap());
    assert!(ShimLock::is_free(&place.run("daemon.lock")).unwrap());
}

fn shims_in(log: &Path) -> usize {
    let log = std::fs::read_to_string(log).unwrap();
    let events = log.lines().map(serde_json::from_str::<LogLine>);
    events
        .filter(|line| matches!(line.as_ref().unwrap().event, LogEvent::ShimStarted { .. }))
        .count()
}

#[test]
fn spawns_outlive_every_change_of_who_runs_the_daemon() {
    let served = Served::new();
    let mut logs = vec![served.start_spawn("p1")];
    let before = served.daemon().unwrap();
    assert!(!before.1);
    let Some(installed) = served.install() else {
        return;
    };
    println!("[GATE {}] {}", std::env::consts::OS, installed.starts);
    assert!(installed.known_to_system && installed.running);
    // One shim is the child of a daemon from before, and one of the service's.
    logs.push(served.start_spawn("p2"));
    let lives = || {
        for log in &logs {
            assert!(!ShimLock::is_free(log).unwrap(), "{} died", log.display());
        }
    };
    lives();
    // Nothing but the service may take its place, whoever starts it: the system or the shim.
    let first = served.daemon().unwrap().0;
    kill(first);
    let second = served.wait_for_daemon("after a kill", |pid, _| pid != first);
    assert_eq!(served.daemon(), Some((second, true)));
    lives();
    served.home.run(&["daemon", "stop"]);
    lives();
    // The shim starts it again.
    let third = served.wait_for_daemon("after a stop", |pid, _| pid != second);
    assert_eq!(served.daemon(), Some((third, true)));
    served.install().unwrap();
    lives();
    served.remove();
    lives();
    assert_eq!(served.describe().map(|it| it.name), None);
    for (handle, log) in ["p1", "p2"].iter().zip(&logs) {
        assert_eq!(served.home.end(handle).report, format!("echo: {handle}"));
        assert_eq!(shims_in(log), 1);
    }
    assert!(!served.daemon().unwrap().1, "it runs without a service");
}

#[test]
fn the_system_starts_it_again_unless_it_was_told_to_stop() {
    let served = Served::new();
    if served.install().is_none() {
        return;
    }
    let first = served.daemon().unwrap().0;
    kill(first);
    let again = |pid, supervised| pid != first && supervised;
    let second = served.wait_for_daemon("after a kill", again);

    // An install puts another file in its place.
    let program = &served.home.program;
    let new = program.with_extension("new");
    std::fs::copy(program, &new).unwrap();
    if cfg!(windows) {
        std::fs::rename(program, program.with_extension("old")).unwrap();
    }
    std::fs::rename(&new, program).unwrap();
    let again = |pid, supervised| pid != second && supervised;
    served.wait_for_daemon("after an upgrade", again);

    served.home.run(&["daemon", "stop"]);
    served.stays_away();
    served.ask_something();
    assert!(served.daemon().unwrap().1, "a command starts the service");

    // One that can't start is tried again only now and then, and a stop holds for it too.
    let version = served.home.state().join("state-version");
    std::fs::write(&version, "999").unwrap();
    let log = served.inner.run("daemon.log");
    let failures = || {
        let log = std::fs::read_to_string(&log).unwrap_or_default();
        log.matches("from a newer build").count()
    };
    kill(served.daemon().unwrap().0);
    std::thread::sleep(STARTED_AGAIN * 2);
    let failed = failures();
    assert!((1..=4).contains(&failed), "it was started {failed} times");
    served.home.run(&["daemon", "stop"]);
    let failed = failures();
    served.stays_away();
    assert_eq!(failures(), failed);
}

#[test]
fn what_is_half_there_still_gives_a_daemon_and_installing_repairs_it() {
    let served = Served::new();
    let Some(installed) = served.install() else {
        return;
    };
    // As when the removal was killed after its first step.
    std::fs::remove_file(served.inner.service_mark()).unwrap();
    kill(served.daemon().unwrap().0);
    served.ask_something();
    std::thread::sleep(STARTED_AGAIN);
    assert!(!served.daemon().unwrap().1, "the service has gone");
    served.remove();

    // As when someone removed it behind Meridian's back.
    std::fs::write(served.inner.service_mark(), &installed.name).unwrap();
    assert!(!served.describe().unwrap().known_to_system);
    served.home.run(&["daemon", "stop"]);
    served.ask_something();
    assert!(!served.daemon().unwrap().1);

    // As when an installation was killed that could never have worked.
    let useless = Path::new(env!("CARGO_BIN_EXE_fake_daemon"));
    std::fs::remove_file(served.inner.service_mark()).unwrap();
    in_runtime(async {
        let is_marked = async {
            while !served.inner.has_service() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            installed = service::install(&served.inner, useless) => panic!("{installed:?}"),
            () = is_marked => {}
        }
    });
    served.home.run(&["daemon", "stop"]);
    served.ask_something();
    assert!(!served.daemon().unwrap().1);

    assert!(served.install().unwrap().known_to_system);
    let other = Served::new();
    let other_name = other.install().unwrap().name;
    assert_ne!(other_name, installed.name);
    other.remove();
    assert!(served.describe().unwrap().running);
    let claim = Claim::Token("p1.1.made-up".to_owned());
    let refused = served.home.ask(claim, None, ClientRequest::DaemonStop);
    assert!(
        matches!(refused, ClientResponse::Error { .. }),
        "{refused:?}"
    );
}
