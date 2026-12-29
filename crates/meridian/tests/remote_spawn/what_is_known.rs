//! What a machine knows of its spawns on another: each by its own start, in the order in which that machine said it, and
//! never by a list of what runs there. One of the two is played by hand, as in `one_side.rs`.

use super::chats::{CLAUDE, Chat};
use super::home::{Home, output_of, text};
use super::machines::until;
use super::one_side::{
    Hand, K, NEW, accepted, answer_of, cancelled, ended, error, handle_of, hub, known, real,
    report, running, said, started,
};
use super::{DESK, LONG};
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

/// As desk has it in its list, perhaps by a start of laptop's with this key.
fn row(laptop: &Home, handle: &str, asks: bool, start: Option<&str>) -> Value {
    let list = laptop.json(&["spawn", "list", "--view", "all"]);
    let mut row = list["spawns"].as_array().unwrap().last().unwrap().clone();
    (row["handle"], row["spawn_id"]) = (json!(handle), json!(handle));
    (row["status"], row["duration_secs"]) = (json!("running"), Value::Null);
    row["waiting_permission"] = json!(asks);
    row["started_for"] = json!(start.map(|_| laptop.id()));
    row["start"] = json!(start);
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
    let key = begin(&laptop, &desk);
    // Made before it is asked for: a list is waited for 8 seconds, and a command can take that on a slow machine.
    let rows = [row(&laptop, "p7", true, Some(&key))];
    // What desk says first is overtaken by a list that was asked for after it.
    desk.vanish();
    desk.come_back();
    let asked = desk.next();
    assert_eq!(asked.known(), key);
    let live = laptop.in_background(&["live", "--refresh", "--json"]);
    desk.next().answer(list(&rows));
    answer_of(live);
    asked.answer(ClientResponse::Thread(Box::new(said(5, &["old"]))));
    until("what it said", || is_waiting(&laptop, "p2"));

    // It was closed, and no list opens it again, nor what was said before and comes late.
    tell(&desk, "p2", &key, &said(6, &[]));
    let live = laptop.in_background(&["live", "--refresh", "--json"]);
    desk.next().answer(list(&rows));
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
        sent.join().unwrap();
    });
    // At once, though desk hasn't said how it stands since. What it said before may still come.
    assert!(!is_waiting(&laptop, "p2"));
    tell(&desk, "p2", &key, &said(6, &["new"]));
    assert!(!is_waiting(&laptop, "p2"));
    // Also what it said last, in answer to a look, before the answer came.
    tell(&desk, "p2", &key, &said(8, &["new"]));
    assert!(!is_waiting(&laptop, "p2"));
    tell(&desk, "p2", &key, &said(9, &["new", "another"]));
    let open = laptop.show("p2").permissions;
    let open: Vec<_> = open.iter().map(|it| &it.id).collect();
    assert_eq!(open, ["another"]);

    // Set back to an older copy, desk counts from an earlier number.
    desk.vanish();
    desk.come_back();
    let asked = desk.next();
    assert_eq!(asked.known(), key);
    asked.answer(ClientResponse::Thread(Box::new(said(1, &["again"]))));
    until("what it says now", || is_waiting(&laptop, "p2"));
}

/// The owner of desk has gone on with p7, and its report for this machine is still on the way.
#[test]
fn a_row_of_another_machine_has_the_name_of_a_spawn_here_only_by_its_start() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let key = begin(&laptop, &desk);
    let ours = row(&laptop, "p7", false, Some(&key));
    let own = row(&laptop, "p7", true, None);
    let other = row(&laptop, "p8", false, None);
    let shown = |command: &[&str], rows: &[Value]| {
        let asked = laptop.in_background(command);
        desk.next().answer(list(rows));
        let answer = answer_of(asked);
        let rows = answer["spawns"].as_array().unwrap().iter();
        let rows = rows.map(|it| (it["handle"].clone(), it["waiting_permission"].clone()));
        json!(rows.collect::<Vec<_>>())
    };
    let theirs = ["spawn", "list", "--machine", "desk", "--global", "--json"];
    let all = ["live", "--global", "--refresh", "--json"];
    let expected = json!([["p2", false], ["desk/p8", false]]);
    for command in [&theirs[..], &all] {
        assert_eq!(shown(command, &[ours.clone(), other.clone()]), expected);
    }
    // `desk/p7` means p2 here, so nothing could be asked of this one by its name.
    let rows = [own, other];
    assert_eq!(shown(&theirs, &rows), json!([["desk/p8", false]]));
    assert_eq!(shown(&all, &rows), expected);
}

#[test]
fn a_list_from_before_the_report_brings_back_nothing() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let key = begin(&laptop, &desk);
    let state = ended(&laptop, "all of it");
    let rows = [
        row(&laptop, "p7", true, Some(&key)),
        row(&laptop, "p8", false, None),
        // Of a start that this machine has forgotten, set back to an older copy. Nothing else tells of it.
        row(&laptop, "p9", false, Some(NEW)),
    ];
    let live = laptop.in_background(&["live", "--global", "--refresh", "--json"]);
    let asked = desk.next();
    tell(&desk, "p2", &key, &state);
    asked.answer(list(&rows));
    let shown = |live: Value| -> Vec<Value> {
        let rows = live["spawns"].as_array().unwrap().clone();
        rows.into_iter().map(|it| it["handle"].clone()).collect()
    };
    assert_eq!(shown(answer_of(live)), ["desk/p8", "desk/p9"]);
    // The next daemon has it from the file.
    let cache = laptop.file("hub/cache.json");
    until("the file", || cache.exists());
    let kept: Value = serde_json::from_slice(&std::fs::read(cache).unwrap()).unwrap();
    let machines = kept["machines"].as_object().unwrap().values();
    let kept: Vec<_> = machines
        .flat_map(|it| it["rows"].as_array().unwrap())
        .collect();
    let kept: Vec<_> = kept.iter().map(|it| &it["handle"]).collect();
    assert_eq!(kept, ["p8", "p9"]);
    desk.vanish();
    laptop.kill_daemon();
    assert_eq!(
        shown(laptop.json(&["live", "--global"])),
        ["desk/p8", "desk/p9"]
    );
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

    // By a daemon that is gone when the acceptance comes.
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    tell(&desk, "p3", &key, &running(&["ask-1"]));
    laptop.kill_daemon();
    drop(first);
    // In whichever order it comes to its two spawns.
    let mut known = Vec::new();
    for _ in 0..3 {
        let next = desk.next();
        if matches!(next.request, ClientRequest::RemoteStart(_)) {
            assert_eq!(next.start(), key);
            next.answer(accepted());
        } else {
            known.push(next.known());
            next.stands(&["ask-1"]);
        }
    }
    assert!(known.contains(&key), "{known:?}");
    answer_of(asked);
    until("what it asks", || is_waiting(&laptop, "p3"));
}

/// What is said again and again costs no write.
#[test]
fn a_state_that_changes_nothing_in_a_list_leaves_the_index_alone() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let key = begin(&laptop, &desk);
    tell(&desk, "p2", &key, &said(1, &["ask-1"]));
    let written = || {
        let files = std::fs::read_dir(laptop.state()).unwrap();
        let files = files.map(|it| it.unwrap());
        let files = files.filter(|it| it.file_name().to_string_lossy().ends_with("-wal"));
        let when: Vec<_> = files
            .map(|it| it.metadata().unwrap().modified().unwrap())
            .collect();
        assert_eq!(when.len(), 1);
        when
    };
    let before = written();
    for sequence in 2..6 {
        let mut state = said(sequence, &["ask-1"]);
        state.unfinished_text = format!("more, {sequence}");
        tell(&desk, "p2", &key, &state);
    }
    assert_eq!(written(), before);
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
    output_of(cancel);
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

/// The chat's person is asked as `spawn show` asks them, until that machine is known to have an answer, or the time is up
/// that it had.
#[test]
fn a_chat_shows_its_person_what_a_spawn_on_desk_asks() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let mut chat = Chat::start(&laptop, &CLAUDE);
    let session = laptop.show("c1").native_id.unwrap();
    chat.go_to(&session);
    chat.follow(&session);
    let spawns = ["spawn", "--harness", "fake", "--prompt", "asks"];
    let spawns = [&spawns[..], &["--bg", "--json"], &DESK].concat();
    let (key, spawn) = std::thread::scope(|scope| {
        let ran = scope.spawn(|| chat.cli(&session, &spawns));
        let first = desk.next();
        let key = first.start();
        first.answer(accepted());
        let (ran, _) = ran.join().unwrap();
        let ran: Value = serde_json::from_str(&ran).unwrap_or_else(|_| panic!("{ran}"));
        (key, ran["handle"].as_str().unwrap().to_owned())
    });
    let opened_ms = |ago: u64| {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_millis();
        u64::try_from(now).unwrap() - ago
    };
    let mut state = said(2, &["ask-1"]);
    state.permissions[0].opened_ms = opened_ms(235_000);
    state.permissions[0].tool = "Bash\u{1b}[2J".to_owned();
    tell(&desk, &spawn, &key, &state);
    let told = chat.told();
    let ask = &told["open"][0];
    assert_eq!(
        (&ask["spawn"], &ask["tool"]),
        (&json!(spawn), &json!("Bash[2J")),
        "{told}"
    );
    // Nothing more comes from there.
    assert_eq!(chat.told()["open"], json!([]));
    assert_eq!(laptop.show(&spawn).permissions.len(), 1);
    chat.exit();
}
