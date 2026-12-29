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
        assert_eq!(world.news(), [began(), wrote(), ended(true)]);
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

    /// The TUI's connection breaks off, and the next one opens the conversation again.
    fn reconnect(&mut self, status: &str) {
        self.talk.disconnected();
        self.open(HERE, status, json!({}));
        self.news();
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
        self.link.from_server(&message, &mut self.talk).instead
    }

    /// Returns what goes to the server.
    fn prompt(&mut self, prompt: &str, given: Option<&str>) -> Value {
        self.prompt_to(HERE, prompt, given)
    }

    fn prompt_to(&mut self, thread: &str, prompt: &str, given: Option<&str>) -> Value {
        self.ids += 1;
        let params = json!({
            "threadId": thread, "input": [{ "type": "text", "text": "hi" }], "clientUserMessageId": prompt,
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

fn began() -> News {
    let native_id = HERE.to_owned();
    News::Began { native_id }
}

fn wrote() -> News {
    let native_id = HERE.to_owned();
    News::Wrote { native_id }
}

fn waits() -> News {
    let native_id = HERE.to_owned();
    News::Waits { native_id }
}

fn takes_nothing() -> News {
    let native_id = HERE.to_owned();
    News::TakesNothing { native_id }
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
    world.show("t1", "a");
    let child = json!({ "turn": { "id": "t2", "rootTurnId": "t1" }, "threadId": "a-subagent" });
    world.hear(json!({ "method": "turn/started", "params": child }));
    for (id, method) in (0..).zip(APPROVALS) {
        assert!(!world.asks_person(id, method, json!({ "threadId": HERE, "turnId": "t1" })));
        let of_child = json!({ "threadId": "a-subagent", "turnId": "t2" });
        assert!(!world.asks_person(20 + id, method, of_child));
    }
    // What a subagent is told is no prompt of the person's.
    let item = json!({ "type": "userMessage" });
    let params = json!({ "threadId": "a-subagent", "turnId": "t2", "item": item });
    world.hear(json!({ "method": "item/completed", "params": params }));
    let other = json!({ "threadId": HERE, "turnId": "t1" });
    // Codex names no turn only where none runs.
    assert!(world.asks_person(42, APPROVALS[4], json!({ "threadId": HERE })));
    // The person looks at another conversation meanwhile.
    world.open("another", "idle", json!({}));
    world.open(HERE, "active", json!({}));
    assert!(!world.asks_person(43, APPROVALS[0], other.clone()));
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
            assert_eq!(world.news(), [began(), ended(false)], "{stop}");
        }
        assert!(!world.start("a"));

        world.prompt("late", None);
        world.begin("t3");
        world.take_prompt("t3", "late");
        world.end("t3", "completed");
        assert_eq!(world.news(), [began(), wrote(), ended(true)]);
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
        let native_id = thread.to_owned();
        assert_eq!(world.news(), [News::Began { native_id }, ended]);
    }
}

/// The person has left this conversation, and had a turn in another one that ended well.
fn in_another(world: &mut World) {
    world.open("another", "idle", json!({}));
    world.prompt_to("another", "there", None);
    let id = json!(100 + world.ids);
    world.hear(json!({ "id": id, "result": { "turn": { "id": "t9" } } }));
    let turn =
        |status: &str| json!({ "threadId": "another", "turn": { "id": "t9", "status": status } });
    world.hear(json!({ "method": "turn/started", "params": turn("inProgress") }));
    let item = json!({ "type": "userMessage", "clientId": "there" });
    let params = json!({ "threadId": "another", "turnId": "t9", "item": item });
    world.hear(json!({ "method": "item/completed", "params": params }));
    world.hear(json!({ "method": "turn/completed", "params": turn("completed") }));
    world.news();
}

fn may_start_in_another(world: &mut World) -> bool {
    let given = Gift {
        native_id: "another",
        ..gift("b")
    };
    world.talk.start(given, "now").is_some()
}

#[test]
fn what_comes_late_of_one_conversation_changes_nothing_in_another() {
    // Neither a turn of ours that Codex refuses, nor one whose file says that it was empty.
    let mut world = World::new();
    assert!(world.start("a"));
    in_another(&mut world);
    let mut answer = error(RUNS);
    answer["id"] = json!("meridian:a");
    world.hear(answer);
    assert_eq!(world.news(), [settled("a", Fate::NotArrived), waits()]);
    assert!(may_start_in_another(&mut world));

    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    in_another(&mut world);
    world.save_end("t1");
    assert_eq!(world.look(), [waits(), settled("a", Fate::NotArrived)]);
    assert!(may_start_in_another(&mut world));

    // Nor a prompt that Codex has yet to answer, or fails with.
    let mut world = World::new();
    let id = world.prompt("mine", Some("a"))["id"].take();
    in_another(&mut world);
    assert!(may_start_in_another(&mut world));
    let mut answer = error(BROKEN);
    answer["id"] = id;
    world.hear(answer);
    assert_eq!(world.news(), [takes_nothing(), waits()]);
    let sent = world.prompt_to("another", "next", None);
    assert_eq!(sent["params"]["threadId"], "another");
    // It still counts there.
    world.open(HERE, "idle", json!({}));
    assert_eq!(world.news(), [shown(HERE), takes_nothing()]);

    // Nor a "no" there.
    let mut world = World::new();
    world.begin("t1");
    let turn = json!({ "threadId": HERE, "turnId": "t1" });
    assert!(world.asks_person(7, APPROVALS[0], turn));
    in_another(&mut world);
    let no = json!({ "id": 7, "result": { "decision": "cancel" } });
    world.link.from_tui(&no.to_string(), &mut world.talk);
    assert!(may_start_in_another(&mut world));
}

/// Who joined the turn meanwhile nobody can tell, so its approvals are the person's from then on, and at once.
#[test]
fn after_a_new_connection_the_person_is_asked() {
    let mut world = World::new();
    assert!(world.start("a"));
    world.begin("t1");
    world.show("t1", "a");
    let of_ours = json!({ "threadId": HERE, "turnId": "t1" });
    assert!(!world.asks_person(1, APPROVALS[0], of_ours.clone()));
    world.reconnect("active");
    assert!(world.asks_person(2, APPROVALS[0], of_ours.clone()));
    let elsewhere = json!({ "threadId": "another", "turnId": "t7" });
    assert!(world.asks_person(3, APPROVALS[0], elsewhere));
    // It keeps the answer that it had.
    assert!(!world.asks_person(1, APPROVALS[0], of_ours));
}

/// Codex may have said that a turn runs before it said that it ended, and be heard the other way round.
#[test]
fn after_a_new_connection_reports_come_again_once_the_person_had_a_turn() {
    for status in ["idle", "active"] {
        let mut world = World::new();
        world.begin("t1");
        world.talk.disconnected();
        world.end("t1", "completed");
        world.reconnect(status);
        assert!(!world.start("a"), "nobody is back");
        world.prompt("mine", None);
        let id = json!(100 + world.ids);
        world.hear(json!({ "id": id, "result": { "turn": { "id": "t2" } } }));
        world.begin("t2");
        world.take_prompt("t2", "mine");
        assert!(!world.start("a"), "a turn runs");
        world.end("t2", "completed");
        assert_eq!(world.news(), [began(), wrote(), ended(true)]);
        assert!(world.start("a"), "{status}");
    }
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
    assert_eq!(world.news(), [waits()]);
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
    assert_eq!(world.look(), [waits(), settled("a", Fate::Unknown)]);

    // Codex took it for something else.
    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    world.begin("t1");
    world.end("t1", "completed");
    world.save_end("t1");
    let news = [waits(), settled("a", Fate::NotArrived)];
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
fn a_refused_turn_of_ours_didnt_arrive() {
    for runs in [true, false] {
        let mut world = World::new();
        assert!(world.start("a"));
        if runs {
            world.begin("t1");
        }
        world.news();
        let mut answer = error(RUNS);
        answer["id"] = json!("meridian:a");
        assert_eq!(world.hear(answer), Some(Instead::Nothing));
        let refused = settled("a", Fate::NotArrived);
        match runs {
            true => assert_eq!(world.news(), [refused]),
            // Nothing is known that would end, so it goes along with the person's next prompt.
            false => assert_eq!(world.news(), [refused, waits()]),
        }
    }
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
        [settled("a", Fate::NotArrived), takes_nothing()]
    );
    assert_eq!(world.hear(refused), None);

    // The turn that it should have joined is over. The TUI sends it again by itself.
    let mut world = World::new();
    let sent = world.prompt("mine", Some("a"));
    world.news();
    let mut refused = error("no active turn to steer");
    refused["id"] = sent["id"].clone();
    assert_eq!(world.hear(refused), None);
    assert_eq!(world.news(), [settled("a", Fate::NotArrived), waits()]);
}

#[test]
fn after_an_error_that_isnt_known_one_look_decides() {
    for is_there in [true, false] {
        let mut world = World::new();
        let id = world.prompt("mine", Some("a"))["id"].take();
        let next = world.prompt("next", None)["id"].take();
        world.save_end("t0");
        // Somebody looks before Codex has answered, and can't know of the error.
        let looks = world.talk.to_look(None);
        let seen: Vec<_> = looks.into_iter().map(Look::read).collect();
        let mut answer = error(BROKEN);
        answer["id"] = id;
        assert_eq!(world.hear(answer), None, "the prompt isn't sent again");
        assert!(world.news().contains(&takes_nothing()));
        for seen in seen {
            world.talk.looked(seen);
        }
        assert_eq!(world.news(), []);
        let fate = match is_there {
            true => Fate::Arrived,
            false => Fate::Unknown,
        };
        if is_there {
            world.save_offer("a");
        }
        assert_eq!(world.look(), [settled("a", fate)]);
        world.hear(json!({ "id": next, "result": { "turn": { "id": "t2" } } }));
        world.begin("t2");
        world.take_prompt("t2", "next");
        world.end("t2", "completed");
        assert!(!world.talk.waits_for_files() && !world.start("b"));
    }
}

#[test]
fn only_a_whole_file_after_the_servers_end_has_nothing_in_it() {
    let sent = || {
        let mut world = World::new();
        assert!(world.start("a"));
        world
    };
    let mut world = sent();
    std::fs::write(world.path(), "").unwrap();
    assert_eq!(world.last_look(), [settled("a", Fate::NotArrived)]);
    // Codex moves the file of a conversation that is archived.
    assert_eq!(sent().last_look(), [settled("a", Fate::Unknown)]);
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
    assert_eq!(world.news(), [shown(HERE), takes_nothing()]);
    assert!(!world.start("a"));
    let params = json!({ "threadId": HERE, "input": [{}], "clientUserMessageId": "mine" });
    let request = json!({ "id": 9, "method": "turn/start", "params": params }).to_string();
    let FromTui::Hold(prompt) = world.link.from_tui(&request, &mut world.talk) else {
        panic!("it isn't held")
    };
    assert_eq!(world.talk.let_go(prompt, Some(gift("a"))), request);
    assert_eq!(world.news(), [settled("a", Fate::NotArrived)]);
}
