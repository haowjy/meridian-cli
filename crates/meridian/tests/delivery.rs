//! What a spawn is given besides its task: its spawns' reports, and nothing of what they ask for, and what it refuses while it is cold.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use chats::{Chat, FAKE};
use home::{Home, in_runtime, kill};
use meridian::limits::{Claim, Origin};
use meridian::transport;
use meridian::wire::{
    ClientRequest, ClientResponse, NewSpawn, Opening, Printed, SpawnFrom, SpawnRequest, Status,
    Task, ThreadState, WaitEnd,
};
use meridian_engine::adapter::HarnessKind;
use serde_json::{Value, json as value};
use spawning::{AGENT, ShimByHand, json, nested, spawn, wait_for};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Runs in the lead's own shell.
const SHOW_TOKEN: &str = match cfg!(windows) {
    true => "echo token=%MERIDIAN_NEXT_TOKEN%",
    false => "echo token=$MERIDIAN_NEXT_TOKEN",
};

impl Home {
    /// What it was sent, by its purpose, and where it came to rest between.
    fn story(&self, handle: &str) -> Vec<String> {
        let entries = std::fs::read_to_string(self.journal(handle)).unwrap();
        // The last one may be half written.
        let entries = entries
            .lines()
            .map_while(|it| serde_json::from_str::<Value>(it).ok());
        let facts = entries.flat_map(|it| it["facts"].as_array().unwrap().clone());
        let told = facts.filter_map(|it| match it["type"].as_str()? {
            "message.accepted" => Some(it["purpose"].as_str()?.to_owned()),
            "log" => {
                let event = it["event"]["type"].as_str()?;
                event.starts_with("execution.c").then(|| "rest".to_owned())
            }
            _ => None,
        });
        told.collect()
    }

    fn wait_for_story(&self, handle: &str, wanted: &[&str]) {
        self.wait_until(handle, |state| {
            assert!(
                !state.ended || self.story(handle) == wanted,
                "{:?}",
                self.story(handle)
            );
            self.story(handle).len() >= wanted.len()
        });
        assert_eq!(self.story(handle), wanted);
    }

    /// Allow what it asks for.
    fn allow(&self, handle: &str) {
        let state = self.wait_until(handle, |it| !it.permissions.is_empty());
        let answer = ClientRequest::Answer {
            handle: handle.to_owned(),
            request_id: state.permissions[0].id.clone(),
            allow: true,
            message: None,
        };
        let answer = self.ask(Claim::Owner, None, answer);
        assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
    }

    fn gate(&self) -> PathBuf {
        self.work.path().join("gate")
    }

    /// Lets a [`Self::lead`] come to rest.
    fn release(&self) {
        std::fs::write(self.gate(), "").unwrap();
        wait_for(|| !self.gate().exists());
    }

    /// One that has started these spawns, and its token. Each of its executions goes on until [`Self::release`].
    fn lead(&self, spawns: &[String]) -> (String, String) {
        let gate = self.gate();
        let gate = gate.to_str().unwrap();
        let starts = spawns.iter().flat_map(|it| ["--run-meridian", it]);
        let mut args: Vec<_> = ["--hold-until", gate, "--run-shell", SHOW_TOKEN].into();
        args.extend(starts);
        let handle = self.start("one", &args);
        let state = self.wait_until(&handle, |it| it.unfinished_text.contains("token="));
        let (_, said) = state.unfinished_text.split_once("token=").unwrap();
        let token = said.lines().next().unwrap().trim().to_owned();
        (handle, token)
    }

    /// `spawn wait` of the agent with this token. The connection ends with the answer, which it says it has printed or not.
    fn wait_as(
        &self,
        token: &str,
        key: &str,
        of: &ThreadState,
        is_printed: bool,
    ) -> ClientResponse {
        let origin = Origin {
            claim: Claim::Token(token.to_owned()),
            conversations: Vec::new(),
            tool_use_id: None,
            from_mcp: false,
        };
        let request = ClientRequest::Wait {
            handle: of.handle.clone(),
            assignment: of.assignment.clone(),
            also: Vec::new(),
            timeout_ms: None,
            takes: true,
        };
        in_runtime(async {
            let home = transport::Home::open(self.root.path()).unwrap();
            let mut daemon = home.connect().await.unwrap();
            let opening = Opening::client(origin, Some(key.to_owned()), request);
            daemon.send(&opening).await.unwrap();
            let answer = daemon.receive().await.unwrap().unwrap();
            if is_printed {
                daemon.send(&Printed {}).await.unwrap();
                // It closes once that is on disk.
                assert!(!matches!(daemon.receive::<Value>().await, Ok(Some(_))));
            }
            answer
        })
    }

    /// From here on, prompt caches last a second.
    fn cools_at_once(&self) {
        let config = "[idle]\nttl_seconds = 1\n";
        std::fs::write(self.work.path().join("meridian.toml"), config).unwrap();
    }

    /// One that waits for a spawn of its own, which takes `hold`, and whose prompt cache is gone meanwhile.
    fn cold(&self, hold: &str, agent: &[&str]) -> String {
        self.cools_at_once();
        let child = nested("below", &["--hold-ms", hold]);
        let handle = self.start("one", &[&["--run-meridian", &child], agent].concat());
        self.wait_until(&handle, |it| it.status == Status::Waiting);
        std::thread::sleep(Duration::from_millis(1100));
        handle
    }

    /// It is too cold to be woken by a message, and only keeps the text.
    fn is_refused(&self, handle: &str, words: &str) {
        let output = self.output(&["message", handle, words, "--json"]);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let held: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            held["refused"] == true && held["held"].is_string(),
            "{held}"
        );
    }
}

impl ShimByHand {
    /// The next message, which its CLI is being given: its ID and text.
    fn given(&mut self) -> (Value, String) {
        let command = self.receive();
        assert_eq!(command["kind"]["type"], "message", "{command}");
        self.write_taken(&command);
        self.write(value!({"type": "message.sending", "id": command["id"]}));
        let text = command["kind"]["text"].as_str().unwrap().to_owned();
        (command["id"].clone(), text)
    }
}

#[test]
fn a_busy_spawn_is_not_told_what_its_spawns_ask_and_has_their_reports_once_it_rests() {
    let home = Home::new();
    home.cools_at_once();
    let spawns = [nested("asks", &["--permission"]), nested("ends", &[])];
    let (lead, _) = home.lead(&spawns);
    let _person = home.attend("p2");
    home.end("p3");
    home.wait_until("p2", |it| !it.permissions.is_empty());
    assert_eq!(home.story(&lead), ["request"]);
    // The report was there before it came to rest, so it doesn't wait for the other.
    home.release();
    home.wait_for_story(&lead, &["request", "rest", "reports"]);
    home.release();
    home.wait_until(&lead, |it| it.status == Status::Waiting);
    std::thread::sleep(Duration::from_millis(1100));
    home.allow("p2");
    let mut story = vec!["request", "rest", "reports", "rest", "reports"];
    home.wait_for_story(&lead, &story);
    home.release();
    let ended = home.end(&lead);
    story.push("rest");
    assert_eq!(home.story(&lead), story);
    assert_eq!(ended.status, Status::Ok, "{ended:?}");
}

/// While it waits for its own spawns too. Its report wakes it, and brings none of what was refused.
#[test]
fn a_cold_spawn_refuses_a_message_and_only_its_sender_sends_it_after_all() {
    let home = Home::new();
    let lead = home.cold("6000", &[]);
    home.is_refused(&lead, "kept words");
    home.is_refused(&lead, "other words");
    let told = home.output(&["message", &lead, "more words"]).stdout;
    let told = home::text(&told);
    assert!(
        told.contains(&format!("message {lead} --wake --held h3")),
        "{told}"
    );
    // Still open, it waits as before.
    assert_eq!(home.show(&lead).status, Status::Waiting);
    home.kill_daemon();
    home.run(&["message", &lead, "--wake", "--held", "h2"]);
    let ended = home.end(&lead);
    assert_eq!(
        home.story(&lead),
        ["request", "rest", "request", "rest", "reports", "rest"]
    );
    let log = std::fs::read_to_string(home.log(&lead)).unwrap();
    assert!(log.contains("echo: other words") && !log.contains("kept words"));
    assert_eq!(ended.status, Status::Ok, "{ended:?}");
    let kept: Vec<_> = ended
        .held
        .iter()
        .map(|it| (&*it.id, it.goes_along))
        .collect();
    assert_eq!(kept, [("h1", false), ("h3", false)]);
}

#[test]
fn one_that_was_interrupted_ends_and_is_given_nothing_more() {
    let home = Home::new();
    let (lead, _) = home.lead(&[nested("ends", &[])]);
    home.end("p2");
    let interrupt = ClientRequest::Interrupt {
        handle: lead.clone(),
    };
    let answer = home.ask(Claim::Owner, None, interrupt);
    assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
    assert_eq!(home.end(&lead).status, Status::Cancelled);
    assert_eq!(home.story(&lead), ["request", "rest"]);
}

#[test]
fn a_nested_onlooker_reads_a_report_without_taking_it_from_its_host() {
    let home = Home::new();
    let (lead, token) = home.lead(&[nested("ends", &[])]);
    home.end("p2");
    let env = [("MERIDIAN_NEXT_TOKEN", std::ffi::OsStr::new(&token))];
    let answer = home.as_limited(&["spawn", "wait", "p2"], &env);
    assert!(answer.contains("echo: ends"), "{answer}");
    assert_eq!(home.count(&lead, "reports.given"), 0);
    home.release();
    home.wait_for_story(&lead, &["request", "rest", "reports"]);
    home.release();
    assert_eq!(home.end(&lead).status, Status::Ok);
}

#[test]
fn a_wait_asked_again_gives_the_same_reports_and_proves_that_they_arrived() {
    let home = Home::new();
    let (lead, token) = home.lead(&[nested("ends", &[])]);
    let child = home.end("p2");
    let reports = |answer: ClientResponse| match answer {
        ClientResponse::Waited {
            reason: WaitEnd::Finished,
            thread,
            ..
        } => thread.report,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        reports(home.wait_as(&token, "first", &child, false)),
        "echo: ends"
    );
    wait_for(|| home.count(&lead, "reports.lost") == 1);
    home.kill_daemon();
    home.show(&lead);
    assert_eq!(
        reports(home.wait_as(&token, "first", &child, true)),
        "echo: ends"
    );
    assert_eq!(home.count(&lead, "reports.given"), 1);
    assert_eq!(home.count(&lead, "reports.confirmed"), 1);
    home.release();
    assert_eq!(home.end(&lead).status, Status::Ok);
    assert_eq!(home.story(&lead), ["request", "rest"]);

    // Nobody asks for this one again.
    let (lead, token) = home.lead(&[nested("ends", &[])]);
    let child = home.end("p4");
    home.wait_as(&token, "second", &child, false);
    home.release();
    home.wait_for_story(&lead, &["request", "rest", "reports"]);
    home.release();
    let ended = home.end(&lead);
    assert!(
        ended.report.contains("may have had this report before"),
        "{}",
        ended.report
    );
}

#[test]
fn a_report_that_is_found_after_nobody_could_tell_has_arrived() {
    let home = Home::new();
    let (lead, _) = home.lead(&[nested("asks", &["--permission"])]);
    let _person = home.attend("p2");
    home.wait_until("p2", |it| !it.permissions.is_empty());
    home.release();
    home.wait_until(&lead, |it| it.status == Status::Waiting);
    let mut shim = ShimByHand::take_over(&home, &lead, "test", &["message", "close"]);
    home.allow("p2");
    shim.connect();
    let (first, text) = shim.given();
    assert!(!text.contains("before"), "{text}");
    shim.write(value!({"type": "message.unknown", "id": first}));
    shim.notify();
    let (second, text) = shim.given();
    assert!(text.contains("may have had this report before"), "{text}");
    shim.write(value!({"type": "message.saved", "ids": [first]}));
    shim.write(value!({"type": "message.unknown", "id": second}));
    shim.notify();
    assert_eq!(shim.receive()["kind"]["type"], "close");
    shim.write(value!({"type": "harness.exited", "code": 0, "killed": 0}));
    drop(shim);
    // Without that it would be listed as one that may not have arrived.
    let ended = home.end(&lead);
    assert!(ended.uncertain_reports.is_empty(), "{ended:?}");
}

#[test]
fn no_unrelated_agent_sees_what_has_not_reached_another() {
    let home = Home::new();
    let holding = home.cold("60000", &[]);
    home.is_refused(&holding, "for its eyes");
    // Kept, and then sent to one that can't be started any more.
    let gone = tempfile::tempdir().unwrap();
    let program = gone.path().join(Path::new(AGENT).file_name().unwrap());
    std::fs::copy(AGENT, &program).unwrap();
    let args = spawn("two", &[]).into_iter();
    let args = args.map(|it| {
        if it == AGENT {
            program.to_str().unwrap()
        } else {
            it
        }
    });
    let woken = home.run(&args.collect::<Vec<_>>());
    home.end(&woken);
    std::thread::sleep(Duration::from_millis(1100));
    home.output(&["message", &woken, "for its eyes"]);
    gone.close().unwrap();
    home.output(&["message", &woken, "--wake", "--held", "h1"]);
    // Sent, and lost.
    let lost = home.start("for its eyes", &["--lose-messages"]);
    wait_for(|| {
        std::fs::read_to_string(home.log(&lost)).is_ok_and(|it| it.contains("message.sending"))
    });
    kill(home.shim(&lost));
    home.end(&lost);

    let mut looks = vec![json(&["message", &holding, "of my own"])];
    for handle in [&holding, &woken, &lost] {
        looks.extend([
            json(&["spawn", "show", handle]),
            json(&["spawn", "show", handle, "--json"]),
            json(&["spawn", "wait", handle, "--timeout", "0"]),
            json(&["spawn", "wait", handle, "--timeout", "0", "--json"]),
        ]);
    }
    looks.extend([
        json(&["spawn", "list", "--json"]),
        json(&["live", "--json"]),
    ]);
    let looks = looks.iter().flat_map(|it| ["--run-meridian", it.as_str()]);
    let seen = home.report("look", &looks.collect::<Vec<_>>());
    // Of the two that are kept it sees its own.
    assert!(seen.contains("of my own"), "{seen}");
    assert!(!seen.contains("for its eyes"), "{seen}");
    let texts = |handle: &str| {
        let ThreadState {
            held, undelivered, ..
        } = home.show(handle);
        let held: Vec<_> = held.into_iter().map(|it| it.text).collect();
        let sent: Vec<_> = undelivered.into_iter().map(|it| it.text).collect();
        (held.join(", "), sent.join(", "))
    };
    let is = |held: &str, sent: &str| (held.to_owned(), sent.to_owned());
    assert_eq!(texts(&holding), is("for its eyes, of my own", ""));
    assert_eq!(texts(&woken), is("for its eyes", ""));
    assert_eq!(texts(&lost), is("", "for its eyes"));
}

#[test]
fn an_agent_is_not_told_that_its_spawn_asks_for_a_permission() {
    let home = Home::new();
    let (_, token) = home.lead(&[nested("asks", &["--permission"])]);
    let _person = home.attend("p2");
    let child = home.wait_until("p2", |it| !it.permissions.is_empty());
    let answer = |request| {
        let answer = home.ask(Claim::Token(token.clone()), None, request);
        serde_json::to_value(answer).unwrap()
    };
    let shown = answer(ClientRequest::Show {
        handle: "p2".to_owned(),
        assignment: None,
    });
    assert_eq!(shown["thread"]["permissions"], value!([]), "{shown}");
    let waited = &answer(ClientRequest::Wait {
        handle: child.handle,
        assignment: child.assignment,
        also: Vec::new(),
        timeout_ms: Some(0),
        takes: false,
    })["waited"];
    assert_eq!(
        (&waited["reason"], &waited["thread"]["permissions"]),
        (&value!("timeout"), &value!([]))
    );
    let live = answer(ClientRequest::Live {
        project_root: None,
        global: true,
        machine: None,
        local: true,
        refresh: false,
    })
    .to_string();
    assert!(live.contains("p2") && !live.contains("\"waiting_permission\":true"));
    assert_eq!(home.show("p2").permissions.len(), 1);
}

#[test]
fn an_agent_waits_through_a_permission_request_and_a_daemon_that_ends() {
    let home = Home::new();
    let wait = json(&["spawn", "wait", "p2"]);
    let starts = nested("asks", &["--permission"]);
    let lead = home.start("one", &["--run-meridian", &starts, "--run-meridian", &wait]);
    home.wait_until(&lead, |it| it.unfinished_text.contains("\np2"));
    let _person = home.attend("p2");
    home.wait_until("p2", |it| !it.permissions.is_empty());
    std::thread::sleep(Duration::from_millis(500));
    home.kill_daemon();
    let state = home.show(&lead);
    assert!(!state.unfinished_text.contains("echo: asks"), "{state:?}");
    home.allow("p2");
    let ended = home.end(&lead);
    assert!(ended.report.contains("echo: asks [allowed]"), "{ended:?}");
    // It had the report from its wait, so it isn't given it again.
    assert_eq!(home.story(&lead), ["request", "rest"]);
}

/// Only the person answers permission requests; an agent is refused.
#[test]
fn only_the_person_answers_permission_requests() {
    let home = Home::new();
    let starts = ClientRequest::Spawn(SpawnRequest {
        task: Task {
            prompt: "asks".to_owned(),
            ..Task::default()
        },
        from: SpawnFrom::New(NewSpawn {
            harness: Some(HarnessKind::Fake),
            program: Some(AGENT.into()),
            args: vec!["--permission".to_owned()],
            task_dir: Some(home.work.path().into()),
            ..NewSpawn::default()
        }),
        env: Vec::new(),
    });
    let mut chat = Chat::start(&home, &FAKE);
    let session = home.show("c1").native_id.unwrap();
    let spawn = match chat.ask(&session, &starts) {
        ClientResponse::Accepted(accepted) => accepted.handle,
        other => panic!("{other:?}"),
    };
    let _person = home.attend(&spawn);
    let state = home.wait_until(&spawn, |it| !it.permissions.is_empty());
    let allows = ClientRequest::Answer {
        handle: spawn.clone(),
        request_id: state.permissions[0].id.clone(),
        allow: true,
        message: None,
    };
    let answer = chat.ask(&session, &allows);
    assert!(
        matches!(&answer, ClientResponse::Error { message, .. } if message.contains("only a person")),
        "{answer:?}"
    );
    home.allow(&spawn);
    assert_eq!(home.end(&spawn).status, Status::Ok);
    chat.exit();
}
