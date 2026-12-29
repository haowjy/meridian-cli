//! What a TUI and `codex app-server` 0.180 say to each other, cut to what is read of it.

use super::super::{Telling, TuiLink};
use super::*;
use std::fs::OpenOptions;
use std::io::Write;

const HERE: &str = "thread";
/// As the rules have it for a refusal, and an error that isn't among them.
const RUNS: &str = "failed to submit turn input: EmptyInput";
const BROKEN: &str = "failed to submit turn input: the disk is full";

struct World {
    link: TuiLink,
    talk: Talk,
    ids: u64,
    directory: tempfile::TempDir,
}

impl World {
    /// The person had a turn, which has ended.
    fn new() -> Self {
        let mut world = Self {
            link: TuiLink::default(),
            talk: Talk::default(),
            ids: 0,
            directory: tempfile::tempdir().unwrap(),
        };
        world.open(HERE, "idle", json!({}));
        assert_eq!(world.news(), [shown(HERE)]);
        let id = world.prompt("first", None)["id"].take();
        world.hear(json!({ "id": id, "result": { "turn": { "id": "t0" } } }));
        world.begin("t0");
        world.take_prompt("t0", "first");
        world.end("t0", "completed");
        assert_eq!(world.news(), [News::Began, News::Wrote, ended(true)]);
        world
    }

    fn open(&mut self, thread: &str, status: &str, config: Value) {
        let params = json!({ "threadId": thread });
        let request = json!({ "id": 1, "method": "thread/resume", "params": params }).to_string();
        let FromTui::Open(opening) = self.link.from_tui(&request, &mut self.talk) else {
            panic!("it opens nothing")
        };
        self.link.open(opening, Telling::default());
        let answer = self.hear(json!({ "id": 1, "result": { "config": config } }));
        assert_eq!(answer, Some(Instead::ToServer(request)));
        let thread = json!({ "id": thread, "path": self.path(), "status": { "type": status } });
        let answer = json!({ "id": 1, "result": { "thread": thread } });
        assert_eq!(self.hear(answer), None);
    }

    /// The TUI's connection drops while a turn runs, and the next one opens the conversation again. Returns the ID of what Codex
    /// is asked.
    fn reconnect(&mut self) -> Value {
        self.talk.disconnected();
        self.news();
        self.open(HERE, "active", json!({}));
        let news = self.news();
        let [News::Shown { .. }, News::ToServer(question)] = &news[..] else {
            panic!("{news:?}")
        };
        let question: Value = serde_json::from_str(question).unwrap();
        assert_eq!(question["method"], "thread/turns/list");
        question["id"].clone()
    }

    fn path(&self) -> PathBuf {
        self.directory.path().join("rollout.jsonl")
    }

    fn news(&mut self) -> Vec<News> {
        let mut news = self.talk.news();
        news.retain(|it| *it != News::Look);
        news
    }

    fn hear(&mut self, message: Value) -> Option<Instead> {
        let message = message.to_string();
        self.link.from_server(&message, &mut self.talk, 0).instead
    }

    /// Returns what goes to the server.
    fn prompt(&mut self, prompt: &str, given: Option<&str>) -> Value {
        self.ids += 1;
        let params = json!({
            "threadId": HERE, "input": [{ "type": "text", "text": "hi" }], "clientUserMessageId": prompt,
        });
        let request = json!({ "id": 100 + self.ids, "method": "turn/start", "params": params });
        let FromTui::Hold(held) = self.link.from_tui(&request.to_string(), &mut self.talk) else {
            panic!("it isn't held")
        };
        let sent = self.talk.let_go(held, given.map(gift));
        let mut sent: Value = serde_json::from_str(&sent).unwrap();
        let entries = sent["params"]
            .as_object_mut()
            .unwrap()
            .remove("additionalContext");
        assert_eq!(sent, request);
        assert_eq!(entries.is_some(), given.is_some());
        sent
    }

    /// Sends one without a prompt, if that may be.
    fn start(&mut self, offer: &str) -> bool {
        self.talk.start(gift(offer), "now").is_some()
    }

    fn answer(&mut self, offer: &str, turn: &str) {
        let answer =
            json!({ "id": format!("meridian:{offer}"), "result": { "turn": { "id": turn } } });
        assert_eq!(self.hear(answer), Some(Instead::Nothing));
    }

    fn event(&mut self, method: &str, mut params: Value) {
        params["threadId"] = json!(HERE);
        assert_eq!(
            self.hear(json!({ "method": method, "params": params })),
            None
        );
    }

    fn begin(&mut self, turn: &str) {
        self.event("turn/started", json!({ "turn": { "id": turn } }));
    }

    fn end(&mut self, turn: &str, status: &str) {
        self.event(
            "turn/completed",
            json!({ "turn": { "id": turn, "status": status } }),
        );
    }

    fn take_prompt(&mut self, turn: &str, prompt: &str) {
        let item = json!({ "type": "userMessage", "clientId": prompt });
        self.event("item/completed", json!({ "turnId": turn, "item": item }));
    }

    /// What the TUI shows of one of ours.
    fn show(&mut self, turn: &str, offer: &str) {
        let item = shown_item(offer);
        self.event("item/completed", json!({ "turnId": turn, "item": item }));
    }

    fn save(&self, payload: Value) {
        let mut file = OpenOptions::new();
        let mut file = file.create(true).append(true).open(self.path()).unwrap();
        writeln!(file, "{}", json!({ "payload": payload })).unwrap();
    }

    fn save_offer(&self, offer: &str) {
        self.save(json!({ "type": "function_call_output", "output": format!("x\n[meridian:{offer} 1/1]") }));
    }

    fn save_end(&self, turn: &str) {
        self.save(json!({ "type": "task_complete", "turn_id": turn }));
    }

    /// What is known of the offers once somebody has looked, and what else came of that.
    fn look(&mut self) -> Vec<News> {
        self.look_with(None)
    }

    fn last_look(&mut self) -> Vec<News> {
        self.look_with(Some(&ExitOutcome {
            code: Some(0),
            signal: None,
            killed: 0,
        }))
    }

    fn look_with(&mut self, ended: Option<&ExitOutcome>) -> Vec<News> {
        self.news();
        for look in self.talk.to_look(ended) {
            self.talk.looked(look.read());
        }
        self.news()
    }

    /// Whether a request of the server's goes to the person. If not, it is declined.
    fn asks_person(&mut self, id: u32, method: &str, params: Value) -> bool {
        match self.hear(json!({ "id": id, "method": method, "params": params })) {
            None => true,
            Some(Instead::ToServer(answer)) => {
                let answer: Value = serde_json::from_str(&answer).unwrap();
                assert_eq!(answer["id"], id);
                assert!(Approval::of(method).unwrap().is_no(&answer), "{answer}");
                false
            }
            other => panic!("{other:?}"),
        }
    }
}

fn gift(offer: &str) -> Gift<'_> {
    Gift {
        offer,
        native_id: HERE,
        text: "a report",
        shown: Some("The report of **p1** is in."),
    }
}

fn shown_item(offer: &str) -> Value {
    let output = format!("<heartbeat>\n{}\n</heartbeat>", offer::automation(offer));
    json!({ "type": "functionCallOutput", "kind": "automation", "output": output })
}

fn shown(thread: &str) -> News {
    News::Shown {
        native_id: thread.to_owned(),
    }
}

fn ended(is_by_itself: bool) -> News {
    News::Ended {
        native_id: HERE.to_owned(),
        is_by_itself,
        context_tokens: None,
    }
}

fn settled(offer: &str, fate: Fate) -> News {
    News::Settled {
        offer: offer.to_owned(),
        fate,
    }
}

fn error(message: &str) -> Value {
    json!({ "error": { "code": -32600, "message": message } })
}

const APPROVALS: [&str; 5] = [
    "item/commandExecution/requestApproval",
    "item/fileChange/requestApproval",
    "item/permissions/requestApproval",
    "item/tool/requestUserInput",
    "mcpServer/elicitation/request",
];

#[test]
fn nobody_is_asked_in_a_turn_of_ours_until_the_person_joins_it() {
    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    world.begin("t1");
    let child = json!({ "turn": { "id": "t2", "rootTurnId": "t1" }, "threadId": "a-subagent" });
    world.hear(json!({ "method": "turn/started", "params": child }));
    for (id, method) in (0..).zip(APPROVALS) {
        assert!(!world.asks_person(id, method, json!({ "threadId": HERE, "turnId": "t1" })));
        // It may lack the turn.
        assert!(!world.asks_person(10 + id, method, json!({ "threadId": HERE })));
        let of_child = json!({ "threadId": "a-subagent", "turnId": "t2" });
        assert!(!world.asks_person(20 + id, method, of_child));
    }
    let other = json!({ "threadId": HERE, "turnId": "t1" });
    assert!(world.asks_person(40, "item/tool/call", other.clone()));

    // Codex has yet to take it in.
    world.prompt("mine", None);
    assert!(!world.asks_person(41, APPROVALS[0], other.clone()));
    world.take_prompt("t1", "mine");
    for (id, method) in (50..).zip(APPROVALS) {
        assert!(world.asks_person(id, method, other.clone()));
    }
    // The server asks again on a new connection.
    assert!(!world.asks_person(41, APPROVALS[0], other));
}

#[test]
fn a_stop_holds_until_codex_takes_in_a_prompt_that_was_sent_after_it() {
    let no = |approval: &str| match approval {
        "item/permissions/requestApproval" => json!({ "permissions": {} }),
        "item/tool/requestUserInput" => json!({ "answers": {} }),
        "mcpServer/elicitation/request" => json!({ "action": "cancel" }),
        _ => json!({ "decision": "cancel" }),
    };
    let stops = ["turn/interrupt", "failed", "interrupted"];
    for stop in stops.into_iter().chain(APPROVALS) {
        let mut world = World::new();
        world.prompt("one", None);
        world.begin("t1");
        world.take_prompt("t1", "one");
        world.prompt("early", None);
        world.news();
        let turn = json!({ "threadId": HERE, "turnId": "t1" });
        // Codex ends such a turn like any other at times.
        let mut status = "completed";
        match stop {
            "failed" | "interrupted" => status = stop,
            "turn/interrupt" => {
                let stop = json!({ "id": 7, "method": stop, "params": turn });
                world.link.from_tui(&stop.to_string(), &mut world.talk);
            }
            approval => {
                assert!(world.asks_person(7, approval, turn));
                let no = json!({ "id": 7, "result": no(approval) });
                world.link.from_tui(&no.to_string(), &mut world.talk);
            }
        }
        world.end("t1", status);
        assert_eq!(world.news(), [ended(false)]);
        // The TUI sends one again by itself.
        for early in ["early", "one"] {
            world.prompt(early, None);
            world.begin("t2");
            world.take_prompt("t2", early);
            world.end("t2", "completed");
            assert_eq!(world.news(), [News::Began, ended(false)], "{stop}");
        }
        assert!(!world.start("a"));

        world.prompt("late", None);
        world.begin("t3");
        world.take_prompt("t3", "late");
        world.end("t3", "completed");
        assert_eq!(world.news(), [News::Began, News::Wrote, ended(true)]);
    }
}

#[test]
fn a_prompt_opens_only_the_conversation_that_was_there_when_it_was_sent() {
    for thread in ["another", HERE] {
        let mut world = World::new();
        world.begin("t1");
        world.prompt("early", None);
        world.open(thread, "idle", json!({}));
        world.news();
        let turn = |status: &str| {
            let turn = json!({ "id": "t2", "status": status });
            json!({ "threadId": thread, "turn": turn })
        };
        world.hear(json!({ "method": "turn/started", "params": turn("inProgress") }));
        world.take_prompt("t1", "early");
        world.hear(json!({ "method": "turn/completed", "params": turn("completed") }));
        let ended = News::Ended {
            native_id: thread.to_owned(),
            is_by_itself: false,
            context_tokens: None,
        };
        assert_eq!(world.news(), [News::Began, ended]);
    }
}

/// What the TUI missed while it had no connection, Codex tells. Until then a request waits.
#[test]
fn after_a_new_connection_codex_says_whose_turn_it_is() {
    let asks = |world: &mut World, id: u32| {
        let params = json!({ "threadId": HERE, "turnId": "t1" });
        let request = json!({ "id": id, "method": APPROVALS[0], "params": params });
        let instead = world.hear(request.clone());
        (request.to_string(), instead)
    };
    let mine = json!({ "type": "userMessage", "clientId": "mine" });
    let turn = |items: Value| {
        let turn =
            json!({ "id": "t1", "status": "inProgress", "itemsView": "full", "items": items });
        json!({ "result": { "data": [turn] } })
    };
    let answers = [
        (turn(json!([shown_item("a")])), false),
        (turn(json!([shown_item("a"), mine])), true),
        (error("unknown method"), true),
    ];
    for (mut answer, is_persons) in answers {
        let mut world = World::new();
        assert!(world.start("a"));
        world.answer("a", "t1");
        world.begin("t1");
        let turn = json!({ "threadId": HERE, "turnId": "t1" });
        assert!(!world.asks_person(1, APPROVALS[0], turn.clone()));
        answer["id"] = world.reconnect();
        // It keeps the answer that it had.
        assert!(!world.asks_person(1, APPROVALS[0], turn.clone()));
        let (request, instead) = asks(&mut world, 2);
        assert_eq!(instead, Some(Instead::Nothing));
        assert_eq!(world.news(), []);
        assert_eq!(world.hear(answer), Some(Instead::Nothing));
        let news = world.news();
        match &news[..] {
            [News::ToTui(message)] if is_persons => assert_eq!(*message, request),
            [News::ToServer(_)] if !is_persons => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(world.asks_person(3, APPROVALS[0], turn), is_persons);
    }

    // Our request's answer and its item were lost with the connection.
    let mut world = World::new();
    assert!(world.start("a"));
    let mut answer = turn(json!([shown_item("a")]));
    answer["id"] = world.reconnect();
    world.hear(answer);
    let turn = json!({ "threadId": HERE, "turnId": "t1" });
    assert!(!world.asks_person(1, APPROVALS[0], turn));
}

#[test]
fn a_turn_of_ours_begins_only_where_nothing_else_does() {
    let mut world = World::new();
    world.begin("t1");
    assert!(!world.start("a"), "a turn runs");
    world.end("t1", "completed");
    let id = world.prompt("mine", None)["id"].take();
    assert!(!world.start("a"), "one is about to");
    let mut refused = error(BROKEN);
    refused["id"] = id;
    world.news();
    assert_eq!(world.hear(refused), None, "the TUI hears of it");
    assert_eq!(world.news(), [News::Waits]);
}

/// What becomes of one that began a turn of ours, by what Codex shows, saves and answers.
#[test]
fn it_has_arrived_once_the_file_has_it() {
    // The answer proves nothing, nor does the item.
    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    world.begin("t1");
    world.show("t1", "a");
    assert_eq!(world.look(), []);
    world.end("t1", "completed");
    // The file can't be written, and Codex makes up for that later.
    assert_eq!(world.look(), []);
    world.save_offer("a");
    world.save_end("t1");
    assert_eq!(world.look(), [settled("a", Fate::Arrived)]);

    // No answer says what turn it was.
    let mut world = World::new();
    assert!(world.start("a"));
    world.begin("t1");
    world.show("t1", "a");
    world.save_offer("a");
    assert_eq!(world.look(), [settled("a", Fate::Arrived)]);

    // Codex has shown it, and the model may have read it.
    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    world.begin("t1");
    world.show("t1", "a");
    world.end("t1", "completed");
    world.save_end("t1");
    assert_eq!(
        world.look(),
        [News::StartsNoTurn, settled("a", Fate::Unknown)]
    );

    // Codex took it for something else.
    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    world.begin("t1");
    world.end("t1", "completed");
    world.save_end("t1");
    let news = [News::StartsNoTurn, settled("a", Fate::NotArrived)];
    assert_eq!(world.look(), news);
}

#[test]
fn what_codex_never_answered_stays_open_until_the_server_ends() {
    for (is_shown, fate) in [(false, Fate::NotArrived), (true, Fate::Unknown)] {
        let mut world = World::new();
        assert!(world.start("a"));
        world.talk.disconnected();
        world.open(HERE, "idle", json!({}));
        if is_shown {
            world.show("t1", "a");
        }
        world.prompt("mine", None);
        world.begin("t2");
        world.take_prompt("t2", "mine");
        world.end("t2", "completed");
        world.save_end("t2");
        assert_eq!(world.look(), []);
        assert_eq!(world.last_look(), [settled("a", fate)]);
    }
}

#[test]
fn a_refused_turn_of_ours_didnt_arrive_and_needs_a_reason() {
    let refused = |world: &mut World| {
        assert!(world.start("a"));
        world.news();
        let mut answer = error(RUNS);
        answer["id"] = json!("meridian:a");
        assert_eq!(world.hear(answer), Some(Instead::Nothing));
        assert_eq!(world.news(), [settled("a", Fate::NotArrived)]);
    };
    let mut world = World::new();
    refused(&mut world);
    // The turn that was in its way is heard of a little later.
    world.begin("t1");
    world.talk.tick(REASON_LIMIT_MS);
    assert_eq!(world.news(), [News::Began]);

    let mut world = World::new();
    refused(&mut world);
    world.talk.tick(REASON_LIMIT_MS - 1);
    assert_eq!(world.news(), []);
    world.talk.tick(REASON_LIMIT_MS);
    assert_eq!(world.news(), [News::StartsNoTurn]);
}

#[test]
fn a_prompt_is_answered_as_if_nothing_went_along() {
    // Codex can't read what went along. The TUI sees the answer to the second try.
    let mut world = World::new();
    let sent = world.prompt("mine", Some("a"));
    world.news();
    let mut refused = error("Invalid request: unknown field `name`");
    refused["id"] = sent["id"].clone();
    assert_eq!(
        world.hear(refused.clone()),
        Some(Instead::ToServer(sent.to_string()))
    );
    assert_eq!(
        world.news(),
        [settled("a", Fate::NotArrived), News::TakesNothing]
    );
    assert_eq!(world.hear(refused), None);

    // The turn that it should have joined is over. The TUI sends it again by itself.
    let mut world = World::new();
    let sent = world.prompt("mine", Some("a"));
    world.news();
    let mut refused = error("no active turn to steer");
    refused["id"] = sent["id"].clone();
    assert_eq!(world.hear(refused), None);
    assert_eq!(world.news(), [settled("a", Fate::NotArrived), News::Waits]);
}

#[test]
fn after_an_error_that_isnt_known_only_a_later_turns_end_proves_that_nothing_comes() {
    let fails = || {
        let mut world = World::new();
        let id = world.prompt("mine", Some("a"))["id"].take();
        // Somebody looks before Codex has answered.
        let looks = world.talk.to_look(None);
        let seen: Vec<_> = looks.into_iter().map(Look::read).collect();
        let mut answer = error(BROKEN);
        answer["id"] = id;
        assert_eq!(world.hear(answer), None, "the prompt isn't sent again");
        assert!(world.news().contains(&News::TakesNothing));
        for seen in seen {
            world.talk.looked(seen);
        }
        assert_eq!(world.look(), []);
        world
    };
    let mut world = fails();
    world.save_offer("a");
    assert_eq!(world.look(), [settled("a", Fate::Arrived)]);

    // The turn that it may have begun or joined is over before the next one, or is that one.
    let mut world = fails();
    let id = world.prompt("next", None)["id"].take();
    world.hear(json!({ "id": id, "result": { "turn": { "id": "t2" } } }));
    assert_eq!(world.look(), []);
    world.save_end("t2");
    assert_eq!(world.look(), [settled("a", Fate::NotArrived)]);
}

#[test]
fn only_a_whole_file_after_the_servers_end_has_nothing_in_it() {
    let sent = || {
        let mut world = World::new();
        assert!(world.start("a"));
        world
    };
    assert_eq!(sent().last_look(), [settled("a", Fate::NotArrived)]);
    // Nobody could end it for certain.
    assert_eq!(sent().look(), []);
    // It can't be read.
    let mut world = sent();
    std::fs::create_dir(world.path()).unwrap();
    assert_eq!(world.last_look(), [settled("a", Fate::Unknown)]);
    // The server was ended while it wrote.
    let mut world = sent();
    std::fs::write(world.path(), "{\"payload\": {").unwrap();
    assert_eq!(world.last_look(), [settled("a", Fate::Unknown)]);
}

#[test]
fn a_prompt_that_codex_drops_takes_the_rest_with_it() {
    let mut world = World::new();
    world.begin("t1");
    let id = world.prompt("mine", Some("a"))["id"].take();
    world.hear(json!({ "id": id, "result": { "turnId": "t1" } }));
    assert_eq!(world.look(), []);
    world.save(json!({ "type": "turn_aborted", "turn_id": "t1" }));
    assert_eq!(world.look(), [settled("a", Fate::NotArrived)]);
}

#[test]
fn a_chat_whose_limit_is_too_low_is_given_nothing() {
    let mut world = World::new();
    world.open(HERE, "idle", json!({ "tool_output_token_limit": 50 }));
    assert_eq!(world.news(), [News::TakesNothing, shown(HERE)]);
    assert!(!world.start("a"));
    let params = json!({ "threadId": HERE, "input": [{}], "clientUserMessageId": "mine" });
    let request = json!({ "id": 9, "method": "turn/start", "params": params }).to_string();
    let FromTui::Hold(prompt) = world.link.from_tui(&request, &mut world.talk) else {
        panic!("it isn't held")
    };
    assert_eq!(world.talk.let_go(prompt, Some(gift("a"))), request);
    assert_eq!(world.news(), [settled("a", Fate::NotArrived)]);
}
