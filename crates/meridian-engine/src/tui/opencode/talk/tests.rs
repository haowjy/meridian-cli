//! What OpenCode 2.6.7 puts into its stream of events, cut to what is read of it.

use super::super::{FromTui, from_tui};
use super::*;

const HERE: &str = "ses_here";
const THERE: &str = "ses_there";

struct World {
    talk: Talk,
    stream: u64,
}

impl World {
    /// The person has had a turn here, which has ended.
    fn new() -> Self {
        let mut talk = Talk::default();
        let stream = talk.connected();
        assert!(talk.show(HERE));
        let mut world = Self { talk, stream };
        assert_eq!(world.news(), [shown(HERE)]);
        world.prompt(HERE, "msg_first");
        assert_eq!(world.turn_of("msg_first"), [began(), wrote()]);
        assert_eq!(world.end("succeeded"), [ended(true)]);
        world
    }

    fn news(&mut self) -> Vec<News> {
        self.talk.news()
    }

    fn asks(&mut self, method: &str, path: &str, body: Value) -> bool {
        let FromTui::Use { native_id, asks } = from_tui(method, path) else {
            panic!("{method} {path} asks for nothing")
        };
        if let Asks::Prompt | Asks::Command = asks {
            self.talk.show(native_id);
        }
        self.talk.on_request(native_id, asks, &body)
    }

    fn prompt(&mut self, native_id: &str, id: &str) {
        let body = json!({ "id": id, "text": "hi", "delivery": "steer" });
        let path = format!("/api/session/{native_id}/prompt");
        assert!(self.asks("POST", &path, body));
    }

    fn post(&mut self, rest: &str) -> Vec<News> {
        self.asks("POST", &format!("/api/session/{HERE}/{rest}"), json!({}));
        self.news()
    }

    fn hear_on(&mut self, stream: u64, kind: &str, mut data: Value) -> Heard {
        if data["form"].is_null() && data["sessionID"].is_null() {
            data["sessionID"] = json!(HERE);
        }
        let event = json!({ "id": "evt_1", "type": kind, "data": data });
        self.talk.on_event(stream, &event.to_string())
    }

    fn hear(&mut self, kind: &str, data: Value) -> Heard {
        self.hear_on(self.stream, kind, data)
    }

    fn enqueue(&mut self, id: &str, kind: &str) {
        let data = json!({ "inboxID": id, "item": { "type": kind } });
        self.hear("session.inbox.enqueued", data);
    }

    fn deliver(&mut self, id: &str) -> Vec<News> {
        self.hear("session.inbox.delivered", json!({ "inboxID": id }));
        self.news()
    }

    fn begin(&mut self) {
        self.hear("session.execution.started", json!({}));
    }

    fn turn_of(&mut self, prompt: &str) -> Vec<News> {
        self.enqueue(prompt, "user");
        self.begin();
        self.deliver(prompt)
    }

    fn turn_of_ours(&mut self) {
        self.enqueue("msg_chat_c1.1", "synthetic");
        self.begin();
        assert_eq!(self.deliver("msg_chat_c1.1"), [began()]);
    }

    fn end(&mut self, how: &str) -> Vec<News> {
        self.hear(&format!("session.execution.{how}"), json!({}));
        self.news()
    }

    /// Whether the person is asked when the agent in this conversation wants something.
    fn is_asked(&mut self, native_id: &str) -> bool {
        self.is_asked_on(self.stream, native_id)
    }

    fn is_asked_on(&mut self, stream: u64, native_id: &str) -> bool {
        let data = json!({ "id": "per_1", "sessionID": native_id });
        self.hear_on(stream, "permission.asked", data) == Heard::Nothing
    }
}

fn shown(native_id: &str) -> News {
    let native_id = native_id.to_owned();
    News::Shown { native_id }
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

fn ended(is_by_itself: bool) -> News {
    News::Ended {
        native_id: HERE.to_owned(),
        is_by_itself,
        context_tokens: None,
    }
}

#[test]
fn a_prompt_from_before_an_esc_brings_nobody_back() {
    let mut world = World::new();
    world.prompt(HERE, "msg_1");
    assert_eq!(world.post("interrupt"), [waits()]);
    assert_eq!(world.turn_of("msg_1"), [began()]);
    assert_eq!(world.end("interrupted"), [ended(false)]);
    world.prompt(HERE, "msg_2");
    assert_eq!(world.turn_of("msg_2"), [began(), wrote()]);
}

#[test]
fn a_turn_that_ends_badly_after_the_next_prompt_was_sent_asks_for_one_more() {
    for how in ["interrupted", "failed"] {
        let mut world = World::new();
        world.begin();
        world.prompt(HERE, "msg_1");
        assert_eq!(world.end(how), [began(), ended(false)]);
        assert_eq!(world.turn_of("msg_1"), [began()]);
    }
}

#[test]
fn whoever_takes_something_back_or_says_no_is_waited_for() {
    let rejects = json!({ "decision": "reject" });
    let mut world = World::new();
    assert_eq!(world.post("revert/stage"), [waits()]);
    let form = format!("/api/session/{HERE}/form/frm_1");
    world.asks("DELETE", &form, Value::Null);
    assert_eq!(world.news(), [waits()]);
    let permission = |id: &str| format!("/api/session/{id}/permission/per_1/reply");
    world.asks("POST", &permission(HERE), rejects.clone());
    assert_eq!(world.news(), [waits()]);
    world.asks("POST", &permission(HERE), json!({ "decision": "once" }));
    // It ends only the subagent, and its result comes here by itself.
    world.asks("POST", &permission("ses_subagent"), rejects);
    assert_eq!(world.news(), []);
    assert_eq!(world.post("revert/commit"), []);
    assert_eq!(world.post("shell"), []);
}

#[test]
fn who_writes_elsewhere_and_comes_back_has_to_write_again() {
    let mut world = World::new();
    world.prompt(HERE, "msg_1");
    world.prompt(THERE, "msg_2");
    assert_eq!(world.news(), [shown(THERE)]);
    // Late, and of the one that they have left: it says what it is about.
    assert_eq!(world.turn_of("msg_1"), [began()]);
    assert_eq!(world.end("interrupted"), [ended(false)]);
    world.hear(
        "session.inbox.delivered",
        json!({ "sessionID": THERE, "inboxID": "msg_2" }),
    );
    let native_id = THERE.to_owned();
    assert_eq!(world.news(), [News::Wrote { native_id }]);
    world.prompt(HERE, "msg_3");
    assert_eq!(world.news(), [shown(HERE)]);
    assert_eq!(world.deliver("msg_3"), [wrote()]);
}

#[test]
fn deleting_another_conversation_or_looking_at_it_is_nothing() {
    for (method, rest) in [("DELETE", ""), ("POST", "/view")] {
        let path = format!("/api/session/{THERE}{rest}");
        assert_eq!(from_tui(method, &path), FromTui::Pass);
    }
}

#[test]
fn a_command_moves_the_chat_and_opens_nothing() {
    let mut world = World::new();
    let body = json!({ "command": "hi" });
    let path = format!("/api/session/{THERE}/command");
    assert!(!world.asks("POST", &path, body));
    assert_eq!(world.news(), [shown(THERE)]);
    // It is an item of the person's that OpenCode names itself.
    world.enqueue("msg_command", "user");
    assert_eq!(world.deliver("msg_command"), []);
}

#[test]
fn only_a_plain_prompt_takes_something_along() {
    let mut world = World::new();
    let path = format!("/api/session/{HERE}/prompt");
    assert!(!world.asks("POST", &path, json!({ "id": "msg_1", "delivery": "queue" })));
    assert!(world.asks("POST", &path, json!({ "id": "msg_2" })));
}

#[test]
fn a_gap_counts_as_a_boundary() {
    let mut world = World::new();
    world.prompt(HERE, "msg_1");
    world.talk.disconnected(world.stream);
    assert_eq!(world.news(), [waits()]);
    world.stream = world.talk.connected();
    assert_eq!(world.turn_of("msg_1"), [began()]);
    world.prompt(HERE, "msg_2");
    assert_eq!(world.deliver("msg_2"), [wrote()]);
}

#[test]
fn of_two_streams_the_chat_hears_the_older() {
    let mut world = World::new();
    let first = world.stream;
    let second = world.talk.connected();
    world.stream = second;
    world.begin();
    assert_eq!(world.end("succeeded"), []);
    world.talk.disconnected(second);
    assert_eq!(world.news(), []);
    world.stream = world.talk.connected();
    world.talk.disconnected(first);
    assert_eq!(world.news(), [waits()]);
    world.prompt(HERE, "msg_1");
    assert_eq!(world.turn_of("msg_1"), [began(), wrote()]);
}

#[test]
fn after_a_post_without_an_answer_no_prompt_opens_the_chat() {
    let mut world = World::new();
    world.talk.lost_one();
    assert_eq!(world.news(), [waits()]);
    world.prompt(HERE, "msg_1");
    assert_eq!(world.turn_of("msg_1"), [began()]);
}

#[test]
fn what_takes_nothing_does_so_again_when_the_person_comes_back() {
    let mut world = World::new();
    world.talk.takes_nothing(HERE);
    let native_id = HERE.to_owned();
    let nothing = || News::TakesNothing {
        native_id: native_id.clone(),
    };
    assert_eq!(world.news(), [nothing()]);
    world.talk.show(THERE);
    world.talk.show(HERE);
    assert_eq!(world.news(), [shown(THERE), shown(HERE), nothing()]);
}

#[test]
fn who_is_asked_in_which_turn() {
    // Ours, and a subagent's result joins it.
    let mut world = World::new();
    world.turn_of_ours();
    assert!(!world.is_asked(HERE));
    world.enqueue("msg_result", "synthetic");
    world.deliver("msg_result");
    assert!(!world.is_asked(HERE));
    // A subagent of it has a turn of its own, whose task is like a prompt.
    let sub =
        |id: &str| json!({ "sessionID": "ses_sub", "inboxID": id, "item": { "type": "user" } });
    world.hear("session.inbox.enqueued", sub("msg_task"));
    world.hear("session.execution.started", sub(""));
    world.hear("session.inbox.delivered", sub("msg_task"));
    assert!(world.is_asked("ses_sub"));
    // The person joins it.
    world.prompt(HERE, "msg_1");
    world.enqueue("msg_1", "user");
    assert!(!world.is_asked(HERE));
    world.deliver("msg_1");
    assert!(world.is_asked(HERE));
    world.end("succeeded");
    assert!(world.is_asked(HERE));

    // A subagent's result has begun one, and ours joins it.
    let mut world = World::new();
    world.enqueue("msg_result", "synthetic");
    world.begin();
    world.deliver("msg_result");
    world.enqueue("msg_chat_c1.1", "synthetic");
    world.deliver("msg_chat_c1.1");
    assert!(world.is_asked(HERE));
}

#[test]
fn on_a_stream_that_began_in_the_middle_the_person_is_asked() {
    let mut world = World::new();
    world.enqueue("msg_chat_c1.1", "synthetic");
    world.begin();
    let second = world.talk.connected();
    let data = json!({ "inboxID": "msg_chat_c1.1" });
    world.hear("session.inbox.delivered", data.clone());
    world.hear_on(second, "session.inbox.delivered", data);
    assert!(!world.is_asked(HERE));
    assert!(world.is_asked_on(second, HERE));
}

#[test]
fn what_is_declined_says_who_it_was() {
    let mut world = World::new();
    world.turn_of_ours();
    let data = json!({ "id": "per_1" });
    let Heard::Decline(it) = world.hear("permission.asked", data) else {
        panic!("the person is asked")
    };
    let path = format!("/api/session/{HERE}/permission/per_1/reply");
    assert_eq!((it.method.as_str(), it.path), ("POST", path));
    let body = json!({ "decision": "reject", "message": NOBODY_IS_THERE });
    assert_eq!(it.body, Some(body));
    let form = json!({ "form": { "id": "frm_1", "sessionID": HERE } });
    let Heard::Decline(it) = world.hear("form.created", form) else {
        panic!("the person is asked")
    };
    let message = encoded(NOBODY_IS_THERE);
    let path = format!("/api/session/{HERE}/form/frm_1?message={message}");
    assert_eq!((it.method.as_str(), it.path), ("DELETE", path));
}

#[test]
fn an_end_says_how_full_the_context_is() {
    let mut world = World::new();
    let tokens =
        json!({ "input": 10, "output": 2, "reasoning": 1, "cache": { "read": 100, "write": 7 } });
    world.hear("session.step.ended", json!({ "tokens": tokens }));
    world.begin();
    let end = News::Ended {
        native_id: HERE.to_owned(),
        is_by_itself: true,
        context_tokens: Some(120),
    };
    assert_eq!(world.end("succeeded"), [began(), end]);
}

#[test]
fn what_runs_is_said_once_and_asked_for_after_a_gap() {
    let active = |native_id: &str, active| HarnessEvent::ConversationActive {
        native_id: native_id.to_owned(),
        active,
    };
    let mut world = World::new();
    let started = "session.execution.started";
    assert_eq!(
        world.hear(started, json!({})),
        Heard::Active(active(HERE, true))
    );
    world.talk.disconnected(world.stream);
    world.stream = world.talk.connected();
    let now = json!({ THERE: { "type": "running" } });
    let changed = world.talk.on_active(world.stream, &now);
    assert_eq!(changed, [active(HERE, false), active(THERE, true)]);
    assert_eq!(world.talk.on_active(world.stream, &now), []);
}
