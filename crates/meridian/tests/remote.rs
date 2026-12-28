//! What one machine asks of another: real daemons at a real hub, with spawns of a fake agent.

#[path = "support/home.rs"]
mod home;
#[path = "support/machines.rs"]
mod machines;
#[path = "support/hub.rs"]
mod serving;

use home::{Home, LIMIT, kill, text};
use machines::{Relay, machine};
use meridian::limits::{Claim, Origin, Who};
use meridian::wire::{ClientRequest, ClientResponse, Status};
use serde_json::{Value, json};
use serving::Hub;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

impl Home {
    fn start(&self, prompt: &str, agent: &[&str]) -> String {
        let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
        args.extend(["--prompt", prompt]);
        args.extend(agent.iter().flat_map(|arg| ["--arg", arg]));
        self.run(&args)
    }

    /// Its answer, once it says something.
    fn start_long(&self) -> String {
        let handle = self.start("one", &["--hold-ms", "600000"]);
        self.wait_until(&handle, |it| !it.unfinished_text.is_empty());
        handle
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.run(&[args, &["--json"]].concat())).unwrap()
    }

    /// The code and the message of a refusal.
    fn error(&self, args: &[&str]) -> (String, String) {
        error_of(&self.output(&[args, &["--json"]].concat()))
    }

    fn configure(&self, hub: &str) {
        let path = self.file("config.toml");
        let config = std::fs::read_to_string(&path).unwrap();
        let (before, after) = config.split_once("[hub]\n").unwrap();
        let after: Vec<_> = after
            .lines()
            .filter(|it| !it.starts_with("remote_"))
            .collect();
        let config = format!("{before}[hub]\n{hub}\n{}\n", after.join("\n"));
        std::fs::write(&path, config).unwrap();
        // By itself it is read within a moment.
        self.run(&["config", "reload"]);
    }

    fn wait_for_journal(&self, handle: &str, words: &str) {
        let begun = Instant::now();
        while !std::fs::read_to_string(self.journal(handle))
            .unwrap()
            .contains(words)
        {
            assert!(begun.elapsed() < LIMIT, "{words} never came");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn error_of(output: &Output) -> (String, String) {
    let answer = text(&output.stdout);
    let answer: Value = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{answer}"));
    let word = |name: &str| {
        let word = answer["error"][name].as_str();
        word.unwrap_or_else(|| panic!("{answer}")).to_owned()
    };
    (word("code"), word("message"))
}

/// Two that trust each other.
fn two(hub: &Hub) -> [Home; 2] {
    let both = ["laptop", "desk"].map(machine);
    both.iter().for_each(|it| drop(it.join(hub)));
    let [laptop, desk] = &both;
    laptop.trust(desk);
    desk.trust(laptop);
    both
}

#[test]
fn a_person_asks_another_machine_what_they_ask_here() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    // Each has a spawn of this name, and only one of them is meant.
    for (here, there) in [(&laptop, "desk"), (&desk, "laptop")] {
        assert_eq!(here.start_long(), "p1", "{there}");
    }
    let everyone = [(&laptop, &desk, "desk"), (&desk, &laptop, "laptop")];
    for (here, there, name) in everyone {
        let p1 = format!("{name}/p1");
        for (args, says) in [
            (vec!["spawn", "show", &p1], &p1),
            (vec!["spawn", "show", "p1", "--machine", name], &p1),
            (vec!["spawn", "show", &format!("{}/p1", there.id())], &p1),
            // This machine by its own name.
            (
                vec!["spawn", "show", "p1", "--machine", &here.id()],
                &"p1".to_owned(),
            ),
        ] {
            let shown = here.json(&args);
            assert_eq!(shown["handle"], **says, "{args:?}");
            let machine = says.contains('/').then_some(name);
            assert_eq!(shown["machine"], json!(machine), "{args:?}");
        }
        let shown = here.run(&["spawn", "show", &p1]);
        assert!(
            shown.contains(&format!("On {name}, as are the files")),
            "{shown}"
        );

        // It joins what runs, as the same words of that machine's own owner would.
        let sent = here.json(&["message", &p1, "two"]);
        let expected = json!({"handle": p1, "message": "p1-a2", "assignment": "p1-a1", "joined": true, "note": false});
        for (field, value) in expected.as_object().unwrap() {
            if field != "message" && field != "assignment" {
                assert_eq!(sent[field], *value, "{sent}");
            }
        }
        // The one that sent it is called so on both sides.
        let last = here.json(&["spawn", "show", &p1])["last_message"]["from"].take();
        assert_eq!(last, "owner");
        let last = there.json(&["spawn", "show", "p1"])["last_message"]["from"].take();
        let own = if name == "desk" { "laptop" } else { "desk" };
        assert_eq!(last, format!("{own}/owner"));

        let args = ["spawn", "wait", &p1, "--timeout", "0", "--json"];
        let waited = here.output(&args);
        assert_eq!(waited.status.code(), Some(3), "{waited:?}");
        let ended = here.json_whatever(&["spawn", "cancel", &p1]);
        assert_eq!(
            (&ended["handle"], &ended["status"]),
            (&json!(p1), &json!("cancelled"))
        );
        // And only that one.
        assert_eq!(there.show("p1").status, Status::Cancelled);
        if name == "desk" {
            assert_eq!(here.show("p1").status, Status::Running);
        }
    }

    let (code, message) = laptop.error(&["message", "desk/p1", "three"]);
    assert_eq!(code, "invalid_request");
    assert!(
        message.starts_with("desk answers: desk/p1 has ended"),
        "{message}"
    );
    let (code, message) = laptop.error(&["spawn", "show", "desk/p9"]);
    assert_eq!(code, "not_found");
    assert!(message.contains("desk/p9"), "{message}");

    // What is wrong with a name is known here.
    let (_, message) = laptop.error(&["spawn", "show", "other/p1"]);
    assert!(
        message.contains("no machine other is trusted here"),
        "{message}"
    );
    let (_, message) = laptop.error(&["spawn", "show", "laptop/p1", "--machine", "desk"]);
    assert!(message.contains("name two machines"), "{message}");
    // By its name and its ID it is one.
    laptop.run(&["spawn", "show", "desk/p1", "--machine", &desk.id()]);

    // What makes no sense there yet.
    let spawn = [
        "spawn",
        "--harness",
        "fake",
        "--prompt",
        "x",
        "--machine",
        "desk",
    ];
    let again = ["spawn", "--continue", "desk/p1", "--prompt", "x"];
    let machine = ["--machine", "desk"];
    for args in [
        &spawn[..],
        &again,
        &[&["work", "list"][..], &machine].concat(),
        &[&["standing"][..], &machine].concat(),
        &[&["config", "show"][..], &machine].concat(),
        &[&["config", "reload"][..], &machine].concat(),
    ] {
        let (code, message) = laptop.error(args);
        assert_eq!(code, "not_remote", "{args:?}");
        assert!(message.contains("Run it on desk"), "{message}");
    }
    assert_eq!(
        desk.json(&["spawn", "list"])["spawns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for args in [&["--machine", "desk"][..], &["schema", "--machine", "desk"]] {
        assert_eq!(laptop.output(args).status.code(), Some(2), "{args:?}");
    }
}

impl Home {
    /// Also of a command that says with its exit code that it went otherwise.
    fn json_whatever(&self, args: &[&str]) -> Value {
        let output = self.output(&[args, &["--json"]].concat());
        serde_json::from_str(&text(&output.stdout)).unwrap()
    }
}

/// A directory in the project that every machine here has.
fn shared(home: &Home) -> PathBuf {
    let directory = home.work.path().join("shared");
    std::fs::create_dir_all(directory.join(".git")).unwrap();
    let id = "[project]\nid = \"both\"\n";
    std::fs::write(directory.join("meridian.toml"), id).unwrap();
    directory
}

fn within(home: &Home, directory: &Path, args: &[&str]) -> String {
    let output = home.command(args).current_dir(directory).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    text(&output.stdout)
}

#[test]
fn a_list_of_another_machine_has_its_spawns_of_the_same_project() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    desk.start("elsewhere", &[]);
    desk.end("p1");
    let (here, there) = (shared(&laptop), shared(&desk));
    let mut args = vec!["spawn", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", "ours", "--desc", "for both"]);
    within(&desk, &there, &args);

    let list = ["spawn", "list", "--machine", "desk", "--json"];
    let list: Value = serde_json::from_str(&within(&laptop, &here, &list)).unwrap();
    let row = &list["spawns"][0];
    assert_eq!(list["spawns"].as_array().unwrap().len(), 1, "{list}");
    assert_eq!(
        (&row["handle"], &row["spawn_id"]),
        (&json!("desk/p2"), &json!("desk/p2"))
    );
    assert_eq!(
        (&list["machine"], &list["project_name"]),
        (&json!("desk"), &json!("shared"))
    );
    let all = laptop.json(&[
        "spawn",
        "list",
        "--machine",
        "desk",
        "--global",
        "--view",
        "all",
    ]);
    assert_eq!(all["spawns"].as_array().unwrap().len(), 2, "{all}");
    // A directory says nothing there.
    let (_, message) = laptop.error(&["spawn", "list", "--machine", "desk"]);
    assert!(
        message.contains("--global lists what desk has"),
        "{message}"
    );
}

/// What `live` says, asked until it is so. It may have been too early for the other machine's answer.
fn live(home: &Home, directory: &Path, args: &[&str], check: impl Fn(&Value) -> bool) -> Value {
    let args = [&["live"], args, &["--json"]].concat();
    let begun = Instant::now();
    loop {
        let list = serde_json::from_str(&within(home, directory, &args)).unwrap();
        if check(&list) {
            return list;
        }
        assert!(begun.elapsed() < LIMIT, "{args:?}: {list}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn handles(list: &Value) -> Vec<&str> {
    let rows = list["spawns"].as_array().unwrap().iter();
    rows.map(|it| it["handle"].as_str().unwrap()).collect()
}

#[test]
fn live_has_what_trusted_machines_run_and_says_how_old_that_is() {
    let mut hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let (here, there) = (shared(&laptop), shared(&desk));
    let start = |home: &Home, directory: &Path| {
        let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
        args.extend(["--prompt", "x", "--arg", "--hold-ms", "--arg", "600000"]);
        within(home, directory, &args)
    };
    assert_eq!(start(&laptop, &here), "p1");
    assert_eq!(start(&desk, &there), "p1");
    // Of a project whose ID is that machine's own.
    assert_eq!(start(&desk, desk.work.path()), "p2");

    let any = |_: &Value| true;
    let both = live(&laptop, &here, &["--refresh"], any);
    assert_eq!(handles(&both), ["p1", "desk/p1"], "{both}");
    let row = &both["spawns"][1];
    assert_eq!(
        (&row["machine"], &row["machine_presence"]),
        (&json!("desk"), &json!("online"))
    );
    assert!(row["cache_age_seconds"].is_u64(), "{row}");
    let shown = laptop.json(&["spawn", "show", handles(&both)[1]]);
    assert_eq!(shown["machine"], "desk");
    for (args, expected) in [
        (&["--local"][..], &["p1"][..]),
        (&["--machine", "laptop"], &["p1"]),
        (&["--machine", "desk", "--refresh"], &["desk/p1"]),
        (&["--global", "--local"], &["p1"]),
        (
            &["--global", "--refresh", "--machine", "desk"],
            &["desk/p2", "desk/p1"],
        ),
    ] {
        let list = live(&laptop, &here, args, any);
        assert_eq!(handles(&list), expected, "{args:?}");
    }
    let unshared = live(&laptop, laptop.work.path(), &[], any);
    assert_eq!(unshared["problems"][0]["code"], "project_not_shared");
    assert!(handles(&unshared).is_empty(), "{unshared}");

    // What was heard stays when the daemon does not, and is never taken for how it is now.
    let cache = laptop.file("hub/cache.json");
    let begun = Instant::now();
    while !cache.exists() {
        assert!(begun.elapsed() < LIMIT, "nothing was saved");
        std::thread::sleep(Duration::from_millis(50));
    }
    hub.kill();
    laptop.run(&["daemon", "stop"]);
    let away = live(&laptop, &here, &[], any);
    assert_eq!(handles(&away), ["p1", "desk/p1"], "{away}");
    assert_eq!(away["spawns"][1]["machine_presence"], "unknown");
    assert_eq!(away["problems"][0]["code"], "hub_not_connected");
    let table = within(&laptop, &here, &["live"]);
    assert!(table.contains("unknown, was running"), "{table}");
    for damaged in [r#"{"v":1,"machines":{"#, r#"{"v":99,"machines":{}}"#] {
        laptop.run(&["daemon", "stop"]);
        std::fs::write(&cache, damaged).unwrap();
        assert_eq!(handles(&live(&laptop, &here, &[], any)), ["p1"]);
    }

    hub.restart();
    laptop.output(&["hub", "reconnect"]);
    let is_there = |list: &Value| handles(list).len() == 2;
    live(&laptop, &here, &["--refresh"], is_there);
    laptop.hub(&["trust", "--remove", "desk"]);
    let alone = live(&laptop, &here, &[], any);
    assert_eq!(handles(&alone), ["p1"], "{alone}");
    assert!(!std::fs::read_to_string(&cache).is_ok_and(|it| it.contains("desk")));
    laptop.run(&["hub", "leave"]);
    let alone = live(&laptop, &here, &[], any);
    assert_eq!((alone.get("other_machines"), cache.exists()), (None, false));
}

#[test]
fn attach_shows_another_machines_spawn_and_passes_on_what_is_typed() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    desk.start("one", &["--permission", "--hold-ms", "300"]);
    let asking = desk.wait_until("p1", |it| !it.permissions.is_empty());
    let mut attach = laptop.command(&["attach", "desk/p1"]);
    let attach = attach.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut attach = attach.stderr(Stdio::piped()).spawn().unwrap();
    let mut typed = attach.stdin.take().unwrap();
    // The other daemon goes away in between, and the next one goes on from the last line.
    desk.kill_daemon();
    desk.until(&["status"], |it| it["connection"] == "connected");
    writeln!(typed, "/allow {}", asking.permissions[0].id).unwrap();
    drop(typed);
    let output = attach.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(text(&output.stdout).contains("echo: one"), "{output:?}");

    desk.start("two", &["--hold-ms", "600000"]);
    desk.wait_until("p2", |it| !it.unfinished_text.is_empty());
    let mut attach = laptop.command(&["attach", "desk/p2"]);
    let attach = attach.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut attach = attach.stderr(Stdio::piped()).spawn().unwrap();
    writeln!(attach.stdin.take().unwrap(), "/interrupt").unwrap();
    let output = attach.wait_with_output().unwrap();
    assert!(text(&output.stderr).contains("desk/p2"), "{output:?}");
    assert_eq!(desk.end("p2").reason.as_deref(), Some("interrupted"));
}

#[test]
fn an_agent_looks_and_sends_notes_and_nobody_takes_it_for_another_of_its_name() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    desk.start_long();
    // It is p1 at home, as is the one it writes to.
    let meridian = |args: &[&str]| json!(args).to_string();
    let commands = [
        meridian(&["message", "desk/p1", "hello", "--json"]),
        meridian(&["spawn", "show", "desk/p1", "--json"]),
        meridian(&["spawn", "cancel", "desk/p1", "--json"]),
        meridian(&["spawn", "done", "desk/p1", "--json"]),
    ];
    let agent: Vec<_> = commands
        .iter()
        .flat_map(|it| ["--run-meridian", it])
        .collect();
    laptop.start("one", &agent);
    let report = laptop.end("p1").report;
    let answers: Vec<Value> = report
        .lines()
        .filter_map(|it| serde_json::from_str(&it[it.find('{')?..]).ok())
        .collect();
    let [sent, shown, cancelled, done] = &answers[..] else {
        panic!("{report}");
    };
    assert_eq!(
        (&sent["note"], &sent["handle"]),
        (&json!(true), &json!("desk/p1"))
    );
    assert_eq!(shown["last_message"]["from"], "p1", "{shown}");
    for refused in [cancelled, done] {
        assert_eq!(refused["error"]["code"], "refused", "{refused}");
        let message = refused["error"]["message"].as_str().unwrap();
        // This daemon says so, before it asks the other.
        assert_eq!(message, "desk/p1 isn't one of your spawns");
    }
    let state = desk.show("p1");
    assert_eq!(state.status, Status::Running);
    assert_eq!(state.last_message.unwrap().from, "laptop/p1");
    let journal = std::fs::read_to_string(desk.journal("p1")).unwrap();
    for words in [
        "Message from laptop/p1. That is another agent, not your user. It is on another machine",
        "meridian message laptop/p1 <text>",
    ] {
        assert!(journal.contains(words), "{words}: {journal}");
    }
    let journal = std::fs::read_to_string(laptop.journal("p1")).unwrap();
    assert!(
        journal.contains("desk/p1 isn't one of your spawns"),
        "{journal}"
    );

    // A key is its caller's alone: p1 of the desk and p1 of the laptop may both use this one.
    let note = |text: &str| ClientRequest::Message {
        handle: "p1".to_owned(),
        text: text.to_owned(),
        may_join: true,
        env: Vec::new(),
    };
    let sent = |answer| match answer {
        ClientResponse::Accepted(accepted) => accepted.message,
        other => panic!("{other:?}"),
    };
    let first = sent(desk.ask(Claim::Owner, Some("k"), note("a")));
    let theirs = |text| laptop.ask_of(Some("desk"), Origin::owner(), Some("k"), note(text));
    let second = sent(theirs("b"));
    assert_ne!(first, second);
    assert_eq!(sent(theirs("b")), second);
    // Nor does a client here speak for one of another machine.
    let claimed = desk.ask(Claim::Elsewhere(Who::Owner), None, note("c"));
    assert!(matches!(&claimed, ClientResponse::Error { code: Some(it), .. } if it == "refused"));
}

#[test]
fn what_others_may_do_is_as_the_owner_has_it_now() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    desk.start_long();
    let show = ["spawn", "show", "desk/p1"];
    let changes = [
        &["message", "desk/p1", "x"][..],
        &["spawn", "cancel", "desk/p1"],
    ];
    desk.configure("remote_access = \"read-only\"");
    laptop.run(&show);
    for args in changes {
        assert_eq!(laptop.error(args).0, "remote_policy_denied", "{args:?}");
    }
    // It waits while the owner changes that, and is given nothing at the end.
    let args = ["spawn", "wait", "desk/p1", "--json"];
    let mut waiting = laptop.command(&args);
    let waiting = waiting.stdout(Stdio::piped()).stderr(Stdio::piped());
    let waiting = waiting.spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    desk.configure("remote_access = \"off\"");
    for args in [&show[..], changes[0], changes[1]] {
        assert_eq!(laptop.error(args).0, "remote_policy_denied", "{args:?}");
    }
    assert_eq!(desk.show("p1").status, Status::Running);
    desk.output(&["spawn", "cancel", "p1"]);
    let waited = error_of(&waiting.wait_with_output().unwrap());
    assert_eq!(waited.0, "remote_policy_denied");

    // What a fake agent runs in counts as the widest.
    desk.start_long();
    desk.configure("remote_sandbox_ceiling = \"workspace-write\"");
    let (code, message) = laptop.error(&["message", "desk/p2", "x"]);
    assert_eq!(code, "refused");
    assert!(message.contains("hub.remote_sandbox_ceiling"), "{message}");
    laptop.run(&["spawn", "show", "desk/p2"]);
    // Ending one gives nobody anything.
    let ended = laptop.json_whatever(&["spawn", "cancel", "desk/p2"]);
    assert_eq!(ended["status"], "cancelled");
}

#[test]
fn a_sandbox_never_asks_as_an_owner() {
    let hub = Hub::start();
    let [sandbox, desk] = ["box", "desk"].map(machine);
    std::fs::write(sandbox.file("config.toml"), "[hub]\nkind = \"sandbox\"\n").unwrap();
    let token = hub.token(&["--kind", "sandbox"]);
    sandbox.join_with(&hub.url(), &token);
    desk.join(&hub);
    sandbox.trust(&desk);
    desk.trust(&sandbox);
    desk.start_long();
    for args in [
        &["spawn", "show", "desk/p1"][..],
        &["message", "desk/p1", "x"],
    ] {
        assert_eq!(sandbox.error(args).0, "remote_policy_denied", "{args:?}");
    }
    let note = json!(["message", "desk/p1", "from a sandbox"]).to_string();
    sandbox.start("one", &["--run-meridian", &note]);
    sandbox.end("p1");
    desk.wait_for_journal("p1", "from a sandbox");
    assert_eq!(desk.show("p1").last_message.unwrap().from, "box/p1");
}

#[test]
fn whoever_loses_its_trust_gets_no_answer_any_more() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    desk.start_long();
    let mut waiting = laptop.command(&["spawn", "wait", "desk/p1", "--json"]);
    let waiting = waiting.stdout(Stdio::piped()).stderr(Stdio::piped());
    let waiting = waiting.spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    desk.hub(&["trust", "--remove", "laptop"]);
    let begun = Instant::now();
    let (code, message) = error_of(&waiting.wait_with_output().unwrap());
    assert_eq!(code, "machine_unreachable", "{message}");
    assert!(begun.elapsed() < Duration::from_secs(5), "{begun:?}");
    assert_eq!(
        laptop.error(&["message", "desk/p1", "x"]).0,
        "machine_unreachable"
    );
    // The other way round it is over as well.
    laptop.hub(&["trust", "--remove", "desk"]);
    let (_, message) = laptop.error(&["message", "desk/p1", "x"]);
    assert!(
        message.contains("no machine desk is trusted here"),
        "{message}"
    );
}

/// What is killed while a request is on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Killed {
    Nothing,
    Hub,
    There,
    Here,
}

/// At every step between this machine and the hub, of a note and of its answer.
#[test]
fn a_note_arrives_once_or_its_sender_learns_that_nobody_knows() {
    let tests = [Killed::Nothing, Killed::Hub, Killed::There, Killed::Here];
    let tests = tests.map(|it| std::thread::spawn(move || kill_at_each_step(it)));
    // All of them, so that each cleans up after itself.
    let ended: Vec<_> = tests.into_iter().map(|it| it.join()).collect();
    let lost_answers: usize = ended.into_iter().map(|it| it.unwrap()).sum();
    assert!(lost_answers > 0);
}

/// How many notes arrived whose sender couldn't know it.
fn kill_at_each_step(killed: Killed) -> usize {
    let mut hub = Hub::start();
    let relay = Relay::start(&hub, usize::MAX);
    let [laptop, desk] = ["laptop", "desk"].map(machine);
    laptop.join_with(&relay.url, &hub.token(&[]));
    desk.join(&hub);
    laptop.trust(&desk);
    desk.trust(&laptop);
    desk.start_long();
    let desk_id = desk.id();
    let mut outcomes = [0; 3];
    let (mut step, mut rounds) = (0, 0);
    loop {
        rounds += 1;
        for home in [&laptop, &desk] {
            // At once, instead of when it is next tried.
            if home.status()["connection"] != "connected" {
                home.output(&["hub", "reconnect"]);
            }
            home.until(&["status"], |it| it["connection"] == "connected");
        }
        laptop.sees(&desk_id, |it| it["presence"] == "online");
        let words = format!("note {rounds}.");
        relay.let_pass(step);
        let mut send = laptop.command(&["message", "desk/p1", &words, "--json"]);
        let send = send.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut send = send.spawn().unwrap();
        let begun = Instant::now();
        let is_done = loop {
            if relay.held.recv_timeout(Duration::from_millis(5)).is_ok() {
                break false;
            }
            if send.try_wait().unwrap().is_some() {
                break true;
            }
            assert!(
                begun.elapsed() < LIMIT,
                "{killed:?}: it hangs at step {step}"
            );
        };
        if !is_done {
            match killed {
                Killed::Nothing => {}
                Killed::Hub => hub.restart(),
                Killed::There => desk.kill_daemon(),
                Killed::Here => kill(laptop.daemon()),
            }
        }
        relay.let_all_pass();
        relay.cut();
        let output = send.wait_with_output().unwrap();
        let journal = std::fs::read_to_string(desk.journal("p1")).unwrap();
        let arrived = journal.matches(&words).count();
        if output.status.success() {
            assert_eq!(arrived, 1, "{killed:?} at step {step}: {output:?}");
            outcomes[0] += 1;
        } else {
            let (code, message) = error_of(&output);
            // Every other one is from before anything was sent.
            let most = usize::from(code == "outcome_unknown");
            assert!(
                arrived <= most,
                "{killed:?} at step {step}: {code}: {message}"
            );
            if code == "outcome_unknown" {
                assert!(
                    message.contains("meridian-next spawn show desk/p1"),
                    "{message}"
                );
                outcomes[1 + arrived] += 1;
            }
        }
        if is_done {
            assert!(output.status.success(), "{output:?}");
            // How much makes a piece differs from time to time, so the one with the answer may have been missed.
            if outcomes[2] > 0 || rounds > 40 {
                break;
            }
            step = step.saturating_sub(5);
        } else {
            step += 1;
        }
    }
    println!(
        "[REMOTE] {killed:?}: answered, unknown and not there, unknown and there: {outcomes:?}"
    );
    outcomes[2]
}
