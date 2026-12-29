//! What a TUI and `codex app-server` 0.180 say to each other, cut to what is read of it.

use super::*;
use crate::tui::codex::{Conversations, Telling, TuiLink};
use std::fs::OpenOptions;
use std::io::Write;

const HERE: &str = "thread";
/// As the rules have it for a refusal, and an error that isn't among them.
const RUNS: &str = "failed to submit turn input: EmptyInput";
const BROKEN: &str = "failed to submit turn input: the disk is full";

struct World {
    link: TuiLink,
    all: Conversations,
    talk: Talk,
    ids: u64,
    directory: tempfile::TempDir,
}

impl World {
    /// The person had a turn, which has ended.
    fn new() -> Self {
        let mut world = Self {
            link: TuiLink::default(),
            all: Conversations::default(),
            talk: Talk::default(),
            ids: 0,
            directory: tempfile::tempdir().unwrap(),
        };
        world.open(json!({}));
        assert_eq!(world.news(), [shown()]);
        let id = world.prompt("first", None)["id"].take();
        world.hear(json!({ "id": id, "result": { "turn": { "id": "t0" } } }));
        world.begin("t0");
        world.take_prompt("t0", "first");
        world.end("t0", "completed");
        let news = [News::Began, News::Wrote, ended(true), News::Look];
        assert_eq!(world.news(), news);
        world
    }

    fn open(&mut self, config: Value) {
        let request = json!({ "id": 1, "method": "thread/resume", "params": { "threadId": HERE } });
        let FromTui::Open(opening) = self.link.from_tui(&request.to_string(), &mut self.talk)
        else {
            panic!("it opens nothing")
        };
        self.link.open(opening, Telling::default());
        let answer = self.hear(json!({ "id": 1, "result": { "config": config } }));
        assert_eq!(answer, Some(Instead::ToServer(request.to_string())));
        let path = self.path();
        let thread = json!({ "id": HERE, "path": path, "status": { "type": "idle" } });
        assert_eq!(
            self.hear(json!({ "id": 1, "result": { "thread": thread } })),
            None
        );
    }

    fn path(&self) -> PathBuf {
        self.directory.path().join("rollout.jsonl")
    }

    fn news(&mut self) -> Vec<News> {
        self.talk.news()
    }

    fn hear(&mut self, message: Value) -> Option<Instead> {
        let (all, talk) = (&mut self.all, &mut self.talk);
        self.link
            .from_server(&message.to_string(), all, talk, 0)
            .instead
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
        let output = format!("<heartbeat>\n{}\n</heartbeat>", offer::automation(offer));
        let item = json!({ "type": "functionCallOutput", "output": output });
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
    fn look(&mut self, has_server_ended: bool) -> Vec<News> {
        self.news();
        for mut watch in self.talk.to_look() {
            watch.look().unwrap();
            self.talk.looked(watch, has_server_ended);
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

fn shown() -> News {
    News::Shown {
        native_id: HERE.to_owned(),
    }
}

fn ended(is_by_itself: bool) -> News {
    News::Ended {
        native_id: HERE.to_owned(),
        is_by_itself,
        context_tokens: None,
    }
}

fn settled(offer: &str, arrived: Option<bool>) -> News {
    News::Settled {
        offer: offer.to_owned(),
        arrived,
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
    let is_stop = [None].into_iter().chain(APPROVALS.map(Some));
    for approval in is_stop {
        let mut world = World::new();
        world.prompt("one", None);
        world.begin("t1");
        world.take_prompt("t1", "one");
        world.prompt("early", None);
        world.news();
        match approval {
            None => {
                let params = json!({ "threadId": HERE, "turnId": "t1" });
                let stop = json!({ "id": 7, "method": "turn/interrupt", "params": params });
                world.link.from_tui(&stop.to_string(), &mut world.talk);
            }
            Some(method) => {
                assert!(world.asks_person(7, method, json!({ "threadId": HERE, "turnId": "t1" })));
                let no = json!({ "id": 7, "result": no(method) });
                world.link.from_tui(&no.to_string(), &mut world.talk);
            }
        }
        // Codex ends such a turn like any other at times.
        world.end("t1", "completed");
        assert_eq!(world.news(), [ended(false), News::Look]);
        // The TUI sends it again by itself.
        world.prompt("early", None);
        world.begin("t2");
        world.take_prompt("t2", "early");
        world.end("t2", "completed");
        let news = [News::Began, ended(false), News::Look];
        assert_eq!(world.news(), news, "{approval:?}");
        assert!(!world.start("a"));

        world.prompt("late", None);
        world.begin("t3");
        world.take_prompt("t3", "late");
        world.end("t3", "completed");
        let news = [News::Began, News::Wrote, ended(true), News::Look];
        assert_eq!(world.news(), news);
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
    assert_eq!(world.news(), [News::Waits]);
    assert!(world.start("a"));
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
    assert_eq!(world.look(false), []);
    world.end("t1", "completed");
    // The file can't be written, and Codex makes up for that later.
    assert_eq!(world.look(false), []);
    world.save_offer("a");
    world.save_end("t1");
    assert_eq!(world.look(false), [settled("a", Some(true))]);

    // No answer says what turn it was.
    let mut world = World::new();
    assert!(world.start("a"));
    world.begin("t1");
    world.show("t1", "a");
    world.save_offer("a");
    assert_eq!(world.look(false), [settled("a", Some(true))]);

    // Codex has shown it, and the model may have read it.
    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    world.begin("t1");
    world.show("t1", "a");
    world.end("t1", "completed");
    world.save_end("t1");
    assert_eq!(world.look(false), [News::StartsNoTurn, settled("a", None)]);

    // Codex took it for something else.
    let mut world = World::new();
    assert!(world.start("a"));
    world.answer("a", "t1");
    world.begin("t1");
    world.end("t1", "completed");
    world.save_end("t1");
    let news = [News::StartsNoTurn, settled("a", Some(false))];
    assert_eq!(world.look(false), news);
}

#[test]
fn what_codex_never_answered_stays_open_until_the_server_ends() {
    for (is_shown, arrived) in [(false, Some(false)), (true, None)] {
        let mut world = World::new();
        assert!(world.start("a"));
        world.talk.disconnected();
        world.open(json!({}));
        if is_shown {
            world.show("t1", "a");
        }
        world.prompt("mine", None);
        world.begin("t2");
        world.take_prompt("t2", "mine");
        world.end("t2", "completed");
        world.save_end("t2");
        assert_eq!(world.look(false), []);
        assert_eq!(world.look(true), [settled("a", arrived)]);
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
        assert_eq!(world.news(), [settled("a", Some(false))]);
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
        [settled("a", Some(false)), News::TakesNothing]
    );
    assert_eq!(world.hear(refused), None);

    // The turn that it should have joined is over. The TUI sends it again by itself.
    let mut world = World::new();
    let sent = world.prompt("mine", Some("a"));
    world.news();
    let mut refused = error("no active turn to steer");
    refused["id"] = sent["id"].clone();
    assert_eq!(world.hear(refused), None);
    assert_eq!(world.news(), [settled("a", Some(false)), News::Waits]);
}

#[test]
fn an_error_that_isnt_known_says_only_that_codex_is_done_with_the_prompt() {
    let fails = |world: &mut World| {
        let mut answer = error(BROKEN);
        answer["id"] = world.prompt("mine", Some("a"))["id"].take();
        assert_eq!(world.hear(answer), None, "the prompt isn't sent again");
        assert!(world.news().contains(&News::TakesNothing));
    };
    let mut world = World::new();
    fails(&mut world);
    assert_eq!(world.look(false), [settled("a", Some(false))]);

    // It may belong to a turn that runs.
    let mut world = World::new();
    world.begin("t1");
    fails(&mut world);
    assert_eq!(world.look(false), []);
    world.save_offer("a");
    assert_eq!(world.look(false), [settled("a", Some(true))]);

    let mut world = World::new();
    world.begin("t1");
    fails(&mut world);
    world.save_end("t1");
    assert_eq!(world.look(false), [settled("a", Some(false))]);
}

#[test]
fn a_prompt_that_codex_drops_takes_the_rest_with_it() {
    let mut world = World::new();
    world.begin("t1");
    let id = world.prompt("mine", Some("a"))["id"].take();
    world.hear(json!({ "id": id, "result": { "turnId": "t1" } }));
    assert_eq!(world.look(false), []);
    world.save(json!({ "type": "turn_aborted", "turn_id": "t1" }));
    assert_eq!(world.look(false), [settled("a", Some(false))]);
}

#[test]
fn a_chat_whose_limit_is_too_low_is_given_nothing() {
    let mut world = World::new();
    world.open(json!({ "tool_output_token_limit": 50 }));
    assert_eq!(world.news(), [News::TakesNothing, shown()]);
    assert!(!world.start("a"));
    let params = json!({ "threadId": HERE, "input": [{}], "clientUserMessageId": "mine" });
    let request = json!({ "id": 9, "method": "turn/start", "params": params }).to_string();
    let FromTui::Hold(prompt) = world.link.from_tui(&request, &mut world.talk) else {
        panic!("it isn't held")
    };
    assert_eq!(world.talk.let_go(prompt, Some(gift("a"))), request);
    assert_eq!(world.news(), [settled("a", Some(false))]);
}
