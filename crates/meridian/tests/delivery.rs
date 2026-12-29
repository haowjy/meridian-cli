//! What a spawn is given besides its task: its spawns' reports and permission requests, and what was held for it.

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
            through_permissions: false,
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

    fn hold(&self, handle: &str, words: &str) {
        let held = self.run(&["message", handle, words, "--json"]);
        assert!(held.contains("\"held\":\"h"), "{held}");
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
fn a_busy_spawn_is_told_what_its_spawns_ask_and_has_their_reports_once_it_rests() {
    let home = Home::new();
    home.cools_at_once();
    let spawns = [nested("asks", &["--permission"]), nested("ends", &[])];
    let (lead, _) = home.lead(&spawns);
    home.end("p3");
    home.wait_for_story(&lead, &["request", "permissions"]);
    // The report was there before it came to rest, so it doesn't wait for the other.
    home.release();
    home.wait_for_story(&lead, &["request", "permissions", "rest", "reports"]);
    home.release();
    home.wait_until(&lead, |it| it.status == Status::Waiting);
    std::thread::sleep(Duration::from_millis(1100));
    home.hold(&lead, "kept words");
    home.allow("p2");
    // Once the report has woken it, what is held for it joins that.
    let mut story = vec![
        "request",
        "permissions",
        "rest",
        "reports",
        "rest",
        "reports",
        "held",
    ];
    home.wait_for_story(&lead, &story);
    home.release();
    let ended = home.end(&lead);
    story.push("rest");
    assert_eq!(home.story(&lead), story);
    assert!(ended.report.contains("kept words"), "{}", ended.report);
    assert!(
        ended.status == Status::Ok && ended.held.is_empty(),
        "{ended:?}"
    );
}

#[test]
fn what_is_held_is_given_before_an_assignment_ends_well() {
    let home = Home::new();
    // Until an execution of its ends nobody knows that it has what it was given, so nothing follows into that.
    let agent = ["--save-nothing", "--hold-ms", "300"];
    let lead = home.cold("3000", &agent);
    home.hold(&lead, "kept words");
    let ended = home.end(&lead);
    let story = ["request", "rest", "reports", "rest", "held", "rest"];
    assert_eq!(home.story(&lead), story);
    assert!(
        ended.status == Status::Ok && ended.held.is_empty(),
        "{ended:?}"
    );
    assert!(ended.report.contains("kept words"), "{}", ended.report);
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
fn a_wait_that_brings_only_permission_requests_has_told_of_them_once_it_is_printed() {
    let home = Home::new();
    for (child, is_printed, story) in [
        ("p2", true, &["request"][..]),
        ("p4", false, &["request", "permissions"]),
    ] {
        // Not before somebody waits for it.
        let asks = nested("asks", &["--permission", "--ask-after-ms", "2500"]);
        let (lead, token) = home.lead(&[asks]);
        let child = home.show(child);
        match home.wait_as(&token, "a key", &child, is_printed) {
            ClientResponse::Waited {
                reason: WaitEnd::Permission,
                thread,
                ..
            } => {
                assert_eq!(thread.permissions.len(), 1);
            }
            other => panic!("{other:?}"),
        }
        home.wait_for_story(&lead, story);
        assert_eq!(
            home.count(&lead, "permissions.told"),
            usize::from(is_printed)
        );
        assert_eq!(home.count(&lead, "reports.given"), 0);
        home.release();
        home.wait_until(&lead, |it| it.status == Status::Waiting);
        assert_eq!(home.story(&lead), [story, &["rest"]].concat());
    }
}

#[test]
fn a_permission_request_is_told_again_only_when_it_certainly_did_not_arrive() {
    let home = Home::new();
    let (lead, _) = home.lead(&[nested("asks", &["--permission"])]);
    home.wait_for_story(&lead, &["request", "permissions"]);
    // It asks for the next one once it has the first.
    home.run(&["message", "p2", "again", "--may-join=false"]);
    home.release();
    home.wait_until(&lead, |it| it.status == Status::Waiting);
    let mut shim = ShimByHand::take_over(&home, &lead, "test", &["message", "close"]);
    home.allow("p2");
    shim.connect();
    let (first, text) = shim.given();
    assert!(text.contains("asks for permission"), "{text}");
    shim.write(value!({"type": "message.withdrawn", "id": first}));
    shim.notify();
    let (second, again) = shim.given();
    assert_eq!(text, again);
    shim.write(value!({"type": "message.unknown", "id": second}));
    shim.notify();
    // Whatever else it is given comes after that.
    home.run(&["message", &lead, "more"]);
    assert_eq!(shim.given().1, "more");
}

#[test]
fn a_report_that_is_found_after_nobody_could_tell_has_arrived() {
    let home = Home::new();
    let (lead, _) = home.lead(&[nested("asks", &["--permission"])]);
    home.wait_for_story(&lead, &["request", "permissions"]);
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
fn a_held_message_goes_along_once_though_the_daemon_is_killed_around_it() {
    let home = Home::new();
    let handle = home.cold("4000", &[]);
    home.hold(&handle, "kept words");
    home.kill_daemon();
    let texts = |it: &ThreadState| it.held.iter().map(|it| it.text.clone()).collect::<Vec<_>>();
    assert_eq!(texts(&home.show(&handle)), ["kept words"]);
    let carried = || {
        let log = std::fs::read_to_string(home.log(&handle)).unwrap();
        let ends = log.lines().filter(|it| it.contains("execution.completed"));
        ends.filter(|it| it.contains("kept words")).count()
    };
    // Its next execution is for the report.
    wait_for(|| carried() == 1);
    home.kill_daemon();
    let ended = home.end(&handle);
    assert_eq!((ended.status, carried()), (Status::Ok, 1), "{ended:?}");
    assert!(
        ended.held.is_empty() && ended.undelivered.is_empty(),
        "{ended:?}"
    );
}

#[test]
fn no_unrelated_agent_sees_what_has_not_reached_another() {
    let home = Home::new();
    let holding = home.cold("60000", &[]);
    home.hold(&holding, "for its eyes");
    // Held, and then sent to one that can't be started any more.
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
    // Of the two that are held it sees its own.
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

/// Wherever a conversation is shown, its agent decides only what its own process could do unasked, and the one that
/// shows it.
#[test]
fn no_agent_allows_more_by_having_its_conversation_shown_elsewhere() {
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
            cwd: home.work.path().into(),
            ..NewSpawn::default()
        }),
        env: Vec::new(),
    });
    // One whose CLI may refuse or ask itself, and so may not allow a spawn anything.
    let asks_itself = [&FAKE[..], &["--arg", "--permission"]].concat();
    for (own, other, may_allow) in [
        (&FAKE[..], None, true),
        (&FAKE[..], Some(&asks_itself[..]), false),
        (&asks_itself[..], Some(&FAKE[..]), false),
    ] {
        let mut chat = Chat::start(&home, own);
        let list = home.every_thread();
        let handles = list.iter().map(|it| home::handle_in(it));
        let chats = handles.filter_map(|it| it.strip_prefix('c')?.parse::<u32>().ok());
        let handle = format!("c{}", chats.max().unwrap());
        let session = home.show(&handle).native_id.unwrap();
        let spawn = match chat.ask(&session, &starts) {
            ClientResponse::Accepted(accepted) => accepted.handle,
            other => panic!("{other:?}"),
        };
        let mut chat = match other {
            None => chat,
            Some(other) => {
                chat.exit();
                let mut chat = Chat::start(&home, other);
                chat.turn_to(&session);
                chat
            }
        };
        let state = home.wait_until(&spawn, |it| !it.permissions.is_empty());
        let allows = ClientRequest::Answer {
            handle: spawn.clone(),
            request_id: state.permissions[0].id.clone(),
            allow: true,
            message: None,
        };
        let answer = chat.ask(&session, &allows);
        let is_allowed = matches!(answer, ClientResponse::Done);
        assert_eq!(is_allowed, may_allow, "{other:?}: {answer:?}");
        chat.exit();
    }
}
