//! What a machine knows of its spawns on another: each by its own start, in the order in which that machine said it, and
//! never by a list of what runs there. One of the two is played by hand, as in `one_side.rs`.

use super::LONG;
use super::home::{Home, text};
use super::machines::until;
use super::one_side::{
    Hand, K, accepted, answer_of, cancelled, ended, error, handle_of, hub, known, real, report,
    running, said, started,
};
use meridian::limits::Claim;
use meridian::wire::{
    ClientRequest, ClientResponse, NEVER_STARTED, Status, ThreadList, ThreadState,
};
use serde_json::{Value, json};

/// One that desk has accepted as p7, and the key of its start.
fn begin(laptop: &Home, desk: &Hand) -> String {
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    key
}

fn tell(desk: &Hand, handle: &str, key: &str, state: &ThreadState) {
    let done = desk.ask(None, report(handle, key, state));
    assert!(matches!(done, ClientResponse::Done), "{done:?}");
}

/// Of the one spawn in the list. Desk isn't asked.
fn is_waiting(laptop: &Home, handle: &str) -> bool {
    let list = laptop.json(&["spawn", "list"]);
    let mut rows = list["spawns"].as_array().unwrap().iter();
    let row = rows.find(|it| it["handle"] == handle);
    row.unwrap()["waiting_permission"] == true
}

/// As desk has it in its list.
fn row(laptop: &Home, handle: &str, asks: bool, started_for: Option<&str>) -> Value {
    let list = laptop.json(&["spawn", "list", "--view", "all"]);
    let mut row = list["spawns"].as_array().unwrap().last().unwrap().clone();
    (row["handle"], row["spawn_id"]) = (json!(handle), json!(handle));
    (row["status"], row["duration_secs"]) = (json!("running"), Value::Null);
    row["waiting_permission"] = json!(asks);
    row["started_for"] = json!(started_for);
    row
}

fn list(rows: &[Value]) -> ClientResponse {
    let rows = rows.iter().cloned();
    ClientResponse::Threads(ThreadList {
        threads: rows.map(|it| serde_json::from_value(it).unwrap()).collect(),
        ..ThreadList::default()
    })
}

#[test]
fn what_the_owner_has_a_thread_do_afterwards_is_never_told() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let there = handle_of(laptop.ask(Some(K), started(&LONG)));
    desk.wait_until(&there, |it| it.native_id.is_some());
    laptop.ask(None, cancelled(K));
    laptop.next().done();
    desk.wait_for(&there, "report.taken");
    desk.configure("remote_access = \"off\"");
    let again = ["spawn", "--continue", &there, "--bg", "--prompt", "for me"];
    let asks = ["--arg", "--permission", "--model", "its-owners"];
    desk.run(&[&again[..], &asks].concat());
    desk.wait_until(&there, |it| !it.permissions.is_empty());

    let check = |told: &ThreadState| {
        assert!(told.permissions.is_empty(), "{told:?}");
        assert_eq!((told.status, told.ended), (Status::Cancelled, true));
        let told = json!(told).to_string();
        for words in ["for me", "its-owners", "/etc/hosts", "\"proc_num\":2"] {
            assert!(!told.contains(words), "{words}: {told}");
        }
    };
    let ask = |request: ClientRequest| match laptop.ask(None, request) {
        ClientResponse::Thread(state) => check(&state),
        other => panic!("{other:?}"),
    };
    ask(known(K));
    let owed = laptop.next();
    check(&owed.report());
    // By another daemon, and while its owner cancels it.
    drop(owed);
    desk.kill_daemon();
    desk.wait_until(&there, |it| !it.permissions.is_empty());
    ask(cancelled(K));
    check(&laptop.next().report());
    desk.output(&["spawn", "cancel", &there]);
    ask(known(K));
    let owed = laptop.next();
    check(&owed.report());
    owed.done();
}

/// Desk was set back to an older copy, so it doesn't know the first and calls the second by the same name.
#[test]
fn a_name_that_is_used_again_mixes_up_no_two_spawns() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let first = begin(&laptop, &desk);
    let mut old = said(1, &["old"]);
    old.unfinished_text = "of the first".to_owned();
    tell(&desk, "p2", &first, &old);
    desk.leave(&laptop);
    laptop.output(&["spawn", "cancel", "p2", "--give-up"]);
    desk.come_back();
    desk.next().answer(error(NEVER_STARTED));
    laptop.wait_for("p2", "there.cancel_taken");

    let second = begin(&laptop, &desk);
    let mut new = said(1, &["new"]);
    new.unfinished_text = "of the second".to_owned();
    tell(&desk, "p3", &second, &new);
    let shown = laptop.show("p2");
    assert!(shown.permissions.is_empty(), "{shown:?}");
    assert_eq!(shown.unfinished_text, "", "{shown:?}");
    // What was said of the first comes only now.
    tell(&desk, "p2", &first, &said(9, &[]));
    assert!(is_waiting(&laptop, "p3"));
    tell(&desk, "p2", &first, &ended(&laptop, "late"));
    assert!(is_waiting(&laptop, "p3"));
}

#[test]
fn what_desk_said_later_counts_and_its_list_says_nothing_of_a_spawn_of_this_machine() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let id = laptop.id();
    let key = begin(&laptop, &desk);
    desk.hears_looks();
    // The first answer is overtaken by a list that was asked for after it.
    let shows = laptop.in_background(&["spawn", "show", "p2", "--json"]);
    let looks = desk.next();
    let live = laptop.in_background(&["live", "--refresh", "--json"]);
    let asked = desk.next();
    asked.answer(list(&[row(&laptop, "p7", true, Some(&id))]));
    answer_of(live);
    looks.answer(ClientResponse::Thread(Box::new(said(5, &["old"]))));
    assert_eq!(answer_of(shows)["permissions"][0]["id"], "old");
    assert!(is_waiting(&laptop, "p2"));

    // It was closed, and no list opens it again, nor what was said before and comes late.
    tell(&desk, "p2", &key, &said(6, &[]));
    let live = laptop.in_background(&["live", "--refresh", "--json"]);
    desk.next()
        .answer(list(&[row(&laptop, "p7", true, Some(&id))]));
    let live = answer_of(live);
    assert_eq!(live["spawns"].as_array().unwrap().len(), 1, "{live}");
    assert_eq!(live["spawns"][0]["waiting_permission"], false, "{live}");
    tell(&desk, "p2", &key, &said(5, &["old"]));
    assert!(!is_waiting(&laptop, "p2"));

    // A permission that was answered from here.
    tell(&desk, "p2", &key, &said(7, &["new"]));
    let allow = ClientRequest::Answer {
        handle: "p2".to_owned(),
        request_id: "new".to_owned(),
        allow: true,
        message: None,
    };
    std::thread::scope(|scope| {
        let sent = scope.spawn(|| laptop.ask(Claim::Owner, None, allow));
        desk.next().done();
        // How it stands since.
        desk.next()
            .answer(ClientResponse::Thread(Box::new(said(8, &[]))));
        sent.join().unwrap();
    });
    tell(&desk, "p2", &key, &said(7, &["new"]));
    assert!(!is_waiting(&laptop, "p2"));

    // Set back to an older copy, desk counts from an earlier number.
    desk.vanish();
    desk.come_back();
    let asked = desk.next();
    assert_eq!(asked.known(), key);
    asked.answer(ClientResponse::Thread(Box::new(said(1, &["again"]))));
    until("what it says now", || is_waiting(&laptop, "p2"));
}

#[test]
fn a_list_from_before_the_report_brings_back_nothing() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let id = laptop.id();
    let key = begin(&laptop, &desk);
    let live = laptop.in_background(&["live", "--global", "--refresh", "--json"]);
    let asked = desk.next();
    let rows = [
        row(&laptop, "p7", true, Some(&id)),
        row(&laptop, "p8", false, None),
    ];
    let state = ended(&laptop, "all of it");
    tell(&desk, "p2", &key, &state);
    asked.answer(list(&rows));
    let shown = |live: Value| -> Vec<Value> {
        let rows = live["spawns"].as_array().unwrap().clone();
        rows.into_iter().map(|it| it["handle"].clone()).collect()
    };
    assert_eq!(shown(answer_of(live)), ["desk/p8"]);
    // The next daemon has it from the file.
    let cache = laptop.file("hub/cache.json");
    until("the file", || cache.exists());
    let kept = std::fs::read_to_string(cache).unwrap();
    assert!(kept.contains("p8") && !kept.contains("p7"), "{kept}");
    desk.vanish();
    laptop.kill_daemon();
    assert_eq!(shown(laptop.json(&["live", "--global"])), ["desk/p8"]);
}

#[test]
fn a_request_that_is_told_of_before_the_acceptance_is_known() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    tell(&desk, "p2", &key, &running(&["ask-1"]));
    first.answer(accepted());
    answer_of(asked);
    assert!(is_waiting(&laptop, "p2"));
}

#[test]
fn a_list_of_one_status_goes_by_what_it_shows() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let keys = [begin(&laptop, &desk), begin(&laptop, &desk)];
    let mut state = said(2, &[]);
    state.status = Status::Waiting;
    for (handle, key) in ["p2", "p3"].iter().zip(&keys) {
        tell(&desk, handle, key, &state);
    }
    let of = |status: &str| {
        let list = laptop.json(&["spawn", "list", "--status", status, "--limit", "1"]);
        let rows = list["spawns"].as_array().unwrap().iter();
        let rows: Vec<_> = rows.map(|it| it["status"].clone()).collect();
        (json!(rows), list["total_count"].clone())
    };
    assert_eq!(of("running"), (json!([]), Value::Null));
    assert_eq!(of("waiting"), (json!(["waiting"]), json!(2)));

    // One that asks for something is cancelled while desk is away.
    tell(&desk, "p2", &keys[0], &said(3, &["ask-1"]));
    desk.leave(&laptop);
    let mut cancel = laptop.in_background(&["spawn", "cancel", "p2"]);
    laptop.wait_until("p2", |it| it.status == Status::Cancelling);
    assert_eq!(of("cancelling").0, json!(["cancelling"]));
    assert!(!is_waiting(&laptop, "p2"));
    cancel.kill().unwrap();
    cancel.wait().unwrap();
}

/// A person who only looks at what runs here isn't told of a machine that is away.
#[test]
fn a_list_of_this_machine_alone_has_no_notes_about_others() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    begin(&laptop, &desk);
    desk.leave(&laptop);
    let live = laptop.output(&["live", "--local"]);
    let said = text(&live.stdout) + &text(&live.stderr);
    assert!(!said.contains("Note"), "{said}");
    assert!(laptop.run(&["live"]).contains("Note"));
}
