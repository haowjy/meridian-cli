//! `attach --tui`: a person goes on with a spawn's conversation in the screen of its own CLI.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use chats::{CODEX, Chat, Codex, FAKE};
use home::{Home, output_of, text};
use meridian::wire::Status;
use serde_json::{Value, json};
use spawning::{nested, wait_for};
use std::process::Stdio;

const OPEN: [&str; 5] = ["attach", "--tui", "p1", "--arg", "--tui"];

/// Everything that p1 has on record.
fn record(home: &Home) -> Vec<u8> {
    std::fs::read(home.journal("p1")).unwrap()
}

fn held_as(home: &Home, handle: &str, words: &str) -> Value {
    let told = home.run(&["message", handle, words, "--json"]);
    serde_json::from_str::<Value>(&told).unwrap()["because"].take()
}

#[test]
fn a_spawn_is_on_its_persons_screen_and_is_a_spawn_again_after() {
    let home = Home::new();
    home.start("one", &[]);
    let session = home.end("p1").native_id.unwrap();
    let before = record(&home);
    let mut chat = Chat::start(&home, &OPEN);
    assert_eq!(home.show("c1").moved_to.as_deref(), Some("p1"));
    // Whichever daemon looks.
    home.kill_daemon();
    let on = ["spawn", "--continue", "p1", "--prompt", "x"];
    for args in [&OPEN[..], &["--continue", "p1"], &on] {
        let refused = home.refusal(args);
        assert!(
            refused.contains("on the screen of the chat that began as c1"),
            "{refused}"
        );
    }
    assert!(home.run(&["spawn", "wait", "p1"]).ends_with("echo: one"));
    assert_eq!(record(&home), before, "it is as it was");

    chat.follow(&session);
    assert_eq!(held_as(&home, "p1", "some words"), "in_chat");
    chat.say(json!({"say": "prompt", "id": "w1", "native_id": session}));
    let offer = chat.told();
    assert!(
        offer["text"].as_str().unwrap().contains("some words"),
        "{offer}"
    );
    chat.say(json!({"say": "arrived", "offer": offer["offer"]}));
    chat.told();
    chat.exit();

    // Nothing of that made a report, and what comes now does.
    let after = home.show("p1");
    assert_eq!((after.report.as_str(), after.ended), ("echo: one", true));
    assert_eq!(
        home.run(&["spawn", "--continue", "p1", "--prompt", "two"]),
        "echo: two"
    );
    assert_eq!(home.show("p1").native_id, Some(session));
    // The window had no conversation of its own.
    let shown = home.run(&["spawn", "show", "c1"]);
    assert!(shown.contains("--continue p1"), "{shown}");
    let refused = home.refusal(&["--continue", "c1"]);
    assert!(refused.contains("--continue p1` opens it"), "{refused}");
}

/// Also where it only waits, for an answer or for a spawn of its own.
#[test]
fn a_spawn_that_works_is_left_alone() {
    let home = Home::new();
    let go = home.root.path().join("go");
    let go = go.to_str().unwrap();
    let child = nested("two", &["--hold-until", go]);
    home.start("one", &["--run-meridian", &child]);
    let refused_with = |what: &str| {
        let refused = home.refusal(&OPEN);
        let expected = ["p1 ", what, "`meridian-next attach p1`", "/interrupt"];
        assert!(expected.iter().all(|it| refused.contains(it)), "{refused}");
    };
    home.wait_until("p1", |it| it.waiting_for == ["p2"]);
    refused_with("waits for p2,");
    std::fs::write(go, "").unwrap();
    home.wait_until("p1", |it| it.ended && it.status == Status::Ok);

    home.run(&[
        "spawn",
        "--bg",
        "--continue",
        "p1",
        "--prompt",
        "on",
        "--arg",
        "--permission",
    ]);
    home.wait_until("p1", |it| !it.permissions.is_empty());
    let before = record(&home);
    refused_with("waits for an answer");
    assert_eq!(record(&home), before);
    let on = ["--prompt", "on", "--arg", "--hold-until", "--arg", go];
    home.run(&["spawn", "cancel", "p1"]);
    home.end("p1");
    home.run(&[&["spawn", "--bg", "--continue", "p1"], &on[..]].concat());
    home.wait_until("p1", |it| it.unfinished_text.contains("on"));
    refused_with("works,");
}

/// The CLI of a spawn that is done takes a moment to close. A message then comes first or the screen does, and never both.
#[test]
fn whoever_comes_first_has_a_spawn_that_still_closes() {
    let home = Home::new();
    home.start("one", &["--linger-ms", "1500"]);
    home.wait_until("p1", |it| it.status == Status::Ok);
    let mut open = home.command(&OPEN);
    open.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut open = open.stderr(Stdio::piped()).spawn().unwrap();
    let stdin = open.stdin.take();
    let sent = home.output(&["message", "p1", "two", "--json"]);
    assert!(sent.status.success(), "{sent:?}");
    let sent: Value = serde_json::from_slice(&sent.stdout).unwrap();
    drop(stdin);
    let opened = output_of(open);
    match opened.status.success() {
        true => {
            // The stand-in has nothing in it that takes messages.
            assert_eq!(sent["because"], "no_client");
            assert_eq!(home.show("p1").report, "echo: one");
        }
        false => {
            assert!(text(&opened.stderr).contains("p1 works"), "{opened:?}");
            wait_for(|| home.show("p1").report == "echo: two");
        }
    }
}

#[test]
fn a_screen_that_never_comes_leaves_the_spawn_as_it_was() {
    let home = Home::new();
    home.start("one", &[]);
    home.end("p1");
    let before = record(&home);
    let refused = home.refusal(&["attach", "--tui", "p1", "--program", "no-such-program"]);
    assert!(refused.contains("no-such-program"), "{refused}");
    assert_eq!(record(&home), before);
    let mut chat = Chat::start(&home, &OPEN);
    chat.enter("exit 0");
    assert!(chat.next.wait().unwrap().success());
    assert_eq!(record(&home), before);
}

/// Meridian can't hold a CLI's own screen to a sandbox, and an ACP agent has none.
#[test]
fn a_spawn_that_has_no_screen_to_open_says_so() {
    let home = Home::new();
    home.start("one", &[]);
    let session = home.end("p1").native_id.unwrap();
    // An agent, though it asks for its own spawn.
    let mut chat = Chat::start(&home, &FAKE);
    let own = home.show("c1").native_id.unwrap();
    assert_ne!(own, session);
    let asks = serde_json::from_value(json!({
        "op": "chat_start", "resume": "p1", "args": [], "terminal": {"kind": "plain"},
    }));
    let answer = format!("{:?}", chat.ask(&own, &asks.unwrap()));
    assert!(
        answer.contains("only a person may start a chat"),
        "{answer}"
    );
    chat.exit();
    // As a journal says it of one that had it.
    home.kill_daemon();
    let journal = String::from_utf8(record(&home)).unwrap();
    for (from, to, why) in [
        (
            r#""harness":"fake""#,
            r#""harness":"acp""#,
            "has no screen of its own",
        ),
        (
            r#""sandbox":"default""#,
            r#""sandbox":"read-only""#,
            "is held to the \"read-only\" sandbox",
        ),
    ] {
        assert!(journal.contains(from), "{journal}");
        std::fs::write(home.journal("p1"), journal.replace(from, to)).unwrap();
        home.delete_index();
        let refused = home.refusal(&["attach", "--tui", "p1"]);
        assert!(
            refused.contains(why) && refused.contains("meridian-next attach"),
            "{refused}"
        );
        home.kill_daemon();
    }
}

/// Its TUI is a client of a server, which the daemon starts, and which asks what the conversation goes by.
#[test]
fn a_codex_spawn_opens_with_its_history_and_its_own_name() {
    let home = Home::new();
    home.define_agent(home.work.path(), "Say RUBY.");
    let begin = ["spawn", "--bg", "--harness", "codex", "--program", CODEX[3]];
    home.run(&[&begin[..], &["--agent", "probe", "--prompt", "go"]].concat());
    let id = home.end("p1").native_id.unwrap();
    let before = record(&home);
    let (mut codex, shown) = Codex::start(&home, &OPEN);
    assert_eq!(shown, id);
    // What its agent starts is the spawn's.
    let start = ["spawn", "--bg", "--harness", "fake", "--prompt", "hello"];
    assert_eq!(
        codex.meridian("shell", &id, &start),
        ("p2".to_owned(), true)
    );
    assert_eq!(home.end("p2").parent.as_deref(), Some("p1"));
    codex.chat.exit();
    assert_eq!(record(&home), before);
    assert!(home.end("c1").native_id.is_none());
    let report = home.run(&["spawn", "--continue", "p1", "--prompt", "on"]);
    assert!(report.contains("Say RUBY."), "{report}");
}
