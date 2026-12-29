//! What a person's chat is given, by a client that says what Meridian's plugin does.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use chats::{Chat, FAKE};
use home::Home;
use meridian::limits::{Claim, Origin};
use meridian::transport;
use meridian::wire::{
    Awaited, ClientRequest, ClientResponse, NewSpawn, Opening, SpawnFrom, SpawnRequest, Task,
};
use meridian_engine::adapter::HarnessKind;
use serde_json::{Value, json};
use spawning::{AGENT, wait_for};
use std::time::Duration;

fn now_ms() -> u64 {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap();
    now.as_millis().try_into().unwrap()
}

/// An offer: its ID and its text, whose last line says the same.
fn offer(told: &Value) -> (String, String) {
    assert_eq!(told["answer"], "offer", "{told}");
    let [id, text] = ["offer", "text"].map(|it| told[it].as_str().unwrap().to_owned());
    assert!(text.ends_with(&format!("\n\n[meridian:{id}]")), "{text}");
    assert!(text.len() <= 64 << 10);
    (id, text)
}

/// A chat whose person had a turn, which has ended.
struct Lead {
    chat: Chat,
    handle: String,
    session: String,
    words: u32,
}

impl Lead {
    fn new(home: &Home) -> Self {
        Self::with(home, &[])
    }

    fn with(home: &Home, args: &[&str]) -> Self {
        let chat = Chat::start(home, &[&FAKE[..], args].concat());
        let threads = home.every_thread();
        let handles = threads.iter().map(|it| home::handle_in(it));
        let handles = handles.filter_map(|it| it.strip_prefix('c')?.parse::<u32>().ok());
        let handle = format!("c{}", handles.max().unwrap());
        let session = home.show(&handle).native_id.unwrap();
        let mut lead = Self {
            chat,
            handle,
            session: session.clone(),
            words: 0,
        };
        lead.chat.turn_to(&session);
        lead.chat.follow(&session);
        lead
    }

    /// Its agent starts one.
    fn spawn(&mut self, home: &Home, prompt: &str, args: &[&str]) -> String {
        let new = NewSpawn {
            harness: Some(HarnessKind::Fake),
            program: Some(AGENT.into()),
            args: args.iter().map(|it| (*it).to_owned()).collect(),
            cwd: home.work.path().into(),
            ..NewSpawn::default()
        };
        let task = Task {
            prompt: prompt.to_owned(),
            ..Task::default()
        };
        let request = ClientRequest::Spawn(SpawnRequest {
            task,
            from: SpawnFrom::New(new),
            env: Vec::new(),
        });
        match self.chat.ask(&self.session, &request) {
            ClientResponse::Accepted(accepted) => accepted.handle,
            other => panic!("{other:?}"),
        }
    }

    fn word(&mut self) -> String {
        self.words += 1;
        format!("w{}", self.words)
    }

    /// Returns the word's ID.
    fn ready_since(&mut self, since_ms: u64) -> String {
        let id = self.word();
        self.chat.say(
            json!({"say": "ready", "id": id, "native_id": self.session, "since_ms": since_ms,
            "context_tokens": 100}),
        );
        id
    }

    fn ready(&mut self) -> String {
        self.ready_since(now_ms())
    }

    /// What goes along with the person's prompt.
    fn prompt(&mut self) -> Value {
        let id = self.word();
        self.chat
            .say(json!({"say": "prompt", "id": id, "native_id": self.session}));
        let told = self.chat.told();
        assert_eq!(told["to"], json!(id), "{told}");
        told
    }

    fn settle(&mut self, fate: &str, offer: &str) {
        self.chat.say(json!({"say": fate, "offer": offer}));
        let told = self.chat.told();
        assert_eq!(told, json!({"answer": "settled", "offer": offer}));
    }

    fn has_nothing_for_a_prompt(&mut self) {
        let told = self.prompt();
        assert_eq!(told["answer"], "nothing", "{told}");
    }

    /// What it was journaled to be offered.
    fn offered(&self, home: &Home) -> usize {
        home.count(&self.handle, "reports.given")
    }
}

#[test]
fn a_ready_chat_is_given_a_report_once() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let spawn = lead.spawn(&home, "the work", &[]);
    let ready = lead.ready();
    let told = lead.chat.told();
    assert_eq!(told["to"], json!(ready));
    let (id, text) = offer(&told);
    assert!(id.starts_with(&format!("{}.", lead.handle)));
    assert!(text.contains("echo: the work") && text.contains(&format!("## {spawn}: ")));
    assert!(!text.contains("may have had"));
    // It is on its way, and isn't ready any more.
    lead.has_nothing_for_a_prompt();
    lead.settle("arrived", &id);
    // Said again when the answer was lost.
    lead.settle("arrived", &id);
    lead.settle("not_arrived", &id);
    lead.ready();
    lead.has_nothing_for_a_prompt();
    assert_eq!(lead.offered(&home), 1);
    assert_eq!(home.count(&lead.handle, "reports.confirmed"), 1);
    lead.chat.exit();
}

/// One that was ready before the last turn ended goes at once, and otherwise all of them together.
#[test]
fn reports_wait_for_each_other_only_in_an_idle_chat() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let first = lead.spawn(&home, "first", &[]);
    let gate = home.work.path().join("gate");
    let second = lead.spawn(&home, "second", &["--hold-until", gate.to_str().unwrap()]);
    let since = now_ms() - 60_000;
    home.end(&first);
    lead.ready_since(since);
    let (id, text) = offer(&lead.prompt());
    assert!(text.contains("echo: first") && text.contains(&format!("Still running: {second}")));
    lead.settle("not_arrived", &id);
    lead.ready_since(since);
    std::fs::write(&gate, "").unwrap();
    let (id, text) = offer(&lead.chat.told());
    assert!(
        text.contains("2 reports") && text.contains("echo: first") && text.contains("echo: second")
    );
    lead.settle("arrived", &id);
    assert_eq!(lead.offered(&home), 2);
    lead.chat.exit();
}

#[test]
fn a_report_goes_again_marked_only_when_nobody_can_tell_and_twice_at_most() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let spawn = lead.spawn(&home, "the work", &[]);
    home.end(&spawn);
    let marked = [false, false, true];
    for (fate, is_marked) in ["not_arrived", "unknown", "unknown"]
        .into_iter()
        .zip(marked)
    {
        lead.ready();
        let (id, text) = offer(&lead.chat.told());
        assert_eq!(
            text.contains("You may have had this report before"),
            is_marked,
            "{fate}"
        );
        lead.settle(fate, &id);
    }
    lead.ready();
    lead.has_nothing_for_a_prompt();
    lead.chat.exit();
}

#[test]
fn permission_requests_go_first_and_with_a_prompt_all_goes_at_once() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let ends = lead.spawn(&home, "ends", &[]);
    home.end(&ends);
    let asks = lead.spawn(&home, "asks", &["--permission"]);
    home.wait_until(&asks, |it| !it.permissions.is_empty());
    let (id, text) = {
        lead.ready();
        offer(&lead.chat.told())
    };
    assert!(text.contains(&format!("## {asks} asks to use Write")) && !text.contains("echo: ends"));
    lead.settle("not_arrived", &id);
    let (id, text) = offer(&lead.prompt());
    assert!(text.contains(&format!("## {asks} asks to use Write")) && text.contains("echo: ends"));
    lead.settle("arrived", &id);
    lead.ready();
    lead.has_nothing_for_a_prompt();
    lead.chat.exit();
}

#[test]
fn an_offer_outlives_the_daemon_and_its_client_is_asked_about_it() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.spawn(&home, "the work", &[]);
    lead.ready();
    let (id, _) = offer(&lead.chat.told());
    home.kill_daemon();
    assert_eq!(lead.chat.told(), "gone");
    // Any command starts the next one.
    home.show(&lead.handle);
    let session = lead.session.clone();
    lead.chat.follow(&session);
    assert_eq!(lead.chat.told(), json!({"answer": "ask", "offers": [id]}));
    // Nothing says so, and no clock does.
    lead.has_nothing_for_a_prompt();
    lead.settle("arrived", &id);
    lead.has_nothing_for_a_prompt();
    lead.chat.exit();
}

/// Nobody can tell any more, and whoever has the conversation next is asked.
#[test]
fn the_end_of_the_cli_leaves_its_offer_unknown_until_another_finds_it() {
    let home = Home::new();
    for is_found in [true, false] {
        let mut lead = Lead::new(&home);
        lead.spawn(&home, "the work", &[]);
        lead.ready();
        let (id, _) = offer(&lead.chat.told());
        let (handle, session) = (lead.handle.clone(), lead.session.clone());
        lead.chat.exit();
        wait_for(|| home.count(&handle, "reports.lost") == 1);
        // In a chat of another conversation that opens this one.
        let mut lead = Lead {
            handle,
            ..Lead::new(&home)
        };
        lead.chat.turn_to(&session);
        lead.session = session;
        assert_eq!(lead.chat.told(), json!({"answer": "ask", "offers": [id]}));
        if is_found {
            lead.settle("arrived", &id);
            lead.has_nothing_for_a_prompt();
        } else {
            lead.settle("unknown", &id);
            // It has been lost once, whoever says so.
            let (_, text) = offer(&lead.prompt());
            assert!(text.contains("You may have had this report before"));
        }
        lead.chat.exit();
    }
}

/// The agent's own `spawn wait` goes first, until it ends without having printed anything.
#[test]
fn an_open_wait_keeps_its_reports_from_the_chat() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let gate = home.work.path().join("gate");
    let spawn = lead.spawn(&home, "the work", &["--hold-until", gate.to_str().unwrap()]);
    let state = home.show(&spawn);
    let over = lead.spawn(&home, "over", &[]);
    let over = home.end(&over);
    lead.chat.enter("env MERIDIAN_NEXT_TOKEN");
    let token = lead.chat.line();
    let origin = Origin {
        claim: Claim::Token(token.split('"').nth(1).unwrap().to_owned()),
        conversations: vec![(HarnessKind::Fake, lead.session.clone())],
        tool_use_id: None,
        from_mcp: false,
    };
    let wait = ClientRequest::Wait {
        handle: spawn.clone(),
        assignment: state.assignment,
        also: vec![Awaited {
            handle: over.handle,
            assignment: over.assignment,
        }],
        timeout_ms: None,
        through_permissions: false,
        takes: true,
    };
    home::in_runtime(async {
        let place = transport::Home::open(home.root.path()).unwrap();
        let mut daemon = place.connect().await.unwrap();
        let opening = Opening::client(origin, Some("key".to_owned()), wait);
        daemon.send(&opening).await.unwrap();
        // The daemon has the request once it answers another.
        home.show(&lead.handle);
        lead.has_nothing_for_a_prompt();
        lead.ready();
        std::fs::write(&gate, "").unwrap();
        let answer: Value = daemon.receive().await.unwrap().unwrap();
        assert!(answer["waited"].is_object(), "{answer}");
        // It has it, and hasn't said yet whether it was printed.
        lead.has_nothing_for_a_prompt();
        assert_eq!(lead.offered(&home), 1);
    });
    wait_for(|| home.count(&lead.handle, "reports.lost") == 1);
    let (id, text) = offer(&lead.prompt());
    assert!(text.contains("You may have had this report before"));
    lead.settle("arrived", &id);
    lead.chat.exit();
}

/// The reports stay with the conversation that asked, whichever chat has it on the screen.
#[test]
fn a_report_goes_only_where_its_conversation_is_shown() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let own = lead.session.clone();
    let spawn = lead.spawn(&home, "the work", &[]);
    home.end(&spawn);
    let mut other = Lead::new(&home);
    // A word for a conversation that isn't there gets nothing, now or later.
    lead.chat.turn_to("elsewhere");
    lead.ready();
    assert_eq!(lead.chat.told()["answer"], "nothing");
    lead.has_nothing_for_a_prompt();
    // Neither gets it while both have it.
    other.chat.turn_to(&own);
    other.session = own.clone();
    lead.chat.turn_to(&own);
    lead.ready();
    lead.has_nothing_for_a_prompt();
    other.has_nothing_for_a_prompt();
    other.ready();
    lead.chat.turn_to("elsewhere");
    let (id, text) = offer(&other.chat.told());
    assert!(text.contains("echo: the work"));
    // The first may speak for it too, as it had that conversation.
    lead.settle("arrived", &id);
    other.has_nothing_for_a_prompt();
    // No other chat may.
    let mut third = Lead::new(&home);
    let spawn = third.spawn(&home, "more work", &[]);
    home.end(&spawn);
    let (id, _) = offer(&third.prompt());
    lead.chat.say(json!({"say": "not_arrived", "offer": id}));
    assert_eq!(lead.chat.told()["answer"], "refused");
    assert_eq!(lead.chat.told(), "gone");
    third.settle("arrived", &id);
    for it in [lead, other, third] {
        it.chat.exit();
    }
}

#[test]
fn only_the_newest_client_of_a_chat_counts_and_an_unknown_word_ends_it() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.ready();
    let session = lead.session.clone();
    lead.chat.enter(&format!("follow {session}"));
    let told = [lead.chat.told(), lead.chat.told(), lead.chat.told()];
    assert!(
        told.contains(&json!("done")) && told.contains(&json!("gone")),
        "{told:?}"
    );
    assert!(told.iter().any(|it| it["answer"] == "refused"), "{told:?}");
    // What the first one said has ended with it.
    let spawn = lead.spawn(&home, "the work", &[]);
    home.end(&spawn);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(lead.offered(&home), 0);
    lead.chat.say(json!({"say": "something newer"}));
    assert_eq!(lead.chat.told()["answer"], "refused");
    assert_eq!(lead.chat.told(), "gone");
    lead.chat.exit();
}

#[test]
fn an_offer_never_gets_longer_than_a_chat_takes() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    // Three bytes each, which don't end where a report has to be cut.
    let long = "€".repeat(9_000);
    let spawns: Vec<_> = (0..4)
        .map(|_| lead.spawn(&home, &long, &["--fill", "9000"]))
        .collect();
    for spawn in &spawns {
        home.end(spawn);
    }
    let (id, text) = offer(&lead.prompt());
    assert!(text.len() > 60_000, "{}", text.len());
    for spawn in &spawns {
        assert!(text.contains(&format!("spawn show {spawn}")), "{spawn}");
    }
    assert_eq!(text.matches("[Cut here]").count(), 4);
    lead.settle("arrived", &id);
    lead.chat.exit();
}

/// What an idle chat costs to wake depends on when its last turn ended, which its client alone knows.
#[test]
fn since_when_a_chat_is_idle_is_written_once_for_each_turn() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let since = now_ms() - 5_000;
    for since in [since, since, since + 1_000] {
        lead.ready_since(since);
        lead.has_nothing_for_a_prompt();
    }
    assert_eq!(home.count(&lead.handle, "idle.marked"), 2);
    lead.chat.exit();
}
