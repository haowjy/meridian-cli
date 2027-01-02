//! `attach --tui`: a person goes on with a spawn's conversation in the screen of its own CLI.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use chats::{CODEX, Chat, Codex, FAKE};
use home::{Home, output_of, said_by, text};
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
    // The window has no conversation to receive a first prompt of its own.
    let refused = home.refusal(&["--continue", "p1", "-p", "two"]);
    assert!(refused.contains("spawn --continue p1"), "{refused}");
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
    let refused = home.refusal(&["spawn", "--from", "c1", "--prompt", "x"]);
    assert!(refused.contains("`--from p1` starts from"), "{refused}");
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
    home.wait_until("p1", |it| {
        it.status == Status::Waiting && it.waiting_for == ["p2"]
    });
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
    let _person = home.attend("p1");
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
    assert!(chat.end().success());
    assert_eq!(record(&home), before);
}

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
        "op": "chat.start", "resume": "p1", "args": [], "terminal": {"kind": "plain"},
    }));
    let answer = format!("{:?}", chat.ask(&own, &asks.unwrap()));
    assert!(
        answer.contains("only a person may start a chat"),
        "{answer}"
    );
    chat.exit();
    // As a journal says it of one that had it. Nothing tells where that keeps its conversations.
    let store = json!(home.show("p1").native_store.unwrap());
    home.kill_daemon();
    let journal = String::from_utf8(record(&home)).unwrap();
    let (from, to) = (r#""harness":"fake""#, r#""harness":"acp""#);
    assert!(journal.contains(from), "{journal}");
    let journal = journal.replace(from, to);
    let journal = journal.replace(&format!(r#""native_store":{store},"#), "");
    std::fs::write(home.journal("p1"), journal).unwrap();
    home.delete_index();
    let refused = home.refusal(&["attach", "--tui", "p1"]);
    assert!(
        refused.contains("has no screen of its own") && refused.contains("meridian-next attach"),
        "{refused}"
    );
}

/// Its TUI is a client of a server, which the daemon starts, and which asks what the conversation goes by.
#[test]
fn a_codex_spawn_opens_with_its_history_and_its_own_name() {
    let home = Home::new();
    let agent = "---\nsubagents: [other]\n---\nSay RUBY.";
    home.define_agent(home.work.path(), agent);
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
/// The TUI is started for that conversation, so it goes by what this start was made with, as `spawn --continue` would. One that is only
/// opened in a window keeps what it holds.
#[test]
fn a_spawn_opens_with_its_agents_instructions_of_today() {
    let home = Home::new();
    let define = |text: &str| home.define_agent(home.work.path(), text);
    let reload = || home.run(&["config", "reload", "--force"]);
    let with_agent = ["--agent", "probe", "--prompt", "go"];
    let told = |file: String| -> Value {
        let kept = std::fs::read(home.root.path().join(file)).unwrap();
        serde_json::from_slice::<Value>(&kept).unwrap()["told"].take()
    };

    define("Say RUBY.");
    let begin = ["spawn", "--bg", "--harness", "codex", "--program", CODEX[3]];
    home.run(&[&begin[..], &with_agent].concat());
    let id = home.end("p1").native_id.unwrap();
    let has = || told(format!("{id}.history")).as_str().unwrap().to_owned();
    define("Say COBALT.");
    reload();
    let (codex, _) = Codex::start(&home, &OPEN);
    assert!(has().contains("Say COBALT."), "{}", has());
    // It was read for a chat, in which an agent may start spawns whatever its profile leaves out.
    let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
    assert!(
        journal.contains(r#""limits":{"may_spawn":true"#),
        "{journal}"
    );
    codex.chat.exit();
    // Its own last start was with the first ones.
    let (mut other, _) = Codex::start(&home, &CODEX);
    other.resume(&id);
    assert!(has().contains("Say COBALT."), "{}", has());
    // A copy that is made there goes on with the same.
    let asked = other.ask("", "thread/fork", json!({ "threadId": id }));
    let copy = other.answer(&asked)["thread"]["id"].take();
    let copy = copy.as_str().unwrap().to_owned();
    let copied = home.wait_until("c2", |it| {
        it.moved_to.as_deref().is_some_and(|it| it != "p1")
    });
    let copied = copied.moved_to.unwrap();
    other.chat.exit();
    let (again, shown) = Codex::start(&home, &["--continue", &copied]);
    assert_eq!(shown, copy);
    again.chat.exit();
    let of_copy = told(format!("{copy}.history"));
    assert!(
        of_copy.as_str().unwrap().contains("Say COBALT."),
        "{of_copy}"
    );
    define("");
    reload();
    Codex::start(&home, &OPEN).0.chat.exit();
    assert!(!has().contains("Say "), "{}", has());

    // The stand-in runs no spawn as OpenCode, so the journal of another says that it was one.
    define("Say RUBY.");
    let begin = ["spawn", "--bg", "--harness", "fake", "--program", CODEX[3]];
    let store = home.work.path().join("store");
    let mut begin = home.command(&[&begin[..], &with_agent].concat());
    assert!(said_by(begin.env("FAKE_HOME", &store)).status.success());
    let id = home.end("p2").native_id.unwrap();
    home.kill_daemon();
    let journal = std::fs::read_to_string(home.journal("p2")).unwrap();
    let journal = journal.replace(r#""harness":"fake""#, r#""harness":"opencode""#);
    std::fs::write(home.journal("p2"), journal).unwrap();
    home.delete_index();
    let session = json!({ "id": id, "told": "Say RUBY.", "time": {} });
    let file = home.root.path().join(format!("{id}.session"));
    std::fs::write(file, session.to_string()).unwrap();
    for text in ["Say COBALT.", ""] {
        define(text);
        reload();
        let mut open = home.command(&["attach", "--tui", "p2"]);
        open.env("OPENCODE_DB", &store);
        let chat = Chat::start_with(open);
        let told = told(format!("{id}.session"));
        let told = told.as_str().unwrap_or_default();
        assert_eq!(
            (told.contains("COBALT"), told.contains("RUBY")),
            (!text.is_empty(), false),
            "{told}"
        );
        chat.exit();
    }
}
