//! A message to a session that has ended or is cold names those that carry its work on.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/machines.rs"]
mod machines;
#[allow(dead_code, reason = "no hub is lost here")]
#[path = "support/hub.rs"]
mod serving;
#[path = "support/spawning.rs"]
mod spawning;

use chats::{CLAUDE, CODEX, Chat, Codex, FAKE};
use home::{Home, TestDir, handle_in, text};
use machines::trusting;
use serde_json::{Value, json};
use serving::Hub;
use spawning::{AGENT, nested, spawn, wait_for};
use std::time::Duration;

/// Everything here is cold after a second.
const COLD: &str = "[idle]\nttl_seconds = 1\nmin_warm_tokens = 10\n";
/// It works until it is told to stop.
const WORKS: [&str; 2] = ["--hold-ms", "600000"];

fn is_cold_soon(home: &Home) {
    std::fs::write(home.work.path().join("meridian.toml"), COLD).unwrap();
}

/// What becomes of a message, as JSON, and whether it was taken or is held.
#[track_caller]
fn message(home: &Home, args: &[&str]) -> (Value, bool) {
    let output = home.output(&[&["message"], args, &["--json"]].concat());
    let answer = serde_json::from_slice(&output.stdout);
    let answer = answer.unwrap_or_else(|_| panic!("{output:?}"));
    (answer, output.status.success())
}

/// Each with its relation, how far it is, and whether it takes messages.
fn named(answer: &Value) -> Vec<(&str, &str, u64, bool)> {
    let successors = answer["successors"].as_array().into_iter().flatten();
    let each = successors.map(|it| {
        (
            it["handle"].as_str().unwrap(),
            it["relation"].as_str().unwrap(),
            it["hops"].as_u64().unwrap(),
            it["live"].as_bool().unwrap(),
        )
    });
    each.collect()
}

/// A chat on a screen.
struct Lead {
    chat: Chat,
    handle: String,
    session: String,
}

impl Lead {
    fn new(home: &Home, args: &[&str]) -> Self {
        let before = home.every_thread();
        let chat = Chat::start(home, &[&FAKE[..], args].concat());
        let mut after = home.every_thread();
        after.retain(|it| !before.contains(it));
        let handle = handle_in(&after[0]);
        let session = home.show(&handle).native_id.unwrap();
        let mut lead = Self {
            chat,
            handle,
            session,
        };
        lead.rests();
        lead
    }

    /// Its conversation has had nothing to do for a minute.
    fn rests(&mut self) {
        self.chat.turn_to(&self.session);
        self.chat.follow(&self.session);
        self.is_ready("w1");
    }

    fn is_ready(&mut self, word: &str) {
        let since = std::time::UNIX_EPOCH.elapsed().unwrap() - Duration::from_secs(60);
        self.chat.say(
            json!({"say": "ready", "id": word, "native_id": self.session,
            "since_ms": since.as_millis() as u64, "context_tokens": 100}),
        );
        let of_none = format!("{}.none", self.handle);
        self.chat.say(json!({"say": "arrived", "offer": of_none}));
        assert_eq!(self.chat.told()["answer"], "settled");
    }
}

fn from<'a>(source: &'a str, agent: &[&'a str]) -> Vec<&'a str> {
    [&spawn("go on", agent)[..], &["--from", source]].concat()
}

/// It works on until the test ends.
fn goes_on(home: &Home, source: &str) -> String {
    let handle = home.run(&from(source, &WORKS));
    works(home, &handle);
    handle
}

fn works(home: &Home, handle: &str) {
    home.wait_until(handle, |it| !it.unfinished_text.is_empty());
}

fn over(home: &Home, args: &[&str]) -> String {
    let handle = home.run(args);
    home.end(&handle);
    handle
}

#[test]
fn a_cold_chat_whose_work_goes_on_elsewhere_gets_nothing_by_itself() {
    let home = Home::new();
    is_cold_soon(&home);
    let mut lead = Lead::new(&home, &[]);
    let c1 = lead.handle.clone();
    let held = |words: &str| {
        let (answer, is_held) = message(&home, &[&c1, words]);
        assert!(
            is_held && answer["because"] == "cold" && answer["refused"] == false,
            "{answer}"
        );
        assert!(answer.get("command").is_none() && answer.get("successors").is_none());
    };
    held("nobody else has it");

    let ended = over(&home, &from(&c1, &[]));
    held("it went no further");

    let next = goes_on(&home, &c1);
    let (answer, is_held) = message(&home, &[&c1, "who has it?"]);
    assert!(!is_held && answer["refused"] == true, "{answer}");
    assert_eq!(
        named(&answer),
        [(next.as_str(), "from", 1, true),],
        "{ended} is over"
    );

    let of_next = &answer["successors"][0];
    assert_eq!(
        of_next["command"],
        format!("meridian-next message {next} <text>")
    );
    assert_eq!(
        (&of_next["kind"], &of_next["status"]),
        (&json!("spawn"), &json!("running"))
    );

    // Its person's next prompt brings what is held, and not what was refused.
    let kept: Vec<_> = home
        .show(&c1)
        .held
        .iter()
        .map(|it| (it.id.clone(), it.goes_along))
        .collect();
    let id = |number: u32| format!("h{number}");
    assert_eq!(kept, [(id(1), true), (id(2), true), (id(3), false)]);
    assert_eq!(
        answer["wake_command"],
        "meridian-next message c1 --wake --held h3"
    );
    // This one is meant, whoever else has its work.
    let (answer, is_held) = message(&home, &[&c1, "--wake", "--held", "h3"]);
    assert!(is_held && answer["because"] == "in_chat", "{answer}");
    let offer = lead.chat.told();
    let given = offer["text"].as_str().unwrap();
    for words in ["nobody else has it", "went no further", "who has it?"] {
        assert!(given.contains(words), "{words}: {given}");
    }
    lead.chat.exit();
}

#[test]
fn a_chat_that_has_a_turn_or_is_warm_is_asked_itself() {
    let home = Home::new();
    let mut lead = Lead::new(&home, &[]);
    goes_on(&home, "c1");
    let (answer, is_held) = message(&home, &["c1", "warm"]);
    assert!(is_held && answer["because"] == "in_chat", "{answer}");
    assert!(answer.get("successors").is_none());
    is_cold_soon(&home);
    home.run(&["config", "reload"]);
    let prompt = json!({"say": "prompt", "id": "w2", "native_id": lead.session});
    lead.chat.say(prompt);
    let (answer, is_held) = message(&home, &["c1", "at work"]);
    assert!(is_held && answer["because"] == "in_chat", "{answer}");
    lead.chat.exit();
}

/// The text of what a person reads, once with a session that goes on and once with none.
#[test]
fn an_ended_chat_names_where_its_work_went() {
    let home = Home::new();
    let lead = Lead::new(&home, &[]);
    lead.chat.exit();
    let refused = home.refusal(&["message", "c1", "hello"]);
    assert!(refused.contains("They continue it with `meridian-next --continue c1`"));
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert_eq!(answer["error"]["code"], "not_running", "{answer}");
    assert!(answer.get("successors").is_none() && answer.get("command").is_none());

    let first = over(&home, &from("c1", &[]));
    let last = over(&home, &from(&first, &[]));
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert_eq!(named(&answer), [(last.as_str(), "from", 2, false)]);
    assert_eq!(answer["successors"][0]["status"], "succeeded");
    assert_eq!(answer["successors"][0]["command"], Value::Null);
    assert!(answer.get("command").is_none(), "{answer}");
    let output = home.output(&["message", "c1", "hello"]);
    assert_eq!(
        text(&output.stdout),
        format!(
            "Not sent: c1 is a person's chat, and isn't open now. They continue it with `meridian-next --continue c1`.\n\
             Its work went on elsewhere, and that is over too:\n  \
               {last}  succeeded  (started from it)\n\
             To read how it stands: meridian-next spawn show {last}\n\
             To go on with it: meridian-next spawn --from {last} --agent <agent> --prompt <text>"
        )
    );

    let next = goes_on(&home, &last);
    // Whichever daemon looks, and from whatever index.
    home.kill_daemon();
    home.delete_index();
    let output = home.output(&["message", "c1", "hello"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        text(&output.stdout),
        format!(
            "Not sent: c1 is a person's chat, and isn't open now.\n\
             Its work goes on in:\n  \
               {next}  running  (started from it)\n\
             To send it there: meridian-next message {next} <text>\n\
             For other work that has to know c1's: meridian-next spawn --from c1 --agent <agent> --prompt <text>"
        )
    );
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert_eq!(named(&answer), [(next.as_str(), "from", 3, true)]);
    assert_eq!(
        answer["command"],
        format!("meridian-next message {next} <text>")
    );
    assert_eq!(
        answer["alternative_command"],
        "meridian-next spawn --from c1 --agent <agent> --prompt <text>"
    );
    assert!(!answer.to_string().contains("go on\""), "no task is in it");
}

#[test]
fn neither_a_helper_nor_the_sender_is_named() {
    let home = Home::new();
    Lead::new(&home, &[]).chat.exit();
    // It has a helper that knows the chat too, and one of that one's.
    let below = json!(from("c1", &WORKS)).to_string();
    let helper = json!(from(
        "c1",
        &["--run-meridian", &below, "--hold-ms", "600000"]
    ))
    .to_string();
    let next = home.run(&from(
        "c1",
        &["--run-meridian", &helper, "--hold-ms", "600000"],
    ));

    for handle in [&next, "p2", "p3"] {
        wait_for(|| home.journal(handle).exists());
        works(&home, handle);
    }
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert_eq!(named(&answer), [(next.as_str(), "from", 1, true)]);
    // What went on from a helper is there on its own.
    let of_helper = goes_on(&home, "p3");
    let (answer, _) = message(&home, &["c1", "hello"]);
    let mut all = named(&answer);
    all.sort_unstable();
    assert_eq!(all.len(), 1, "p3 runs, so it says itself what became of it");
    let (answer, _) = message(&home, &["p3", "--wake", "x"]);
    assert_eq!(answer["joined"], true);
    home.cancel("p3");
    let (answer, _) = message(&home, &["c1", "hello"]);
    let mut all = named(&answer);
    all.sort_unstable();
    assert_eq!(
        all,
        [
            (next.as_str(), "from", 1, true),
            (&of_helper, "from", 2, true)
        ]
    );

    let note = json!(["message", "c1", "hello", "--json"]).to_string();
    let asks = over(&home, &from("c1", &["--run-meridian", &note]));
    let report = home.show(&asks).report;
    let answer: Value = serde_json::from_str(
        report
            .lines()
            .find_map(|it| it.find(r#"{""#).map(|at| &it[at..]))
            .unwrap(),
    )
    .unwrap();
    assert!(named(&answer).len() == 2, "{answer}");
    assert!(named(&answer).iter().all(|it| it.0 != asks), "{answer}");
    let command = answer["successors"][0]["command"].as_str().unwrap();
    assert!(command.starts_with("meridian message "), "{command}");
}

#[test]
fn a_spawn_names_them_too_whether_it_wakes_or_not() {
    let home = Home::new();
    let first = over(&home, &spawn("one", &[]));
    let next = goes_on(&home, &first);
    let output = home.output(&["message", &first, "warm"]);
    let said = text(&output.stdout);
    assert!(
        output.status.success()
            && said.contains(&format!("Note: {first} isn't the only one with this work."))
            && said.contains(&format!("\n  {next}  running"))
            && !said.contains("message "),
        "{said}"
    );
    home.end(&first);
    is_cold_soon(&home);
    home.run(&["config", "reload"]);
    std::thread::sleep(Duration::from_millis(1100));
    let (answer, is_taken) = message(&home, &[&first, "cold"]);
    assert!(!is_taken && answer["refused"] == true, "{answer}");
    assert_eq!(named(&answer), [(next.as_str(), "from", 1, true)]);
    let output = home.output(&["message", &first, "again"]);
    let said = text(&output.stdout);
    let last = format!(
        "\nOnly if {first} itself is meant: meridian-next message {first} --wake --held h2"
    );
    assert!(
        said.ends_with(&last) && output.status.code() == Some(1),
        "{said}"
    );
    let (_, is_woken) = message(&home, &[&first, "--wake", "--held", "h1"]);
    assert!(is_woken);
    home.wait_until(&first, |it| it.report.contains("cold") && it.ended);
    home.cancel(&next);
    std::thread::sleep(Duration::from_millis(1100));
    let (answer, _) = message(&home, &[&first, "whom now?"]);
    assert_eq!(named(&answer), [(next.as_str(), "from", 1, false)]);
    assert_eq!(answer["successors"][0]["status"], "cancelled");
    // It was stopped, so nothing goes on with it by itself.
    let (answer, _) = message(&home, &[&next, "hello"]);
    let why = answer["error"]["message"].as_str().unwrap();
    assert_eq!(answer["error"]["code"], "not_running");
    assert!(why.ends_with("only with --wake"), "{why}");
    let after = goes_on(&home, &next);
    let (answer, _) = message(&home, &[&next, "hello"]);
    let why = answer["error"]["message"].as_str().unwrap();
    assert_eq!(why, format!("{next} was cancelled"));
    assert_eq!(named(&answer), [(after.as_str(), "from", 1, true)]);
    // Who takes a spawn over knows that already.
    let joined = home.output(&["spawn", "--continue", &after, "--prompt", "x", "--bg"]);
    let said = text(&joined.stderr);
    assert!(
        joined.status.success() && !said.contains("goes on in"),
        "{said}"
    );
}

#[test]
fn a_person_who_goes_on_in_the_same_tui_leaves_an_edge_and_one_who_goes_back_doesnt() {
    let home = Home::new();
    let mut chat = Chat::start(&home, &CLAUDE);
    let first = home.show("c1").native_id.unwrap();
    chat.go_to("older");
    assert_eq!(home.show("c2").moved_from, None);
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert!(answer.get("successors").is_none(), "{answer}");
    chat.clear("newer");
    assert_eq!(home.show("c3").moved_from.as_deref(), Some("c2"));
    let (answer, _) = message(&home, &["c2", "hello"]);
    // Nothing follows this conversation, but its chat is open.
    assert_eq!(named(&answer), [("c3", "moved", 1, true)]);
    assert_eq!(answer["successors"][0]["kind"], "primary");
    // Back in the first one, which begins the last.
    chat.go_to(&first);
    chat.clear("last");
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert_eq!(named(&answer), [("c4", "moved", 1, true)]);
    chat.exit();

    let (mut codex, _) = Codex::start(&home, &CODEX);
    let c5 = home.show("c5").native_id.unwrap();
    let b = codex.open("", json!({}));
    home.wait_until("c5", |it| it.moved_to.is_some());
    assert_eq!(home.show("c6").moved_from.as_deref(), Some("c5"));
    codex.resume(&c5);
    home.wait_until("c5", |it| it.moved_to.is_none());
    codex.resume(&b);
    home.wait_until("c5", |it| it.moved_to.is_some());
    assert_eq!(home.show("c5").moved_from, None);
    codex.chat.exit();
}

/// It has a task of its own, and was told that the work stays where it is.
#[test]
fn a_fork_keeps_nothing_from_an_open_chat_and_is_named_once_that_is_over() {
    let home = Home::new();
    is_cold_soon(&home);
    let gate = home.work.path().join("gate");
    std::fs::write(&gate, "").unwrap();
    // The fork goes on with this too, and the gate is open for one alone.
    let first = over(
        &home,
        &spawn("one", &["--hold-until", gate.to_str().unwrap()]),
    );
    let session = home.show(&first).native_id.unwrap();
    let fork = home.run(&["spawn", "--bg", "--fork", &first, "--prompt", "aside"]);
    works(&home, &fork);
    let mut lead = Lead {
        chat: Chat::start(&home, &["attach", "--tui", &first, "--arg", "--tui"]),
        handle: first.clone(),
        session,
    };
    lead.rests();
    let (answer, is_held) = message(&home, &[&first, "hello"]);
    assert!(is_held && answer["because"] == "cold", "{answer}");
    assert!(answer.get("successors").is_none(), "{answer}");
    lead.chat.exit();

    let next = goes_on(&home, &first);
    let (answer, _) = message(&home, &[&first, "hello"]);
    let mut all = named(&answer);
    all.sort_unstable();
    assert_eq!(
        all,
        [(fork.as_str(), "fork", 1, true), (&next, "from", 1, true)]
    );
    // Nobody can say which of several is meant.
    let start = format!("meridian-next spawn --from {first} --agent <agent> --prompt <text>");
    assert_eq!(answer["command"], json!(start));
    assert_eq!(answer["alternative_command"], Value::Null);
    home.cancel(&next);
    let said = text(&home.output(&["message", &first, "hello"]).stdout);
    let heading = "\nIt was forked, and this goes on:\n";
    assert!(
        said.contains(heading) && said.contains("(a fork, with a task of its own)"),
        "{said}"
    );
}

/// The window of `attach --tui` is not the spawn's work, and what its person begins after that is.
#[test]
fn a_chat_that_shows_a_spawn_says_whose_conversation_it_is() {
    let home = Home::new();
    is_cold_soon(&home);
    let p1 = over(&home, &spawn("one", &[]));
    let mut chat = Chat::start(&home, &["attach", "--tui", &p1, "--arg", "--tui"]);
    let (answer, _) = message(&home, &["c1", "hello"]);
    let why = answer["error"]["message"].as_str().unwrap();
    assert!(why.contains("`meridian-next message p1 <text>`"), "{why}");
    assert!(answer.get("successors").is_none(), "{answer}");
    let (answer, is_held) = message(&home, &[&p1, "hello"]);
    assert!(is_held && answer["refused"] == false, "{answer}");

    chat.begin("own");
    assert_eq!(home.show("c1").moved_from.as_deref(), Some("p1"));
    std::thread::sleep(Duration::from_millis(1100));
    let (answer, is_held) = message(&home, &[&p1, "hello"]);
    assert!(!is_held, "{answer}");
    assert_eq!(named(&answer), [("c1", "moved", 1, true)]);
    chat.exit();
}

/// A chat that nobody can write to is named, but not as one to send to.
#[test]
fn nobody_is_sent_to_a_chat_that_takes_nothing() {
    let home = Home::new();
    is_cold_soon(&home);
    let lead = Lead::new(&home, &[]);
    let next = Lead::new(&home, &["--from", "c1"]);
    assert_eq!(home.show("c2").from_threads, ["c1"]);
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert_eq!(named(&answer), [("c2", "from", 1, true)]);
    assert_eq!(
        (
            &answer["successors"][0]["status"],
            &answer["successors"][0]["idle"]
        ),
        (&json!("idle"), &json!("cold"))
    );
    let mut twice = Lead::new(&home, &[]);
    twice.chat.turn_to(&next.session);
    let (answer, is_held) = message(&home, &["c1", "hello"]);
    assert!(is_held && answer.get("successors").is_none(), "{answer}");
    lead.chat.exit();
    let (answer, _) = message(&home, &["c1", "hello"]);
    assert_eq!(named(&answer), [("c2", "from", 1, false)]);
    twice.chat.exit();
    next.chat.exit();
}

#[test]
fn work_that_goes_on_in_another_project_is_found() {
    let elsewhere = TestDir::new("mn-work-");
    let home = Home::new();
    std::fs::write(
        elsewhere.path().join("meridian.toml"),
        "[project]\nid = 'other'\n",
    )
    .unwrap();
    let first = over(&home, &spawn("one", &[]));
    home.cancel(&first);
    let args = [&from(&first, &WORKS)[..]].concat();
    let next = home.run_in(elsewhere.path(), &args);
    let journal = home
        .state()
        .join(format!("projects/other/threads/{next}/journal.jsonl"));
    assert!(journal.is_file());
    let (answer, _) = message(&home, &[&first, "hello"]);
    assert_eq!(named(&answer), [(next.as_str(), "from", 1, true)]);
}

#[test]
fn each_machine_names_what_it_has_and_nobody_waits() {
    let hub = Hub::start();
    let [laptop, desk] = trusting(&hub);
    for home in [&laptop, &desk] {
        let path = home.work.path().join("meridian.toml");
        std::fs::write(path, "[project]\nid = 'both'\n").unwrap();
    }
    let on_desk = over(&desk, &spawn("one", &[]));
    let there = format!("desk/{on_desk}");
    let (answer, _) = message(&laptop, &[&there, "hello"]);
    assert_eq!(answer["error"]["code"], "not_running", "{answer}");
    assert!(answer.get("successors").is_none());

    let on_its_own = goes_on(&desk, &on_desk);
    let how = ["--harness", "fake", "--program", AGENT];
    let args = [
        &["spawn", "--bg", "--prompt", "go on", "--from", &there],
        &how[..],
        &["--arg", "--hold-ms", "--arg", "600000"],
    ];
    let here = laptop.run(&args.concat());
    works(&laptop, &here);
    let (answer, _) = message(&laptop, &[&there, "hello"]);
    let mut all = named(&answer);
    all.sort_unstable();
    let its_own = format!("desk/{on_its_own}");
    assert_eq!(
        all,
        [
            (its_own.as_str(), "from", 1, true),
            (&here, "from", 1, true)
        ]
    );
    // There nobody knows of ours.
    let (answer, _) = message(&desk, &[&on_desk, "hello"]);
    assert_eq!(named(&answer), [(on_its_own.as_str(), "from", 1, true)]);

    // One that ran there for this machine, by its name here.
    let ran = laptop.run(&[&spawn("two", &[])[..], &["--machine", "desk"]].concat());
    laptop.end(&ran);
    let after = goes_on(&laptop, &ran);
    let (answer, _) = message(&laptop, &[&ran, "hello"]);
    assert_eq!(named(&answer), [(after.as_str(), "from", 1, true)]);
    assert_eq!(answer["error"]["code"], "not_running");
    drop(hub);
    let (answer, _) = message(&laptop, &[&ran, "hello"]);
    assert_eq!(named(&answer), [(after.as_str(), "from", 1, true)]);
}

/// Its machine doesn't know of the spawn here, so the answer is still that the message is held.
#[test]
fn a_message_that_another_machine_holds_is_not_to_be_sent_again() {
    let hub = Hub::start();
    let [laptop, desk] = trusting(&hub);
    let mut lead = Lead::new(&desk, &[]);
    let how = ["--harness", "fake", "--program", AGENT];
    let start = ["spawn", "--bg", "--prompt", "go on", "--from", "desk/c1"];
    let works_on = ["--arg", "--hold-ms", "--arg", "600000"];
    let here = laptop.run(&[&start[..], &how, &works_on].concat());
    works(&laptop, &here);
    let (answer, is_held) = message(&laptop, &["desk/c1", "warm"]);
    assert!(is_held && answer["because"] == "in_chat", "{answer}");
    assert!(answer.get("successors").is_none(), "{answer}");

    is_cold_soon(&desk);
    desk.run(&["config", "reload"]);
    let given = lead.chat.told()["offer"].take();
    lead.chat.say(json!({"say": "arrived", "offer": given}));
    assert_eq!(lead.chat.told()["answer"], "settled");
    lead.is_ready("w2");
    let (answer, is_held) = message(&laptop, &["desk/c1", "cold"]);
    assert!(is_held && answer["refused"] == false, "{answer}");
    assert_eq!(answer["because"], "cold", "{answer}");
    assert_eq!(named(&answer), [(here.as_str(), "from", 1, true)]);
    assert!(!answer.to_string().contains("command"), "{answer}");
    let said = laptop.run(&["message", "desk/c1", "cold too"]);
    assert!(
        said.starts_with("Held for desk/c1 ")
            && said.contains("\nNote: desk/c1 isn't the only one with this work.")
            && said.contains(&format!("\n  {here}  running  (started from it)"))
            && !said.contains("meridian-next "),
        "{said}"
    );
    lead.chat.exit();

    // What desk says of a chat that isn't open fits what is known here.
    let (answer, _) = message(&laptop, &["desk/c1", "closed"]);
    assert_eq!(
        answer["command"],
        format!("meridian-next message {here} <text>")
    );
    assert!(!answer.to_string().contains("--continue"), "{answer}");
    laptop.cancel(&here);
    let said = text(&laptop.output(&["message", "desk/c1", "closed"]).stdout);
    assert!(
        said.contains("They continue it there with `meridian-next --continue <handle>`"),
        "{said}"
    );
}

#[test]
fn what_is_wrong_with_a_successor_keeps_no_message_back() {
    let elsewhere = TestDir::new("mn-work-");
    let home = Home::new();
    let config = elsewhere.path().join("meridian.toml");
    std::fs::write(&config, "[project]\nid = 'other'\n").unwrap();
    let first = over(&home, &spawn("one", &[]));
    // It is idle until its own spawn has ended.
    let child = nested("a part", &WORKS);
    let next = home.run_in(elsewhere.path(), &from(&first, &["--run-meridian", &child]));
    home.wait_until(&next, |it| !it.waiting_for.is_empty());
    std::fs::write(&config, "[project\n").unwrap();
    home.kill_daemon();
    let (answer, is_taken) = message(&home, &[&first, "wake up"]);
    assert!(is_taken, "{answer}");
    assert_eq!(named(&answer), [(next.as_str(), "from", 1, true)]);
    assert_eq!(answer["successors"][0]["idle"], Value::Null);
    home.end(&first);

    home.kill_daemon();
    let journal = home
        .state()
        .join(format!("projects/other/threads/{next}/journal.jsonl"));
    let saved = std::fs::read(&journal).unwrap();
    let tried = std::panic::catch_unwind(|| {
        std::fs::write(&journal, "{}\n{}\n").unwrap();
        message(&home, &[&first, "once more"])
    });
    // Recover the live successor from the restored journal: the daemon that saw it damaged
    // couldn't start supervising it, and teardown has to be able to cancel it.
    std::fs::write(journal, saved).unwrap();
    home.run(&["daemon", "stop"]);
    let (answer, is_taken) = match tried {
        Ok(result) => result,
        Err(problem) => std::panic::resume_unwind(problem),
    };
    assert!(is_taken && answer.get("successors").is_none(), "{answer}");
}

#[test]
fn what_is_suggested_works_where_the_sender_is() {
    let hub = Hub::start();
    let [laptop, desk] = trusting(&hub);
    // This one has nothing to do with it.
    over(&laptop, &spawn("other work", &[]));
    let p1 = over(&desk, &spawn("one", &[]));
    let next = goes_on(&desk, &p1);
    for args in [
        &[&p1[..], "hello", "--machine", "desk"][..],
        &["desk/p1", "hello"],
    ] {
        let (answer, _) = message(&laptop, args);
        assert_eq!(
            [&answer["command"], &answer["alternative_command"]],
            [
                &json!(format!("meridian-next message desk/{next} <text>")),
                &json!("meridian-next spawn --from desk/p1 --agent <agent> --prompt <text>")
            ]
        );
        let said = text(&laptop.output(&[&["message"], args].concat()).stdout);
        assert!(said.contains(" --from desk/p1 "), "{said}");
    }
}
