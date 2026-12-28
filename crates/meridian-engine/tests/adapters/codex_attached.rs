//! Codex's thread that a person has open too, over the engine's second connection to the TUI's server.

use crate::replay::*;
use meridian_engine::adapter::{HarnessKind, StreamState, attach_to_tui};
use meridian_engine::core::Input;
use meridian_engine::events::HarnessEvent as Event;
use serde_json::{Value, json};

fn connected() -> Value {
    serde_json::from_str(&StreamState::Open.line(None)).unwrap()
}

fn lost() -> Value {
    serde_json::from_str(&StreamState::Lost.line(Some("gone".into()))).unwrap()
}

fn attached(thread: &str, recording: &str) -> Run {
    Run::with(
        attach_to_tui(HarnessKind::Codex, thread).unwrap(),
        recording,
    )
}

/// How the thread stands, newest turn first.
fn stands(turns: Value) -> Value {
    let page = json!({ "data": turns, "nextCursor": null });
    json!({ "id": "engine:thread", "result": { "thread": { "id": "th" }, "initialTurnsPage": page } })
}

fn turn(id: &str, status: &str, items: Value) -> Value {
    let ended = (status != "inProgress").then_some(5);
    json!({ "id": id, "status": status, "completedAt": ended, "items": items })
}

fn user(client_id: &str) -> Value {
    json!({ "type": "userMessage", "id": format!("item-{client_id}"), "clientId": client_id, "completedAtMs": 1 })
}

fn says(id: &str, text: &str, ended: bool) -> Value {
    let ended = ended.then_some(1);
    json!({ "type": "agentMessage", "id": id, "text": text, "completedAtMs": ended })
}

fn runs(id: &str, status: &str) -> Value {
    let ended = (status != "inProgress").then_some(1);
    json!({ "type": "commandExecution", "id": id, "status": status, "completedAtMs": ended })
}

fn began(turn: &str) -> Value {
    json!({ "method": "turn/started", "params": { "threadId": "th", "turn": { "id": turn } } })
}

fn item(turn: &str, item: Value) -> Value {
    let params = json!({ "threadId": "th", "turnId": turn, "item": item });
    json!({ "method": "item/completed", "params": params })
}

fn piece(turn: &str, id: &str, text: &str) -> Value {
    let params = json!({ "threadId": "th", "turnId": turn, "itemId": id, "delta": text });
    json!({ "method": "item/agentMessage/delta", "params": params })
}

fn ended(turn_id: &str, status: &str) -> Value {
    let turn = turn(turn_id, status, json!([]));
    json!({ "method": "turn/completed", "params": { "threadId": "th", "turn": turn } })
}

fn accepted(message: &str, turn: &str) -> Value {
    json!({ "id": message, "result": { "turn": { "id": turn }, "turnId": turn } })
}

fn asks(rpc_id: u64, turn: &str) -> Value {
    let params = json!({ "threadId": "th", "turnId": turn, "itemId": "tool" });
    json!({ "id": rpc_id, "method": "item/commandExecution/requestApproval", "params": params })
}

fn settled() -> Value {
    json!({ "id": "engine:settled", "result": {} })
}

/// Connect, and get to where the thread's turns are asked for.
fn open(run: &mut Run) {
    run.feed(connected());
    run.feed(json!({ "id": "engine:initialize", "result": {} }));
}

/// Attached to `th`, in which nothing runs.
fn idle() -> Run {
    let mut run = attached("th", "");
    open(&mut run);
    run.feed(stands(json!([turn(
        "old",
        "completed",
        json!([user("x"), says("m", "old", true)])
    )])));
    run.feed(settled());
    run.expect(&["bound"]);
    run.written();
    run
}

/// The same, with the message `a` begun as the turn `t` and a piece of its text here.
fn running() -> Run {
    let mut run = idle();
    run.input(message("a", false));
    run.feed(accepted("a", "t"));
    run.feed(began("t"));
    run.feed(item("t", user("a")));
    run.feed(piece("t", "m1", "one "));
    run.expect(&["sending a", "started a"]);
    run.written();
    run
}

fn reconnect(run: &mut Run, turns: Value) {
    run.feed(lost());
    open(run);
    run.feed(stands(turns));
}

fn methods(run: &mut Run) -> Vec<String> {
    let written = run.written();
    let methods = written
        .iter()
        .map(|it| it["method"].as_str().unwrap_or("answer").to_owned());
    methods.collect()
}

#[test]
fn attached_sends_no_setting_and_opens_nothing_else() {
    let mut run = attached("th", "");
    assert_eq!(methods(&mut run), [""; 0]);
    open(&mut run);
    let subscribe = run.written().pop().unwrap();
    let page = json!({ "limit": 10, "sortDirection": "desc", "itemsView": "full" });
    let params = json!({ "threadId": "th", "excludeTurns": true, "initialTurnsPage": page });
    assert_eq!(
        (&subscribe["method"], &subscribe["params"]),
        (&json!("thread/resume"), &params)
    );

    let mut run = idle();
    run.input(message("a", false));
    let start = run.written().remove(0);
    let input = json!([{ "type": "text", "text": "text of a" }]);
    let params = json!({ "threadId": "th", "clientUserMessageId": "a", "input": input });
    assert_eq!(
        (&start["method"], &start["params"]),
        (&json!("turn/start"), &params)
    );
}

#[test]
fn attached_leaves_the_tuis_own_requests_alone() {
    let mut run = running();
    run.feed(json!({ "id": 3, "method": "item/tool/call", "params": { "threadId": "th" } }));
    run.expect(&[]);
    run.feed(json!({ "id": 4, "method": "brand/new", "params": { "threadId": "th" } }));
    run.expect(&["reported brand/new"]);
    assert_eq!(methods(&mut run), [""; 0]);
}

#[test]
fn attached_counts_a_message_only_by_its_own_item() {
    // The reply names the turn that the person began at the same moment.
    let mut run = idle();
    run.input(message("a", false));
    run.feed(began("theirs"));
    run.feed(accepted("a", "theirs"));
    run.expect(&["sending a"]);
    run.feed(item("theirs", user("x")));
    run.expect(&["started "]);
    run.feed(item("theirs", says("m1", "for them", true)));
    run.feed(item("theirs", user("a")));
    run.feed(ended("theirs", "completed"));
    run.expect(&["joined a", "completed for them"]);

    // Accepted into an execution that ends without it.
    let mut run = idle();
    run.feed(began("theirs"));
    run.input(message("a", true));
    run.feed(accepted("a", "theirs"));
    run.feed(ended("theirs", "interrupted"));
    run.expect(&["started ", "sending a", "unknown a", "cancelled by itself"]);

    // Its own turn, which is over before anything came of it.
    let mut run = idle();
    run.input(message("a", false));
    run.feed(accepted("a", "t"));
    run.feed(began("t"));
    run.feed(ended("t", "failed"));
    run.expect(&["sending a", "started ", "unknown a", "error other"]);

    // Codex takes none while it reviews. The person's execution is over before this one is sent again.
    let mut run = idle();
    run.input(message("a", false));
    run.feed(began("review"));
    run.feed(json!({ "id": "a", "error": { "code": -32600, "message": "takes no message" } }));
    run.expect(&["sending a", "started ", "refused a"]);
    run.written();
    run.feed(ended("review", "completed"));
    run.expect(&["completed ", "sending a"]);
    assert_eq!(methods(&mut run), ["turn/start"]);
}

#[test]
fn attached_message_that_may_not_join_waits_for_the_person() {
    let mut run = idle();
    run.feed(began("theirs"));
    run.input(message("a", false));
    run.expect(&["started "]);
    assert_eq!(methods(&mut run), [""; 0]);
    run.feed(ended("theirs", "completed"));
    run.expect(&["completed ", "sending a"]);
    assert_eq!(methods(&mut run), ["turn/start"]);
}

#[test]
fn attached_never_interrupts_what_a_person_began() {
    let mut run = idle();
    run.feed(began("theirs"));
    run.input(message("a", true));
    run.feed(item("theirs", user("a")));
    run.written();
    run.input(interrupt(Some("a")));
    run.input(interrupt(None));
    run.expect(&["started ", "sending a", "joined a"]);
    assert_eq!(methods(&mut run), [""; 0]);
    // What may join is still sent, and what waits can still be withdrawn.
    run.input(message("waits", false));
    run.input(interrupt(Some("waits")));
    run.input(message("b", true));
    run.expect(&["withdrawn waits", "sending b"]);
    assert_eq!(methods(&mut run), ["turn/steer"]);
    // Also where it was being sent when the interrupt came.
    run.input(interrupt(Some("b")));
    run.feed(item("theirs", user("b")));
    run.input(message("c", true));
    run.expect(&["joined b", "sending c"]);
    assert_eq!(methods(&mut run), ["turn/steer"]);

    // Theirs too once one of theirs joins, but ours by its beginning. A lost connection may have taken the
    // request along.
    let mut run = running();
    run.feed(item("t", user("x")));
    run.input(interrupt(Some("a")));
    assert_eq!(methods(&mut run), ["turn/interrupt"]);
    reconnect(
        &mut run,
        json!([turn("t", "inProgress", json!([user("a")]))]),
    );
    run.written();
    run.feed(settled());
    assert_eq!(methods(&mut run), ["turn/interrupt"]);
    run.feed(ended("t", "interrupted"));
    run.expect(&["cancelled the-interrupt"]);
}

#[test]
fn attached_interrupt_never_reaches_a_later_turn() {
    let mut run = idle();
    run.input(message("a", false));
    run.input(interrupt(Some("a")));
    let old = || turn("old", "completed", json!([]));
    let ours = turn("ours", "completed", json!([user("a")]));
    let theirs = turn("theirs", "inProgress", json!([user("x")]));
    reconnect(&mut run, json!([theirs, ours, old()]));
    run.feed(settled());
    run.expect(&["sending a", "started a", "completed ", "started "]);
    assert!(!methods(&mut run).contains(&"turn/interrupt".to_owned()));

    // Where ours still runs, it does.
    let mut run = idle();
    run.input(message("a", false));
    run.input(interrupt(Some("a")));
    let ours = turn("ours", "inProgress", json!([user("a")]));
    reconnect(&mut run, json!([ours, old()]));
    run.feed(settled());
    let written = run.written();
    let interrupts = written.iter().filter(|it| it["method"] == "turn/interrupt");
    assert_eq!(
        interrupts
            .map(|it| &it["params"]["turnId"])
            .collect::<Vec<_>>(),
        ["ours"]
    );
}

#[test]
fn attached_leaves_a_request_in_the_persons_turn_to_them() {
    let resolved = |id: u64| {
        let params = json!({ "threadId": "th", "requestId": id });
        json!({ "method": "serverRequest/resolved", "params": params })
    };
    let mut run = idle();
    run.feed(began("theirs"));
    run.feed(asks(33, "theirs"));
    // Also once a message of ours has joined it, and after a lost connection.
    run.input(message("a", true));
    run.feed(item("theirs", user("a")));
    run.feed(asks(34, "theirs"));
    let now = json!([turn("theirs", "inProgress", json!([user("x"), user("a")]))]);
    reconnect(&mut run, now);
    run.feed(asks(34, "theirs"));
    run.feed(settled());
    assert!(run.engine.core.permissions.is_empty());
    run.feed(resolved(34));
    run.feed(ended("theirs", "completed"));
    run.expect(&["started ", "sending a", "joined a", "completed "]);

    // In ours, one of another turn or thread isn't ours.
    let mut run = running();
    run.feed(asks(35, "theirs"));
    let mut elsewhere = asks(36, "t");
    elsewhere["params"]["threadId"] = json!("another");
    run.feed(elsewhere);
    run.expect(&[]);
    assert_eq!(methods(&mut run), [""; 0]);
}

#[test]
fn attached_approval_claims_no_decision_that_may_be_the_persons() {
    let mut run = running();
    run.feed(asks(0, "t"));
    let resolved = json!({ "threadId": "th", "requestId": 0 });
    run.feed(json!({ "method": "serverRequest/resolved", "params": resolved }));
    run.feed(asks(1, "t"));
    run.answer(true);
    let [open, gone] = ["asks commandExecution", "closed withdrawn"];
    run.expect(&[open, gone, open, "closed answered"]);
    assert_eq!(run.written()[0]["result"], json!({ "decision": "accept" }));
}

#[test]
fn attached_approvals_after_a_lost_connection_are_those_still_open() {
    let now = || {
        json!([turn(
            "t",
            "inProgress",
            json!([user("a"), runs("tool", "inProgress")])
        )])
    };
    let mut run = running();
    run.feed(asks(0, "t"));
    run.feed(asks(1, "t"));
    let asked = "asks commandExecution";
    run.expect(&[asked, asked]);
    reconnect(&mut run, now());
    run.feed(asks(1, "t"));
    run.expect(&[]);
    run.feed(settled());
    run.expect(&["closed withdrawn"]);
    run.answer(false);
    assert_eq!(run.written().pop().unwrap()["id"], 1);
    run.expect(&["closed answered"]);
    // The answer went with the connection.
    reconnect(&mut run, now());
    run.feed(asks(1, "t"));
    run.expect(&[asked]);

    // One given while there is no connection waits, and goes out if it is still asked for.
    for still in [true, false] {
        run.feed(lost());
        run.written();
        run.answer(true);
        run.expect(&[]);
        open(&mut run);
        run.feed(stands(now()));
        if still {
            run.feed(asks(1, "t"));
        }
        run.written();
        run.feed(settled());
        let closed = if still { "answered" } else { "withdrawn" };
        run.expect(&[&format!("closed {closed}")]);
        assert_eq!(run.written().len(), usize::from(still));
        run.feed(asks(1, "t"));
        run.expect(&[asked]);
    }
}

#[test]
fn attached_goes_on_where_the_connection_was_lost() {
    let mut run = running();
    let items = json!([user("a"), says("m1", "one two ", false)]);
    reconnect(
        &mut run,
        json!([
            turn("t", "inProgress", items),
            turn("old", "completed", json!([]))
        ]),
    );
    run.feed(settled());
    run.feed(piece("t", "m1", "three"));
    run.feed(item("t", says("m1", "one two three", true)));
    run.feed(item("t", runs("tool", "completed")));

    // Lost once more, over the end and a turn of the person's.
    let first = json!([
        user("a"),
        says("m1", "one two three", true),
        runs("tool", "completed"),
        says("m2", "end", true)
    ]);
    let theirs = json!([user("x"), says("m3", "theirs", true)]);
    let running = json!([user("y"), runs("tool-2", "inProgress")]);
    reconnect(
        &mut run,
        json!([
            turn("u2", "inProgress", running),
            turn("u", "completed", theirs),
            turn("t", "completed", first),
            turn(
                "old",
                "completed",
                json!([user("x"), says("m", "old", true)])
            ),
        ]),
    );
    assert_eq!(streamed(&run.events), "two threeendtheirs");
    let tools: Vec<_> = run
        .events
        .iter()
        .filter(|it| matches!(it, Event::ToolStart { .. }))
        .collect();
    assert_eq!(tools.len(), 2);
    let ends = run.events.iter();
    let ends = ends.filter(|it| matches!(it, Event::ToolEnd { .. }));
    assert_eq!(ends.count(), 1);
    run.expect(&["completed end", "started ", "completed theirs", "started "]);
    run.feed(settled());

    // Nothing happened meanwhile.
    let u2 = json!([user("y"), runs("tool-2", "inProgress")]);
    reconnect(
        &mut run,
        json!([
            turn("u2", "inProgress", u2),
            turn("u", "completed", json!([]))
        ]),
    );
    run.expect(&[]);
}

#[test]
fn attached_reads_back_to_the_last_turn_told() {
    let whole = |id: &str| {
        let answer = says(&format!("m-{id}"), id, true);
        turn(id, "completed", json!([user("x"), answer]))
    };
    let page = |turns: Value, next: Value| json!({ "id": "engine:history", "result": { "data": turns, "nextCursor": next } });
    let more = |run: &mut Run, turns: Value| {
        run.feed(lost());
        open(run);
        let mut now = stands(turns);
        now["result"]["initialTurnsPage"]["nextCursor"] = json!("page-2");
        run.feed(now);
        run.written().pop().unwrap()
    };
    let mut run = idle();
    let asked = more(&mut run, json!([whole("new-4")]));
    let params = json!({ "threadId": "th", "cursor": "page-2", "limit": 100,
        "sortDirection": "desc", "itemsView": "full" });
    assert_eq!(
        (&asked["method"], &asked["params"]),
        (&json!("thread/turns/list"), &params)
    );
    // What happens meanwhile comes after all that.
    run.feed(began("new-5"));
    run.feed(piece("new-5", "m", "fi"));
    run.feed(page(
        json!([whole("new-3"), whole("new-2")]),
        json!("page-3"),
    ));
    assert_eq!(run.written()[0]["params"]["cursor"], "page-3");
    run.feed(piece("new-5", "m", "ve"));
    run.expect(&[]);
    run.feed(page(
        json!([whole("new-1"), whole("old"), whole("older")]),
        json!("page-4"),
    ));
    assert_eq!(streamed(&run.events), "new-1new-2new-3new-4five");
    let one = |id: &str| ["started ".to_owned(), format!("completed {id}")];
    let mut told = ["new-1", "new-2", "new-3", "new-4"].map(one).concat();
    told.push("started ".into());
    assert_eq!(briefs(&run.events), told);
    run.feed(settled());
    run.feed(ended("new-5", "completed"));
    run.events.clear();

    // The person took turns back, so the last one told isn't there. What is there was told, or nobody knows.
    reconnect(&mut run, json!([whole("old")]));
    run.expect(&["reported missing turns"]);
    // The same where Codex lost the place meanwhile.
    more(&mut run, json!([whole("another")]));
    let error = json!({ "code": -32600, "message": "invalid cursor" });
    run.feed(json!({ "id": "engine:history", "error": error }));
    run.expect(&["reported missing turns"]);
    assert_eq!(methods(&mut run), ["thread/read"]);
}

/// Nothing was there at first, or only what ran. That is known, and so all that came after is new.
#[test]
fn attached_tells_what_followed_an_empty_history() {
    let whole = |id: &str, by: &str| {
        let answer = says(&format!("m-{id}"), id, true);
        turn(id, "completed", json!([user(by), answer]))
    };
    let mut run = attached("th", "");
    open(&mut run);
    run.feed(stands(json!([])));
    run.feed(settled());
    run.input(message("a", false));
    reconnect(&mut run, json!([whole("t", "a")]));
    run.feed(settled());
    run.expect(&["bound", "sending a", "started a", "completed t"]);

    let mut run = attached("th", "");
    open(&mut run);
    run.feed(stands(json!([turn("t", "inProgress", json!([user("x")]))])));
    run.feed(settled());
    reconnect(&mut run, json!([whole("u", "x"), whole("t", "x")]));
    run.expect(&[
        "bound",
        "started ",
        "completed t",
        "started ",
        "completed u",
    ]);

    // More than a page of it.
    let mut run = attached("th", "");
    open(&mut run);
    run.feed(stands(json!([])));
    run.feed(lost());
    open(&mut run);
    let mut now = stands(json!([whole("2", "x")]));
    now["result"]["initialTurnsPage"]["nextCursor"] = json!("page-2");
    run.feed(now);
    let rest = json!({ "data": [whole("1", "x")], "nextCursor": null });
    run.feed(json!({ "id": "engine:history", "result": rest }));
    run.expect(&[
        "bound",
        "started ",
        "completed 1",
        "started ",
        "completed 2",
    ]);

    // One that reads as over while it begins is told once it is.
    let mut run = attached("th", "");
    open(&mut run);
    let mut begins = turn("t", "interrupted", json!([]));
    begins["completedAt"] = json!(null);
    run.feed(stands(json!([begins])));
    run.feed(settled());
    run.feed(began("t"));
    run.input(message("a", true));
    run.feed(accepted("a", "t"));
    run.expect(&["bound", "started ", "sending a"]);
    run.feed(item("t", user("a")));
    run.expect(&["joined a"]);
}

#[test]
fn attached_message_lost_with_the_connection_is_never_sent_twice() {
    // In the history at once.
    let mut run = idle();
    run.input(message("a", false));
    let old = || turn("old", "completed", json!([]));
    reconnect(
        &mut run,
        json!([turn("t", "inProgress", json!([user("a")])), old()]),
    );
    run.feed(settled());
    run.expect(&["sending a", "started a"]);

    // Its turn has begun, and it isn't there yet.
    let mut run = idle();
    run.input(message("a", false));
    let mut begins = turn("t", "interrupted", json!([]));
    begins["completedAt"] = json!(null);
    reconnect(&mut run, json!([begins, old()]));
    run.feed(settled());
    run.expect(&["sending a"]);
    run.feed(began("t"));
    run.feed(item("t", user("a")));
    run.expect(&["started a"]);

    // Absent, and nothing runs that could still take it.
    let mut run = idle();
    run.input(message("a", false));
    run.input(message("b", false));
    run.written();
    reconnect(&mut run, json!([turn("old", "completed", json!([]))]));
    run.expect(&["sending a"]);
    run.feed(settled());
    run.expect(&["unknown a", "sending b"]);

    // Absent from what runs, which may take it as long as it does.
    for taken in [true, false] {
        let mut run = running();
        run.input(message("b", true));
        reconnect(
            &mut run,
            json!([turn("t", "inProgress", json!([user("a")]))]),
        );
        run.feed(settled());
        run.expect(&["sending b"]);
        if taken {
            run.feed(item("t", user("b")));
        }
        run.feed(ended("t", "completed"));
        run.expect(&[if taken { "joined b" } else { "unknown b" }, "completed "]);
    }

    // Lost once more, with the turn that would have taken it.
    let mut run = running();
    run.input(message("b", true));
    reconnect(
        &mut run,
        json!([turn("t", "inProgress", json!([user("a")]))]),
    );
    run.feed(settled());
    reconnect(
        &mut run,
        json!([turn("t", "completed", json!([user("a")]))]),
    );
    run.expect(&["sending b", "unknown b", "completed "]);
}

/// Codex has no more to say of a request that went wrong inside it.
#[test]
fn attached_message_after_an_error_that_refuses_nothing_is_never_sent_twice() {
    let internal = |id: &str| json!({ "id": id, "error": { "code": -32603, "message": "broke" } });
    for taken in [true, false] {
        let mut run = running();
        run.input(message("b", true));
        run.feed(internal("b"));
        run.expect(&["sending b"]);
        if taken {
            run.feed(item("t", user("b")));
        }
        run.feed(ended("t", "completed"));
        run.expect(&[if taken { "joined b" } else { "unknown b" }, "completed "]);
        assert_eq!(methods(&mut run), ["turn/steer"]);

        // The turn that it may begin comes only after.
        let mut run = idle();
        run.input(message("b", true));
        run.feed(internal("b"));
        run.feed(began("t"));
        run.expect(&["sending b"]);
        if taken {
            run.feed(item("t", user("b")));
        }
        run.feed(ended("t", "completed"));
        let without = ["started ", "unknown b", "completed "];
        run.expect(if taken {
            &["started b", "completed "]
        } else {
            &without
        });
        assert_eq!(methods(&mut run), ["turn/start"]);
    }

    // Nothing comes of it.
    let mut run = idle();
    run.input(message("b", true));
    run.feed(internal("b"));
    run.tick(0);
    run.tick(120_000);
    run.expect(&["sending b", "unknown b", "exited"]);
}

#[test]
fn attached_history_that_it_cannot_read_is_no_success() {
    let nameless = json!({ "status": "completed", "completedAt": 5, "items": [] });
    let without_items = json!({ "id": "t", "status": "completed", "completedAt": 5 });
    let without_status = json!({ "id": "t", "completedAt": 5, "items": [] });
    let textless = json!([user("a"), { "type": "agentMessage", "id": "m", "completedAtMs": 1 }]);
    for changed in [
        nameless,
        without_items,
        without_status,
        turn("t", "completed", textless),
    ] {
        let mut run = running();
        reconnect(&mut run, json!([changed.clone()]));
        let told = briefs(&run.events);
        assert_eq!(told[0], "error protocol_changed", "{changed}");
    }
}

#[test]
fn attached_message_given_without_a_connection_waits_for_one() {
    let mut run = idle();
    run.feed(lost());
    run.input(message("a", false));
    run.expect(&[]);
    assert_eq!(methods(&mut run), [""; 0]);
    open(&mut run);
    // The person has begun meanwhile, and it may not join.
    let theirs = turn("theirs", "inProgress", json!([user("x")]));
    let old = turn("old", "completed", json!([]));
    run.feed(stands(json!([theirs, old])));
    run.feed(settled());
    run.expect(&["started "]);
    assert!(!methods(&mut run).contains(&"turn/start".to_owned()));
    run.feed(ended("theirs", "completed"));
    run.expect(&["completed ", "sending a"]);
    assert_eq!(methods(&mut run), ["turn/start"]);
}

#[test]
fn attached_to_a_thread_without_a_turn_subscribes_once_there_is_one() {
    let unsaved = || {
        let error = json!({ "message": "no rollout found for thread id th" });
        json!({ "id": "engine:thread", "error": error })
    };
    let active = || {
        let params = json!({ "threadId": "th", "status": { "type": "active" } });
        json!({ "method": "thread/status/changed", "params": params })
    };
    // The person begins.
    let mut run = attached("th", "");
    open(&mut run);
    run.feed(unsaved());
    run.feed(settled());
    run.written();
    run.feed(active());
    assert_eq!(methods(&mut run), ["thread/resume"]);
    // It isn't saved yet, but something happened meanwhile, so once more.
    run.feed(active());
    run.feed(unsaved());
    assert_eq!(methods(&mut run), ["thread/resume"]);
    // They were faster than we.
    run.feed(stands(json!([turn(
        "t",
        "completed",
        json!([user("x"), says("m", "hi", true)])
    )])));
    run.expect(&["bound", "started ", "completed hi"]);

    // We begin.
    let mut run = attached("th", "");
    run.input(message("a", false));
    open(&mut run);
    run.written();
    run.feed(unsaved());
    assert_eq!(methods(&mut run), ["thread/read"]);
    run.feed(settled());
    assert_eq!(methods(&mut run), ["turn/start"]);
    run.feed(accepted("a", "t"));
    assert_eq!(methods(&mut run), ["thread/resume"]);
    run.feed(stands(json!([turn("t", "inProgress", json!([]))])));
    run.feed(item("t", user("a")));
    run.expect(&["sending a", "bound", "started a"]);
}

#[test]
fn attached_first_tells_only_what_runs() {
    let mut run = attached("th", "");
    open(&mut run);
    let now = json!([user("x"), says("m", "so far", false)]);
    run.feed(stands(json!([
        turn("t", "inProgress", now),
        turn("old", "completed", json!([user("y")]))
    ])));
    assert_eq!(streamed(&run.events), "so far");
    run.expect(&["bound", "started "]);

    // Cut off when an earlier server was killed.
    let mut run = attached("th", "");
    open(&mut run);
    let mut cut_off = turn("t", "interrupted", json!([user("x")]));
    cut_off["completedAt"] = json!(null);
    run.feed(stands(json!([cut_off])));
    run.expect(&["bound"]);
}

#[test]
fn attached_gives_up_without_a_signal() {
    let mut run = running();
    run.input(message("b", true));
    run.feed(lost());
    run.tick(0);
    run.tick(120_000);
    run.expect(&["sending b", "unknown b", "error protocol_changed", "exited"]);
    assert!(!run.signalled);
    run.written();
    run.feed(connected());
    run.input(message("c", true));
    run.expect(&[]);
    assert_eq!(methods(&mut run), [""; 0]);

    // While nothing is owed the host may take its time.
    let mut run = idle();
    run.feed(lost());
    run.tick(0);
    run.tick(9_000_000);
    run.expect(&[]);

    let mut run = attached("th", "");
    open(&mut run);
    run.feed(json!({ "id": "engine:thread", "error": { "message": "thread is closing" } }));
    run.expect(&["exited"]);
}

#[test]
fn attached_gives_each_thing_owed_a_time_of_its_own() {
    let now = || json!([turn("t", "inProgress", json!([user("a")]))]);
    // What is still open is told by a reply that never comes.
    let mut run = running();
    run.feed(asks(5, "t"));
    reconnect(&mut run, now());
    run.tick(0);
    run.feed(piece("t", "m1", "more"));
    run.tick(119_999);
    run.expect(&["asks commandExecution"]);
    run.tick(120_000);
    run.expect(&["closed withdrawn", "error protocol_changed", "exited"]);

    // An interrupt, whatever else goes on.
    let mut run = running();
    run.input(interrupt(Some("a")));
    run.tick(0);
    run.tick(20_000);
    reconnect(&mut run, now());
    run.feed(settled());
    run.tick(29_999);
    run.expect(&[]);
    run.tick(30_000);
    run.expect(&["error protocol_changed", "exited"]);

    // A connection that is there and gone again.
    let mut run = running();
    for at in 0..6 {
        run.feed(lost());
        run.tick(at * 20_000);
        open(&mut run);
    }
    run.expect(&[]);
    run.tick(120_000);
    run.expect(&["error protocol_changed", "exited"]);
}

#[test]
fn attached_tells_of_usage_once_over_a_lost_connection() {
    let usage = |turn: &str, input: u64, last: u64| {
        let [total, last] = [input, last].map(|it| json!({ "inputTokens": it, "outputTokens": 1 }));
        let usage = json!({ "total": total, "last": last });
        let params = json!({ "threadId": "th", "turnId": turn, "tokenUsage": usage });
        json!({ "method": "thread/tokenUsage/updated", "params": params })
    };
    let mut run = running();
    // Of a thread with a history, only the last call is ours.
    run.feed(usage("t", 1000, 10));
    reconnect(
        &mut run,
        json!([turn("t", "inProgress", json!([user("a")]))]),
    );
    run.feed(usage("t", 1050, 20));
    assert_eq!(
        run.usage().iter().map(|it| it.0).collect::<Vec<_>>(),
        [10, 50]
    );
}

/// Play a whole recording: what was written then is asked for again at the same place, and must be written
/// again. What it tells, and the text.
fn replay(name: &str) -> (Vec<String>, String, Vec<Event>) {
    let lines = lines(&format!("codex/attached/{name}.txt"));
    let sent = |line: &str| {
        line.strip_prefix("> ")
            .map(|it| serde_json::from_str::<Value>(it).unwrap())
    };
    let subscribe = lines
        .iter()
        .filter_map(|it| sent(it))
        .find(|it| it["id"] == "engine:thread");
    let mut run = attached(
        subscribe.unwrap()["params"]["threadId"].as_str().unwrap(),
        "",
    );
    for line in &lines {
        let Some(expected) = sent(line) else {
            run.line(line.strip_prefix("< ").unwrap());
            continue;
        };
        if run.written.is_empty() {
            match expected["method"].as_str() {
                Some(method @ ("turn/start" | "turn/steer")) => run.input(Input::Message {
                    id: expected["id"].as_str().unwrap().into(),
                    text: expected["params"]["input"][0]["text"]
                        .as_str()
                        .unwrap()
                        .into(),
                    may_join: method == "turn/steer",
                }),
                Some("turn/interrupt") => {
                    let running = run.engine.core.execution.as_ref().unwrap();
                    let target = running.message_ids[0].clone();
                    run.input(interrupt(Some(&target)));
                }
                None => run.answer(expected["result"]["decision"] == "accept"),
                Some(_) => {}
            }
        }
        assert!(!run.written.is_empty(), "{name} writes no {expected}");
        assert_eq!(run.written.remove(0), expected, "{name}");
    }
    assert_eq!(run.written, [json!(null); 0], "{name}");
    assert!(!run.signalled);
    (briefs(&run.events), streamed(&run.events), run.events)
}

fn numbers(last: usize) -> String {
    let numbers: Vec<_> = (1..=last).map(|it| it.to_string()).collect();
    numbers.join("\n")
}

/// The ID of the `n`th message of the live test that the recordings are from.
fn sent(n: usize) -> String {
    format!("{n:08}-1111-4111-8111-111111111111")
}

#[test]
fn attached_recordings_with_a_person_beside_us() {
    let (told, ..) = replay("first-turn");
    let first = sent(1);
    assert_eq!(
        told,
        [
            format!("sending {first}"),
            "bound".into(),
            format!("started {first}"),
            "completed heron".into()
        ]
    );

    let (told, text, _) = replay("beside-a-person");
    let [joins, waits] = [2, 3].map(sent);
    let answer = text.split("okapi").next().unwrap();
    assert!(answer.contains("GIRAFFE"));
    let ended: Vec<_> = told
        .iter()
        .filter(|it| it.starts_with("completed "))
        .collect();
    assert_eq!(ended.len(), 2);
    assert_eq!(
        told.iter()
            .filter(|it| !it.starts_with("completed "))
            .collect::<Vec<_>>(),
        [
            "bound",
            "started ",
            &format!("sending {joins}"),
            &format!("joined {joins}"),
            &format!("sending {waits}"),
            &format!("started {waits}")
        ]
    );
    assert_eq!(told.last().unwrap(), "completed okapi");
}

#[test]
fn attached_recordings_of_a_lost_connection_tell_everything_once() {
    let whole = numbers(150);
    let (told, text, _) = replay("lost-mid-text");
    let message = sent(4);
    let one = [
        format!("sending {message}"),
        format!("started {message}"),
        format!("completed {whole}"),
    ];
    assert_eq!((&told[1..], &text), (&one[..], &whole));

    let (told, text, _) = replay("lost-over-ends");
    let message = sent(5);
    let mut two = [
        format!("sending {message}"),
        format!("started {message}"),
        format!("completed {whole}"),
    ]
    .to_vec();
    two.extend(["started ".into(), "completed walrus".into()]);
    assert_eq!((&told[1..], text), (&two[..], format!("{whole}walrus")));

    // Codex has the message, and tells so only once its text is whole.
    let (told, text, _) = replay("lost-with-a-message");
    let [message, steer] = [6, 7].map(sent);
    assert!(text.starts_with(&numbers(500)) && text.contains("LYNX"));
    assert_eq!(
        told[1..5],
        [
            format!("sending {message}"),
            format!("started {message}"),
            format!("sending {steer}"),
            format!("joined {steer}")
        ]
    );
    assert_eq!(told.len(), 6);

    // Codex dropped it with the connection.
    let (told, text, _) = replay("lost-message");
    assert_eq!(text, numbers(500));
    assert_eq!(
        told[3..],
        [
            format!("sending {steer}"),
            format!("unknown {steer}"),
            format!("completed {text}")
        ]
    );
}

#[test]
fn attached_recordings_of_approvals_that_a_person_and_we_answer() {
    let (told, _, events) = replay("lost-with-an-approval");
    let reasoned = events.iter().filter_map(|it| match it {
        Event::Stream {
            text,
            reasoning: true,
        } => Some(text.as_str()),
        _ => None,
    });
    let reasoned: String = reasoned.collect();
    assert_eq!(reasoned.matches("Planning").count(), 1, "{reasoned}");
    assert_eq!(
        told[3..],
        [
            "asks commandExecution",
            "closed withdrawn",
            "completed done"
        ]
    );

    let (told, _, events) = replay("answers-and-interrupt");
    let shown: Vec<_> = told
        .iter()
        .filter(|it| {
            ["asks", "closed", "cancelled"]
                .iter()
                .any(|kind| it.starts_with(kind))
        })
        .collect();
    let asks = "asks commandExecution";
    assert_eq!(
        shown,
        [
            asks,
            "closed withdrawn",
            asks,
            "closed answered",
            "cancelled the-interrupt"
        ]
    );
    // What became of each command, whoever decided.
    let ends = events.iter().filter_map(|it| match it {
        Event::ToolEnd { is_error, .. } => Some(*is_error),
        _ => None,
    });
    assert_eq!(ends.collect::<Vec<_>>(), [false, true]);
}
