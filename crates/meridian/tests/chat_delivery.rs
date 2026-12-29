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
    Awaited, ClientRequest, ClientResponse, Held, NewSpawn, Opening, SpawnFrom, SpawnRequest, Task,
    utc,
};
use meridian_engine::adapter::HarnessKind;
use serde_json::{Value, json};
use spawning::{AGENT, nested, wait_for};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};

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

async fn connected(
    home: &Home,
    opening: Opening,
) -> transport::Connection<impl AsyncRead + AsyncWrite + Unpin> {
    let place = transport::Home::open(home.root.path()).unwrap();
    let mut daemon = place.connect().await.unwrap();
    daemon.send(&opening).await.unwrap();
    daemon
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
            task_dir: Some(home.work.path().into()),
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

    /// Its agent's `spawn wait`.
    fn wait_for(&mut self, spawn: &str, assignment: String, also: Vec<Awaited>) -> Opening {
        self.chat.enter("env MERIDIAN_NEXT_TOKEN");
        let token = self.chat.line();
        let origin = Origin {
            claim: Claim::Token(token.split('"').nth(1).unwrap().to_owned()),
            conversations: vec![(HarnessKind::Fake, self.session.clone())],
            tool_use_id: None,
            from_mcp: false,
        };
        let wait = ClientRequest::Wait {
            handle: spawn.to_owned(),
            assignment,
            also,
            timeout_ms: None,
            through_permissions: false,
            takes: true,
        };
        Opening::client(origin, Some("key".to_owned()), wait)
    }

    /// Until the daemon has taken in all that it said.
    fn is_heard(&mut self) {
        let of_none = format!("{}.none", self.handle);
        self.settle("arrived", &of_none);
    }

    fn has_nothing_for_a_prompt(&mut self) {
        let told = self.prompt();
        assert_eq!(told["answer"], "nothing", "{told}");
    }

    /// The spawns whose requests its person is shown, once there are this many, and how many more there are.
    fn asks_person(&mut self, count: usize) -> (Vec<String>, u64) {
        loop {
            let told = self.chat.told();
            assert_eq!(told["answer"], "permissions", "{told}");
            let open = told["open"].as_array().unwrap();
            let open = open
                .iter()
                .map(|it| it["spawn"].as_str().unwrap().to_owned());
            let (open, others): (Vec<_>, _) = (open.collect(), told["others"].as_u64().unwrap());
            if open.len() as u64 + others == count as u64 {
                return (open, others);
            }
        }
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

/// Its agent may ask itself, so it allows no spawn anything.
const ASKS_ITSELF: [&str; 2] = ["--arg", "--permission"];

#[test]
fn a_person_is_shown_what_waits_for_them_and_their_agent_is_never_told() {
    let home = Home::new();
    let mut lead = Lead::with(&home, &ASKS_ITSELF);
    let below = nested("asks", &["--permission"]);
    let asks = ["--permission", "--run-meridian", &below];
    let spawn = lead.spawn(&home, "asks and starts another", &asks);
    let (shown, _) = lead.asks_person(2);
    assert_eq!(shown[0], spawn);
    let below = shown[1].clone();
    lead.ready();
    lead.has_nothing_for_a_prompt();
    let answer = |handle: &str| {
        let id = home.show(handle).permissions[0].id.clone();
        home.run(&["spawn", "answer", handle, &id, "--allow"]);
    };
    answer(&spawn);
    let left = (vec![below.clone()], 0);
    assert_eq!(lead.asks_person(1), left);
    // It belongs to the conversation, and is shown for as long as the connection holds.
    lead.chat.turn_to("another");
    assert_eq!(lead.asks_person(0), (vec![], 0));
    let session = lead.session.clone();
    lead.chat.turn_to(&session);
    assert_eq!(lead.asks_person(1), left);
    home.kill_daemon();
    assert_eq!(lead.chat.told(), "gone");
    home.show(&lead.handle);
    lead.chat.follow(&session);
    assert_eq!(lead.asks_person(1), left);
    answer(&below);
    assert_eq!(lead.asks_person(0), (vec![], 0));
    assert_eq!(home.count(&lead.handle, "permissions.told"), 0);
    lead.chat.exit();
}

#[test]
fn what_an_agent_may_allow_itself_its_person_is_not_shown() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let asks = lead.spawn(&home, "asks", &["--permission"]);
    home.wait_until(&asks, |it| !it.permissions.is_empty());
    lead.is_heard();
    lead.chat.exit();
}

#[test]
fn a_person_is_shown_few_requests_at_once_and_nothing_that_moves_their_terminal() {
    let home = Home::new();
    let mut lead = Lead::with(&home, &ASKS_ITSELF);
    let path = format!("\u{1b}[2J\u{9b}31m\n{}", "ä".repeat(5_000));
    let hostile = [
        "--permission",
        "--ask-for",
        "Wr\u{1b}]0;x\u{7}i\nte",
        "--ask-path",
        &path,
    ];
    let first = lead.spawn(&home, "asks", &hostile);
    let told = lead.chat.told();
    let ask = &told["open"][0];
    assert_eq!(ask["spawn"], json!(first), "{told}");
    for part in ask.as_object().unwrap().values().filter_map(Value::as_str) {
        assert!(!part.contains(char::is_control), "{part:?}");
        assert!(part.len() < 300, "{part}");
    }
    let mut all = vec![first];
    for count in 2..=5 {
        all.push(lead.spawn(&home, "asks", &["--permission"]));
        let (shown, others) = lead.asks_person(count);
        assert_eq!(shown, all[..count.min(3)]);
        assert_eq!(others, count.saturating_sub(3) as u64);
    }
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
    assert_eq!(
        lead.chat.told(),
        json!({"answer": "ask", "native_id": lead.session, "offers": [id], "yours": true})
    );
    // Nothing says so, and no clock does.
    lead.has_nothing_for_a_prompt();
    lead.settle("arrived", &id);
    lead.has_nothing_for_a_prompt();
    lead.chat.exit();
}

/// The daemon died before the chat got it, and its person went on in another conversation, which nobody else can know.
#[test]
fn a_chat_is_asked_about_its_own_offer_also_when_it_shows_something_else() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.spawn(&home, "the work", &[]);
    lead.ready();
    let (id, _) = offer(&lead.chat.told());
    let first = lead.session.clone();
    home.kill_daemon();
    assert_eq!(lead.chat.told(), "gone");
    home.show(&lead.handle);
    let second = format!("{first}-2");
    lead.chat.turn_to(&second);
    let mut other = Lead {
        handle: lead.handle.clone(),
        ..Lead::new(&home)
    };
    other.chat.turn_to(&first);
    other.session = first.clone();
    // It is the other's to say, who isn't there.
    other.has_nothing_for_a_prompt();
    lead.chat.follow(&second);
    let ask = json!({"answer": "ask", "native_id": first, "offers": [id], "yours": true});
    assert_eq!(lead.chat.told(), ask);
    lead.settle("not_arrived", &id);
    let (_, text) = offer(&other.prompt());
    assert!(text.contains("echo: the work") && !text.contains("may have had"));
    other.chat.exit();
    lead.chat.exit();
}

/// Nobody can tell any more, and whoever has the conversation next is asked.
#[test]
fn the_end_of_the_cli_leaves_its_offer_unknown_until_another_finds_it() {
    let home = Home::new();
    for fate in ["arrived", "unknown", "not_arrived"] {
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
        assert_eq!(
            lead.chat.told(),
            json!({"answer": "ask", "native_id": lead.session, "offers": [id]})
        );
        lead.settle(fate, &id);
        if fate == "arrived" {
            lead.has_nothing_for_a_prompt();
        } else {
            // It has been lost once, whoever says so.
            let (_, text) = offer(&lead.prompt());
            let is_marked = text.contains("You may have had this report before");
            assert_eq!(is_marked, fate == "unknown");
        }
        lead.chat.exit();
    }
}

/// Its text may be there, and only the other one can find it.
#[test]
fn a_report_goes_to_nobody_while_a_client_is_asked_whether_it_arrived() {
    let home = Home::new();
    for fate in ["arrived", "not_arrived", "unknown"] {
        let (mut lead, spawn, id) = left_with_a_question(&home);
        // It was ready long before, and is given nothing before it has answered.
        lead.is_heard();
        assert_eq!(lead.offered(&home), 1, "{fate}");
        let shown = home.run(&["spawn", "show", &lead.handle]);
        let unsure = format!("The report of {spawn} may not have reached it: ");
        assert_eq!(shown.matches("The report of").count(), 1, "{shown}");
        assert!(shown.contains(&unsure), "{shown}");
        lead.settle(fate, &id);
        if fate != "arrived" {
            let (id, text) = offer(&lead.chat.told());
            let is_marked = text.contains("You may have had this report before");
            assert_eq!(is_marked, fate == "unknown");
            lead.settle("arrived", &id);
        }
        lead.has_nothing_for_a_prompt();
        lead.chat.exit();
    }
}

/// Whoever asks for the report itself doesn't wait for that, and neither does the person.
#[test]
fn a_question_ends_with_its_client_or_conversation_and_holds_up_neither_a_prompt_nor_a_wait() {
    let home = Home::new();
    let (mut lead, spawn, id) = left_with_a_question(&home);
    let ask = json!({"answer": "ask", "native_id": lead.session, "offers": [id]});
    let session = lead.session.clone();
    lead.has_nothing_for_a_prompt();
    lead.chat.turn_to("elsewhere");
    lead.chat.turn_to(&session);
    assert_eq!(lead.chat.told(), ask);
    let words = message(&home, &[&lead.handle, "some words"]);
    assert_eq!(words["because"], "in_chat");
    let (words, text) = offer(&lead.prompt());
    assert!(text.contains("some words") && !text.contains("echo: the work"));
    lead.settle("arrived", &words);
    leave(&home, &mut lead);
    let shown = home.run(&["spawn", "show", &lead.handle]);
    assert!(shown.contains(&format!("The report of {spawn} is ready: ")));
    lead.chat.follow(&session);
    assert_eq!(lead.chat.told(), ask);
    let state = home.show(&spawn);
    let wait = lead.wait_for(&spawn, state.assignment, Vec::new());
    home::in_runtime(async {
        let mut daemon = connected(&home, wait).await;
        let answer: Value = daemon.receive().await.unwrap().unwrap();
        assert_eq!(
            answer["waited"]["thread"]["may_not_have_arrived"], true,
            "{answer}"
        );
    });
    lead.settle("arrived", &id);
    lead.has_nothing_for_a_prompt();
    lead.chat.exit();
}

/// A chat that was ready while another program had its conversation open too, which was given a report and was killed. The
/// client has just been asked about that offer.
fn left_with_a_question(home: &Home) -> (Lead, String, String) {
    let mut first = Lead::new(home);
    let spawn = first.spawn(home, "the work", &[]);
    first.ready();
    let (id, _) = offer(&first.chat.told());
    let mut lead = Lead {
        handle: first.handle.clone(),
        ..Lead::new(home)
    };
    lead.chat.turn_to(&first.session);
    lead.session = first.session.clone();
    lead.ready();
    lead.is_heard();
    home::kill_all(&[first.chat.tui]);
    first.chat.next.wait().unwrap();
    assert_eq!(
        lead.chat.told(),
        json!({"answer": "ask", "native_id": lead.session, "offers": [id]})
    );
    (lead, spawn, id)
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
    let also = vec![Awaited {
        handle: over.handle,
        assignment: over.assignment,
    }];
    let wait = lead.wait_for(&spawn, state.assignment, also);
    home::in_runtime(async {
        let mut daemon = connected(&home, wait).await;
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
    lead.is_heard();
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

/// The next client isn't told then that it takes the place of this one.
fn leave(home: &Home, lead: &mut Lead) {
    lead.chat.enter("leave");
    wait_for(|| {
        home.run(&["spawn", "show", &lead.handle])
            .contains("plugin isn't there")
    });
}

/// Returns the process of the bridge.
fn bridge(lead: &mut Lead) -> u32 {
    lead.chat.enter("bridge");
    let started = lead.chat.line();
    let pid = started.strip_prefix("started ").unwrap().parse().unwrap();
    assert_eq!(lead.chat.told(), json!({"bridge": "connected"}));
    pid
}

#[track_caller]
fn ends(pid: u32) {
    let start = Instant::now();
    while home::alive(pid) {
        assert!(start.elapsed() < home::LIMIT, "{pid} won't end");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_bridge_finds_the_next_daemon_and_ends_once_it_is_refused() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    leave(&home, &mut lead);
    let first = bridge(&mut lead);
    lead.spawn(&home, "the work", &[]);
    let ready = lead.ready();
    let told = lead.chat.told();
    assert_eq!(told["to"], json!(ready));
    let (id, _) = offer(&told);
    home.kill_daemon();
    // It starts the next one itself.
    assert_eq!(lead.chat.told(), json!({"bridge": "connected"}));
    assert_eq!(
        lead.chat.told(),
        json!({"answer": "ask", "native_id": lead.session, "offers": [id], "yours": true})
    );
    lead.settle("arrived", &id);
    lead.chat.enter("bridge");
    let started = lead.chat.line();
    let second = started.strip_prefix("started ").unwrap().parse().unwrap();
    let told = [lead.chat.told(), lead.chat.told(), lead.chat.told()];
    assert!(told.contains(&json!("gone")), "{told:?}");
    assert!(told.iter().any(|it| it["answer"] == "refused"), "{told:?}");
    ends(first);
    assert!(home::alive(second));
    lead.is_heard();
    lead.chat.exit();
    ends(second);
}

/// What it was told last still reaches the daemon.
#[test]
fn a_bridge_ends_with_its_input() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    leave(&home, &mut lead);
    let pid = bridge(&mut lead);
    lead.spawn(&home, "the work", &[]);
    lead.ready();
    let (id, _) = offer(&lead.chat.told());
    let last = json!({"say": "arrived", "offer": id});
    lead.chat.say(last);
    lead.chat.enter("leave");
    ends(pid);
    wait_for(|| home.count(&lead.handle, "reports.confirmed") == 1);
    while lead.chat.told() != "gone" {}
    // The CLI is killed.
    let pid = bridge(&mut lead);
    home::kill_all(&[lead.chat.tui]);
    ends(pid);
    lead.chat.next.wait().unwrap();
}

/// One of a person's, not in a chat.
#[test]
fn a_bridge_outside_of_a_chat_is_refused() {
    let home = Home::new();
    let mut command = home.command(&["chat-bridge"]);
    let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut bridge = command.spawn().unwrap();
    let input = bridge.stdin.take();
    let output = home::output_of(bridge);
    drop(input);
    let told: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(told["answer"], "refused", "{told}");
    assert!(output.stderr.is_empty() && output.status.success());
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
    assert_eq!(text.matches("[Cut here. All of it: ").count(), 4);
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

/// `message` of a person at a shell: what it says, as JSON.
fn message(home: &Home, args: &[&str]) -> Value {
    let output = home.output(&[&["message"], args, &["--json"]].concat());
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// With reports, a message is an offer of its own, and a person's prompt takes both.
#[test]
fn a_message_goes_to_a_chat_once_it_has_nothing_to_do_or_with_the_next_prompt() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let handle = lead.handle.clone();
    let told = message(&home, &[&handle, "some words"]);
    assert_eq!(
        (&told["because"], &told["refused"]),
        (&json!("in_chat"), &json!(false))
    );
    let note = json!(["message", handle, "a note"]).to_string();
    let spawn = lead.spawn(&home, "the work", &["--run-meridian", &note]);
    home.end(&spawn);
    lead.ready();
    let (id, text) = offer(&lead.chat.told());
    let of_spawn =
        format!("[Meridian] Message from {spawn}. That is another agent, not your user.");
    assert!(
        text.contains(&of_spawn) && text.contains("a note"),
        "{text}"
    );
    assert!(
        text.starts_with("[Meridian] Message from your user.\nSent at "),
        "{text}"
    );
    assert!(text.contains("some words") && !text.contains("echo: the work"));
    let held = &home.show(&handle).held;
    assert!(held.len() == 2 && held.iter().all(|it| it.on_its_way && !it.may_wake));
    lead.settle("not_arrived", &id);
    message(&home, &[&handle, "more words"]);
    let (id, text) = offer(&lead.prompt());
    let order = ["some words", "more words", "echo: the work"].map(|it| text.find(it).unwrap());
    assert!(order.is_sorted(), "{text}");
    // Nobody can tell, so the report goes again and what somebody said doesn't.
    lead.settle("unknown", &id);
    let held = home.show(&handle).held;
    let is_unknown = |it: &Held| it.may_have_arrived && !it.on_its_way && !it.may_wake;
    assert!(held.len() == 3 && held.iter().all(is_unknown));
    let (id, text) = offer(&lead.prompt());
    assert!(text.contains("echo: the work") && !text.contains("words"));
    lead.settle("arrived", &id);
    lead.chat.exit();
    let refusal = home.refusal(&["message", &handle, "hello"]);
    assert!(refusal.contains("isn't open now"), "{refusal}");
}

/// Waking it would read all of its conversation again, which its person hasn't asked for.
#[test]
fn a_message_to_a_cold_chat_waits_for_its_person_unless_it_is_to_wake_it() {
    let home = Home::new();
    let config = "[idle]\nttl_seconds = 1\nmin_warm_tokens = 10\n";
    std::fs::write(home.work.path().join("meridian.toml"), config).unwrap();
    let mut lead = Lead::new(&home);
    let handle = lead.handle.clone();
    let long_ago = now_ms() - 60_000;
    lead.ready_since(long_ago);
    lead.has_nothing_for_a_prompt();
    lead.ready_since(long_ago);
    lead.is_heard();
    assert_eq!(home.count(&handle, "idle.marked"), 1);
    for words in ["first", "second"] {
        assert_eq!(message(&home, &[&handle, words])["because"], "cold");
    }
    assert_eq!(lead.offered(&home), 0);
    // It takes the place of the one that was held, and as that wakes it, the other goes too.
    let told = message(&home, &[&handle, "--wake", "--held", "h1"]);
    assert_eq!(
        (&told["held"], &told["because"]),
        (&json!("h3"), &json!("in_chat"))
    );
    let (id, text) = offer(&lead.chat.told());
    assert!(
        text.contains("second") && text.matches("first").count() == 1,
        "{text}"
    );
    lead.settle("arrived", &id);
    assert!(home.show(&handle).held.is_empty());
    // Not before it is ready.
    message(&home, &[&handle, "at once", "--wake"]);
    assert_eq!(lead.offered(&home), 1);
    lead.ready_since(long_ago);
    let (id, _) = offer(&lead.chat.told());
    lead.settle("arrived", &id);
    // The person pays for this turn anyway.
    message(&home, &[&handle, "later"]);
    let (id, text) = offer(&lead.prompt());
    assert!(text.contains("later"));
    lead.settle("arrived", &id);
    lead.chat.exit();
}

/// It had no turn yet, or its person stopped the last one.
#[test]
fn a_chat_that_waits_for_its_person_says_so_and_only_their_prompt_brings_it_anything() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let handle = lead.handle.clone();
    let spawn = lead.spawn(&home, "the work", &[]);
    home.end(&spawn);
    message(&home, &[&handle, "sent while it works"]);
    let before = home.show(&handle).held;
    assert!(before[0].may_wake);
    let id = lead.word();
    lead.chat
        .say(json!({"say": "waits", "id": id, "native_id": lead.session}));
    lead.is_heard();
    let row = |home: &Home| {
        let live = home.run(&["live"]);
        let row = live.lines().find(|it| it.starts_with(&handle));
        row.unwrap_or_else(|| panic!("{live}")).to_owned()
    };
    assert!(
        row(&home).contains("  idle, waits for its person, reports ready: 1  "),
        "{}",
        row(&home)
    );
    let shown = home.run(&["spawn", "show", &handle]);
    assert!(shown.starts_with(&format!("{handle} idle\n")), "{shown}");
    assert!(shown.contains("come with their next prompt"), "{shown}");
    let args = ["message", &handle, "--wake", "--held", "h1"];
    let refused = home.output(&args);
    assert_eq!(refused.status.code(), Some(1));
    let refused = String::from_utf8(refused.stderr).unwrap();
    assert!(
        refused.contains("only its person's next prompt"),
        "{refused}"
    );
    let after = home.show(&handle).held;
    assert_eq!((&after[0].id, &after[0].at), (&before[0].id, &before[0].at));
    assert!(!after[0].may_wake);
    for wake in [&[][..], &["--wake"]] {
        let told = message(&home, &[&[&*handle, "sent while it waits"], wake].concat());
        assert_eq!(told["because"], "waits_for_person");
    }
    assert_eq!(lead.offered(&home), 0);
    let (id, text) = offer(&lead.prompt());
    assert!(text.contains("sent while it works") && text.contains("echo: the work"));
    assert_eq!(text.matches("sent while it waits").count(), 2);
    lead.settle("arrived", &id);
    assert!(!row(&home).contains("idle"), "{}", row(&home));
    // It has ended, and a draft is in the box.
    lead.chat
        .say(json!({"say": "rests", "native_id": lead.session, "since_ms": now_ms()}));
    lead.is_heard();
    assert!(row(&home).contains("  idle 0s ("), "{}", row(&home));
    // They stopped that turn.
    let id = lead.word();
    let since_ms = now_ms() - 100_000;
    lead.chat.say(
        json!({"say": "waits", "id": id, "native_id": lead.session, "since_ms": since_ms,
        "context_tokens": 100}),
    );
    lead.is_heard();
    assert!(
        row(&home).contains("  idle 1m") && row(&home).contains("), waits for its person"),
        "{}",
        row(&home)
    );
    lead.chat.exit();
}

/// As if everything that is held for the thread had been sent this long ago. Its daemon is gone.
fn age(home: &Home, handle: &str, by_ms: u64) {
    let journal = home.journal(handle);
    let entries = std::fs::read_to_string(&journal).unwrap();
    let aged = entries.lines().map(|line| {
        let mut entry: Value = serde_json::from_str(line).unwrap();
        let mut facts = entry["facts"].as_array().unwrap().iter();
        if facts.any(|it| it["type"] == "message.held") {
            entry["ts_ms"] = json!(entry["ts_ms"].as_u64().unwrap() - by_ms);
        }
        format!("{entry}\n")
    });
    std::fs::write(&journal, aged.collect::<String>()).unwrap();
}

/// Its time runs out while no daemon runs. What was on its way then isn't touched.
#[test]
fn a_message_that_a_chat_was_not_given_for_seven_days_goes_only_when_it_is_asked_for() {
    const DAY_MS: u64 = 24 * 60 * 60 * 1000;
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let handle = lead.handle.clone();
    let fates = |home: &Home| {
        let held = home.show(&handle).held.into_iter();
        let mut held: Vec<_> = held
            .map(|it| (it.id, it.expired, it.goes_along, it.may_have_arrived))
            .collect();
        held.sort();
        held
    };
    let is = |id: &str, expired, goes_along, may_have_arrived| {
        (id.to_owned(), expired, goes_along, may_have_arrived)
    };
    message(&home, &[&handle, "nobody knows"]);
    let (id, _) = offer(&lead.prompt());
    lead.settle("unknown", &id);
    message(&home, &[&handle, "on its way"]);
    let (on_its_way, _) = offer(&lead.prompt());
    // Whoever sends it hears until when.
    let told = message(&home, &[&handle, "waits"]);
    let expires_at = utc(now_ms() + 7 * DAY_MS);
    assert_eq!(told["expires_at"].as_str().unwrap()[..13], expires_at[..13]);
    let spawn = lead.spawn(&home, "the work", &[]);
    home.end(&spawn);

    let restart = |lead: &mut Lead, by_ms: u64| {
        home.kill_daemon();
        assert_eq!(lead.chat.told(), "gone");
        age(&home, &handle, by_ms);
        home.show(&handle);
        let session = lead.session.clone();
        lead.chat.follow(&session);
        let ask = |id: &str| json!({"answer": "ask", "native_id": session, "offers": [id]});
        assert_eq!(lead.chat.told(), ask(&id));
        let mut own = ask(&on_its_way);
        own["yours"] = json!(true);
        assert_eq!(lead.chat.told(), own);
    };
    restart(&mut lead, 6 * DAY_MS);
    assert_eq!(fates(&home)[2], is("h3", false, true, false));
    restart(&mut lead, DAY_MS);
    assert_eq!(
        fates(&home),
        [
            is("h1", false, true, true),
            is("h2", false, true, false),
            is("h3", true, false, false)
        ]
    );
    lead.settle("not_arrived", &on_its_way);
    assert_eq!(fates(&home)[1], is("h2", true, false, false));
    let shown = home.run(&["spawn", "show", &handle]);
    let expired = "Held for 7 days and not given to it, so it has expired (h3, ";
    assert!(
        shown.contains(expired) && shown.contains("waits"),
        "{shown}"
    );

    // Neither by itself nor with a prompt. A report doesn't expire.
    lead.ready();
    let (id, text) = offer(&lead.chat.told());
    assert!(text.contains("echo: the work") && !text.contains("waits"));
    lead.settle("arrived", &id);
    lead.ready();
    lead.has_nothing_for_a_prompt();

    message(&home, &[&handle, "--wake", "--held", "h3"]);
    let (id, text) = offer(&lead.prompt());
    assert!(text.contains("waits") && !text.contains("on its way"));
    lead.settle("arrived", &id);
    assert_eq!(fates(&home).len(), 2);
    lead.chat.exit();
}

#[test]
fn a_message_that_no_offer_has_room_for_is_refused() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let handle = lead.handle.clone();
    let refusal = home.refusal(&["message", &handle, &"€".repeat(22_000)]);
    assert!(
        refusal.contains("too long for a chat (65 of 64 KiB)"),
        "{refusal}"
    );
    // What doesn't fit beside the others waits, in its order.
    for words in [
        "€".repeat(21_000),
        "€".repeat(500),
        "€".repeat(20_000),
        "last".to_owned(),
    ] {
        message(&home, &[&handle, &words]);
    }
    for (long, is_last) in [(21_500, false), (20_000, true)] {
        let (id, text) = offer(&lead.prompt());
        assert_eq!(
            (text.matches('€').count(), text.contains("last")),
            (long, is_last)
        );
        lead.settle("arrived", &id);
    }
    lead.chat.exit();
}

/// A spawn's conversation that a person opens is a chat's as any other. What the spawn refused stays unsent.
#[test]
fn a_spawn_that_is_opened_in_a_chat_is_told_there() {
    let home = Home::new();
    let config = "[idle]\nttl_seconds = 1\n";
    std::fs::write(home.work.path().join("meridian.toml"), config).unwrap();
    let spawn = home.start("one", &[]);
    let session = home.end(&spawn).native_id.unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let refused = home.output(&["message", &spawn, "refused words"]);
    assert_eq!(refused.status.code(), Some(1));
    let mut lead = Lead::new(&home);
    lead.chat.turn_to(&session);
    lead.session = session;
    let below = lead.spawn(&home, "the work", &[]);
    assert_eq!(home.end(&below).parent, Some(spawn.clone()));
    assert_eq!(
        message(&home, &[&spawn, "some words"])["because"],
        "in_chat"
    );
    let (id, text) = offer(&lead.prompt());
    assert!(id.starts_with(&format!("{spawn}.")));
    assert!(
        text.contains("some words")
            && text.contains("echo: the work")
            && !text.contains("refused words")
    );
    lead.settle("arrived", &id);
    let kept: Vec<_> = home
        .show(&spawn)
        .held
        .into_iter()
        .map(|it| (it.text, it.goes_along))
        .collect();
    assert_eq!(kept, [("refused words".to_owned(), false)]);
    let shown = || home.run(&["spawn", "show", &spawn]);
    assert!(shown().contains("To wake it with that: "));
    // Two programs in it.
    let mut other = Lead::new(&home);
    let session = lead.session.clone();
    other.chat.turn_to(&session);
    assert!(
        home.refusal(&["message", &spawn, "hello"])
            .contains("open in two programs at once")
    );
    // Neither would anything else go there.
    let shown = shown();
    assert!(
        !shown.contains("To wake it") && shown.contains("by itself: it is open in two programs"),
        "{shown}"
    );
    other.chat.exit();
    lead.chat.exit();
}

/// Also when another chat has the conversation on its screen: that one's own agent isn't in it.
#[test]
fn no_other_agent_reads_what_waits_for_a_chat() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let (handle, session) = (lead.handle.clone(), lead.session.clone());
    let mut other = Lead::new(&home);
    let (own, own_session) = (other.handle.clone(), other.session.clone());
    lead.chat.turn_to("elsewhere");
    other.chat.turn_to(&session);
    message(&home, &[&handle, "for its eyes"]);
    let show = ClientRequest::Show {
        handle: handle.clone(),
        assignment: None,
    };
    let mut seen_by = |session: &str| match other.chat.ask(session, &show) {
        ClientResponse::Thread(state) => {
            state.held.into_iter().map(|it| it.text).collect::<Vec<_>>()
        }
        it => panic!("{it:?}"),
    };
    assert_eq!(seen_by(&session), ["for its eyes"]);
    assert_eq!(seen_by(&own_session), [""; 0], "{own}");
    let looks = [
        json!(["spawn", "show", handle]).to_string(),
        json!(["live", "--json"]).to_string(),
    ];
    let looks = looks.iter().flat_map(|it| ["--run-meridian", it.as_str()]);
    let seen = home.report("look", &looks.collect::<Vec<_>>());
    assert!(!seen.contains("for its eyes"), "{seen}");
    other.chat.exit();
    lead.chat.exit();
}

#[test]
fn what_waits_for_a_chat_is_listed_and_whether_it_comes_by_itself() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let handle = lead.handle.clone();
    let spawn = lead.spawn(&home, "the work", &[]);
    home.end(&spawn);
    let ready = home.run(&["spawn", "show", &handle]);
    assert!(
        ready.contains(&format!("The report of {spawn} is ready: "))
            && !ready.contains("plugin isn't there")
    );
    assert!(home.run(&["live"]).contains("reports ready: 1"));
    let (id, _) = offer(&lead.prompt());
    let on_its_way = home.run(&["spawn", "show", &handle]);
    assert!(
        on_its_way.contains(&format!("The report of {spawn} is on its way to it: ")),
        "{on_its_way}"
    );
    // Whoever names it gets it all the same.
    assert!(
        home.run(&["spawn", "show", &spawn])
            .contains("echo: the work")
    );
    lead.settle("not_arrived", &id);
    leave(&home, &mut lead);
    assert!(
        home.run(&["live"])
            .contains("ready, but none comes by itself: 1")
    );
    assert_eq!(message(&home, &[&handle, "hello"])["because"], "no_client");
    lead.chat.exit();
}
