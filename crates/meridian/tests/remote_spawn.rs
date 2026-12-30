//! A spawn that one machine starts on another: two real daemons at a real hub, and a fake agent. What can go wrong
//! between them is in `specs/remote_spawn.qnt`.

#[path = "support/by_hand.rs"]
mod by_hand;
#[path = "remote_spawn/by_the_start.rs"]
mod by_the_start;
#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/machines.rs"]
mod machines;
#[path = "remote_spawn/one_side.rs"]
mod one_side;
#[path = "support/hub.rs"]
mod serving;
#[cfg(unix)]
#[expect(dead_code, reason = "these tests need less of it")]
#[path = "support/terminal.rs"]
mod terminal;
#[path = "remote_spawn/what_is_known.rs"]
mod what_is_known;

use home::{Home, LIMIT, first_log, handle_in, kill, output_of, shim_of, text};
use machines::{Relay, machine, trusting, until};
use meridian::wire::Status;
use serde_json::{Value, json};
use serving::Hub;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");
const DESK: [&str; 2] = ["--machine", "desk"];
const LONG: [&str; 2] = ["--hold-ms", "600000"];

/// The arguments of a start on desk.
fn start<'a>(prompt: &'a str, agent: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["spawn", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", prompt]);
    args.extend(DESK);
    args.extend(agent.iter().flat_map(|arg| ["--arg", arg]));
    args
}

impl Home {
    /// The project that both machines have. Commands run in it from here on.
    fn share(&self) {
        let file = self.work.path().join("meridian.toml");
        std::fs::write(file, "[project]\nid = \"both\"\n").unwrap();
    }

    fn shared(&self, handle: &str) -> PathBuf {
        let project = self.state().join("projects/both/threads");
        project.join(handle).join("journal.jsonl")
    }

    fn said(&self, handle: &str) -> String {
        std::fs::read_to_string(self.shared(handle)).unwrap_or_default()
    }

    /// Returns once desk has it, and it says something there.
    fn start_long(&self, desk: &Home) -> [String; 2] {
        let handle = self.run(&[&start("one", &LONG)[..], &["--bg"]].concat());
        let there = self.show(&handle).runs_on.unwrap().handle.unwrap();
        let there = there.strip_prefix("desk/").unwrap().to_owned();
        desk.wait_until(&there, |it| !it.unfinished_text.is_empty());
        [handle, there]
    }

    fn wait_for(&self, handle: &str, words: &str) {
        until(words, || self.said(handle).contains(words));
    }

    fn in_background(&self, args: &[&str]) -> Child {
        let mut command = self.command(args);
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().unwrap()
    }

    fn spawns(&self) -> usize {
        let list = self.json(&[
            "spawn", "list", "--global", "--view", "all", "--limit", "999",
        ]);
        list["spawns"].as_array().unwrap().len()
    }
}

fn count(text: &str, words: &str) -> usize {
    text.matches(words).count()
}

/// Two that trust each other, with the same project, which desk has worked in.
fn two(hub: &Hub) -> [Home; 2] {
    let both = trusting(hub);
    both.iter().for_each(Home::share);
    zero(&both[1]);
    both
}

/// From its first spawn on a machine knows where the project is.
fn zero(home: &Home) {
    let args = ["spawn", "--harness", "fake", "--program", AGENT];
    home.run(&[&args[..], &["--prompt", "zero"]].concat());
}

/// An agent may name no program, so this one has to be where the machine looks for a harness's own.
fn install_agent(home: &Home) {
    let name = std::path::Path::new(AGENT).file_name().unwrap();
    home::put_program(AGENT.as_ref(), &home.file("bin").join(name));
}

#[test]
fn a_limited_session_names_no_program_for_another_machine() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let answer = laptop.as_limited(&start("one", &[]), &[]);
    assert!(answer.contains("no program and no arguments"), "{answer}");
    assert_eq!((laptop.spawns(), desk.spawns()), (0, 1));
}

/// Held to where it works, and able to write there.
fn limited_one(home: &Home) {
    let project = home.work.path();
    home.define_agent(project, "Help.");
    home.hold_agent(project, Some("workspace-write"));
    let args = ["spawn", "--agent", "helper", "--harness", "fake"];
    home.run(&[&args[..], &["--prompt", "limited"]].concat());
    home.hold_agent(project, None);
}

/// An agent can write its project's file, and with another project's ID there it would be given that one's directory.
#[test]
fn a_project_with_another_id_is_what_its_owner_says_it_is() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    desk.project_of("aaa");
    install_agent(&desk);
    let limited = || {
        let start = ["spawn", "--harness", "fake", "--prompt", "one"];
        laptop.as_limited(&[&start[..], &DESK].concat(), &[])
    };
    // It is of the released Meridian, and may have written the ID itself.
    let unknown = limited();
    assert!(
        unknown.contains("isn't one that the user has confirmed"),
        "{unknown}"
    );
    laptop.confirm(laptop.work.path(), None);
    // It gets that far.
    let known = limited();
    assert!(known.contains("desk answers: "), "{known}");
    let rename = |home: &Home, id: &str| {
        let file = home.work.path().join("meridian.toml");
        std::fs::write(file, format!("[project]\nid = \"{id}\"\n")).unwrap();
        std::thread::sleep(Duration::from_secs(1));
    };
    rename(&laptop, "aaa");
    laptop.as_limited(&["config", "reload", "--force"], &[]);
    let renamed = limited();
    assert!(
        renamed.contains("An agent may have written that"),
        "{renamed}"
    );
    let by_owner = laptop.output(&start("one", &[]));
    let warned = text(&by_owner.stderr);
    assert!(
        by_owner.status.success() && warned.contains("has changed: it is `aaa` now"),
        "{by_owner:?}"
    );
    laptop.confirm(laptop.work.path(), None);
    let known = limited();
    assert!(known.contains("desk answers: "), "{known}");

    // And over there, where another machine asks for a project by its ID.
    rename(&laptop, "bbb");
    rename(&desk, "bbb");
    limited_one(&desk);
    rename(&laptop, "ccc");
    rename(&desk, "ccc");
    zero(&desk);
    let answer = || text(&laptop.output(&start("one", &[])).stderr);
    let nowhere = answer();
    assert!(
        nowhere.contains("`meridian-next config confirm` in it"),
        "{nowhere}"
    );
    desk.confirm(desk.work.path(), None);
    let found = laptop.output(&start("one", &[]));
    assert!(found.status.success(), "{found:?}");
}

/// Its files are its owner's to look at, and there is where that is done.
#[test]
fn a_machine_starts_without_the_variables_that_its_own_user_has_not_seen() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    for (home, value) in [(&laptop, "of-laptop"), (&desk, "of-desk")] {
        let file = home.work.path().join("meridian.toml");
        let text = format!("[project]\nid = \"both\"\n[env]\nAPI = \"{value}\"\n");
        std::fs::write(file, text).unwrap();
    }
    std::thread::sleep(Duration::from_secs(1));
    let (show, none) = match cfg!(windows) {
        true => ("echo api=%API%.", "api=%API%."),
        false => ("echo api=$API.", "api=."),
    };
    let start = start("one", &["--run-shell", show]);
    let there = laptop.output(&start);
    let said = text(&there.stderr);
    assert!(text(&there.stdout).contains(none), "{there:?}");
    let place = desk.work.path().canonicalize().unwrap();
    let place = meridian_engine::plain_path(&place);
    for part in [
        "API",
        "`meridian-next config confirm` in",
        place.to_str().unwrap(),
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("of-desk"), "{said}");
    // Those of the file here have nothing to do with it, though nobody has looked at them either.
    assert!(
        !said.contains(laptop.work.path().to_str().unwrap()),
        "{said}"
    );
    #[cfg(unix)]
    {
        let (done, shown) = terminal::Terminal::run(laptop.command(&start)).end();
        assert!(done && !shown.contains("Type yes or no"), "{shown}");
    }
    desk.confirm(desk.work.path(), Some(true));
    let there = laptop.output(&start);
    assert!(text(&there.stdout).contains("api=of-desk."), "{there:?}");
    assert!(!text(&there.stderr).contains("config confirm"), "{there:?}");
}

/// The ID says which project it is there.
#[cfg(unix)]
#[test]
fn a_person_is_asked_about_a_changed_id_before_it_goes_to_another_machine() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    limited_one(&laptop);
    desk.project_of("aaa");
    let file = laptop.work.path().join("meridian.toml");
    std::fs::write(file, "[project]\nid = \"aaa\"\n").unwrap();
    std::thread::sleep(Duration::from_secs(1));
    // The directory there says all, so the ID isn't sent.
    let place = desk.work.path().canonicalize().unwrap();
    let start = start("one", &[]);
    let there = [&start[..], &["--task-dir", place.to_str().unwrap()]].concat();
    let (done, shown) = terminal::Terminal::run(laptop.command(&there)).end();
    assert!(done && !shown.contains("Type yes or no"), "{shown}");
    let mut at = terminal::Terminal::run(laptop.command(&["config", "confirm"]));
    at.sees("", "Type yes or no");
    at.enter("no");
    let (done, shown) = at.end();
    assert!(
        done && shown.contains("no other machine starts anything here by it"),
        "{shown}"
    );
    assert!(!shown.contains("profile"), "{shown}");
    let started = laptop.spawns();
    for (answer, goes) in [("no", false), ("yes", true)] {
        let mut at = terminal::Terminal::run(laptop.command(&start));
        let shown = at.sees("", "Type yes or no");
        assert!(
            shown.contains("`[project] id` in meridian.toml: \"aaa\", was \"both\""),
            "{shown}"
        );
        at.enter(answer);
        let (done, shown) = at.end();
        assert!(done == goes, "{shown}");
        assert_eq!(laptop.spawns(), started + usize::from(goes));
    }
    let (done, shown) = terminal::Terminal::run(laptop.command(&start)).end();
    assert!(done && !shown.contains("Type yes or no"), "{shown}");
}

/// None but the owner's own could have written it.
#[test]
fn an_id_asks_nothing_where_no_limited_agent_has_worked() {
    let hub = Hub::start();
    let both = trusting(&hub);
    let [laptop, desk] = &both;
    for id in ["aaa", "bbb"] {
        for home in &both {
            let file = home.work.path().join("meridian.toml");
            std::fs::write(file, format!("[project]\nid = \"{id}\"\n")).unwrap();
            std::thread::sleep(Duration::from_secs(1));
            zero(home);
        }
        let found = laptop.output(&start("one", &[]));
        let said = text(&found.stderr);
        assert!(
            found.status.success() && !said.contains("project.id"),
            "{said}"
        );
    }
    for home in [laptop, desk] {
        assert!(!home.state().join("confirmed.json").exists());
    }
}

/// So can one that works where there was none, or below that.
#[test]
fn an_id_that_comes_after_a_limited_agent_has_worked_there_is_its_owners_to_confirm() {
    let hub = Hub::start();
    let [laptop, desk] = trusting(&hub);
    install_agent(&desk);
    for home in [&laptop, &desk] {
        std::fs::write(home.work.path().join("meridian.toml"), "").unwrap();
        limited_one(home);
        home.share();
        std::thread::sleep(Duration::from_secs(1));
        // The owner may not have seen it.
        zero(home);
    }
    let limited = || {
        let start = ["spawn", "--harness", "fake", "--prompt", "one"];
        laptop.as_limited(&[&start[..], &DESK].concat(), &[])
    };
    let refused = limited();
    assert!(
        refused.contains("An agent may have written that"),
        "{refused}"
    );
    laptop.confirm(laptop.work.path(), None);
    let there = limited();
    assert!(
        there.contains("desk answers: ") && there.contains("config confirm"),
        "{there}"
    );
    desk.confirm(desk.work.path(), None);
    let known = limited();
    assert!(!known.contains("config confirm"), "{known}");

    let below = laptop.work.path().join("below");
    std::fs::create_dir(&below).unwrap();
    std::fs::write(below.join("meridian.toml"), "[project]\nid = \"aaa\"\n").unwrap();
    desk.project_of("aaa");
    let warned = text(&laptop.output_in(&below, &start("one", &[])).stderr);
    assert!(
        warned.contains("isn't one that the user has confirmed"),
        "{warned}"
    );
}

/// The machine that it runs on asks its own Mars, by its own files.
#[test]
fn no_agent_starts_there_by_what_nobody_there_has_confirmed() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    install_agent(&desk);
    let project = desk.work.path();
    limited_one(&laptop);
    limited_one(&desk);
    // Where a login shell finds it.
    let start = [
        "spawn",
        "--agent",
        "helper",
        "--harness",
        "fake",
        "--prompt",
        "one",
    ];
    let start = [&start[..], &DESK].concat();
    let overlay = "[agents.helper]\nsandbox = 'danger-full-access'\n";
    std::fs::write(project.join("mars.toml"), overlay).unwrap();
    let before = desk.spawns();
    for refused in [
        text(&laptop.output(&start).stderr),
        laptop.as_limited(&start, &[]),
    ] {
        assert!(refused.contains("mars.toml (it is new)"), "{refused}");
    }
    assert_eq!(desk.spawns(), before);
    desk.confirm(desk.work.path(), None);
    let asked = text(&laptop.output(&start).stderr);
    assert!(!asked.contains("mars.toml"), "{asked}");
}

#[test]
fn a_person_starts_a_spawn_on_another_machine_and_gets_its_report() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let output = laptop.output(&start("one", &["--show-env"]));
    assert!(output.status.success(), "{output:?}");
    let report = text(&output.stdout);
    assert!(report.contains("echo: one"), "{report}");
    let shown = laptop.json(&["spawn", "show", "p1"]);
    let runs_on = &shown["runs_on"];
    assert_eq!(
        (&runs_on["machine"], &runs_on["handle"], &shown["status"]),
        (&json!("desk"), &json!("desk/p2"), &json!("ok"))
    );
    let shown = laptop.run(&["spawn", "show", "p1"]);
    assert!(shown.contains("Ran on desk as desk/p2"), "{shown}");
    desk.wait_for("p2", "report.taken");
    // It works in the same place of the project there.
    let place = desk.show("p2").task_dir.unwrap();
    assert_eq!(place, desk.work.path().canonicalize().unwrap());
    // An earlier build there starts the CLI in what has this name, and refuses a start without it.
    let sent = laptop.said("p1");
    let sent = sent.split_once("\"spawn\":").unwrap().1;
    assert!(sent.contains("\"cwd\":\"\""), "{sent}");

    // Only desk goes on with it.
    let expected = "On desk: meridian-next spawn --continue p2";
    for args in [
        &["spawn", "--continue", "p1", "--prompt", "x"][..],
        &["message", "p1", "x"],
    ] {
        let (_, message) = laptop.error(args);
        assert!(message.contains(expected), "{message}");
    }
    let expected = "desk: meridian-next attach --tui p2";
    for args in [&["p1"][..], &["desk/p2"], &["p2", "--machine", "desk"]] {
        let refused = laptop.refusal(&[&["attach", "--tui"], args].concat());
        assert!(refused.contains(expected), "{refused}");
    }
    assert_eq!(laptop.json(&["spawn", "show", "p1"])["handle"], "p1");

    // Any directory there, by its path.
    let elsewhere = desk.root.path().canonicalize().unwrap();
    let place = ["--task-dir", elsewhere.to_str().unwrap()];
    laptop.run(&[&start("two", &[])[..], &place].concat());
    assert_eq!(desk.show("p3").task_dir.unwrap(), elsewhere);
    let nowhere = ["--task-dir", "/no/such/place"];
    let (_, message) = laptop.error(&[&start("x", &[])[..], &nowhere].concat());
    let expected = "p3 never started: desk answers: ";
    assert!(
        message.contains(expected) && message.contains(nowhere[1]),
        "{message}"
    );
}

#[test]
fn an_agent_starts_one_by_its_shell_and_by_its_tool_and_waits_for_it() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    for home in [&laptop, &desk] {
        install_agent(home);
    }
    let spawn = |prompt| {
        let args = ["spawn", "--harness", "fake", "--prompt", prompt];
        json!([&args[..], &DESK].concat()).to_string()
    };
    let (by_shell, by_tool) = (spawn("by shell"), spawn("by tool"));
    let named = {
        let mut args: Vec<Value> = serde_json::from_str(&spawn("x")).unwrap();
        args.extend([json!("--program"), json!(AGENT)]);
        json!(args).to_string()
    };
    let mut args = vec![
        "spawn",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "one",
    ];
    for (way, args_of_it) in [
        ("--run-meridian", &by_shell),
        ("--meridian-tool", &by_tool),
        ("--run-meridian", &named),
    ] {
        args.extend(["--arg", way, "--arg", args_of_it]);
    }
    let report = laptop.run(&args);
    for words in ["echo: by shell", "only a person names a program"] {
        assert!(report.contains(words), "{report}");
    }
    let children = laptop.json(&["spawn", "list", "--view", "all"]);
    let children: Vec<_> = children["spawns"].as_array().unwrap().iter().collect();
    let children: Vec<_> = children.iter().filter(|it| it["parent"] == "p1").collect();
    assert_eq!(children.len(), 2, "{children:?}");
    for child in children {
        assert_eq!(child["machine"], "desk", "{child}");
        let state = laptop.end(child["handle"].as_str().unwrap());
        assert_eq!(state.status, Status::Ok);
        assert!(state.report.contains("echo: by "), "{state:?}");
    }
    assert_eq!(desk.show("p2").parent.unwrap(), "laptop/p1");
}

#[test]
fn an_agent_talks_to_its_own_spawn_there_and_sends_notes_to_all_others() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    install_agent(&desk);
    // A person's, on desk: not the agent's either.
    let [_, others] = laptop.start_long(&desk);
    let child = ["spawn", "--bg", "--harness", "fake", "--prompt", "two"];
    let own = [
        &child[..],
        &DESK,
        &["--arg", "--hold-ms", "--arg", "600000"],
    ]
    .concat();
    let commands = [
        json!(own),
        json!(["message", "p3", "more", "--json"]),
        json!(["message", format!("desk/{others}"), "hello", "--json"]),
        json!(["spawn", "cancel", format!("desk/{others}"), "--json"]),
    ]
    .map(|it| it.to_string());
    let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", "one"]);
    for it in &commands {
        args.extend(["--arg", "--run-meridian", "--arg", it]);
    }
    assert_eq!(laptop.run(&args), "p2");
    laptop.wait_until("p2", |it| it.status == Status::Waiting);
    desk.wait_until("p3", |it| it.unfinished_text.contains("more"));
    assert_eq!(desk.show(&others).status, Status::Running);
    // It has said all that it was answered once it no longer waits for its spawn.
    desk.output(&["spawn", "cancel", "p3"]);
    laptop.end("p2");
    let first = laptop.shared("p2").with_file_name("answers");
    let said = std::fs::read_to_string(first.join("1-1.md")).unwrap();
    let answers: Vec<Value> = said
        .lines()
        .filter_map(|it| serde_json::from_str(&it[it.find('{')?..]).ok())
        .collect();
    let [own, others_note, cancelled] = &answers[..] else {
        panic!("{said}");
    };
    assert_eq!(
        (&own["note"], &own["joined"]),
        (&json!(false), &json!(true)),
        "{own}"
    );
    assert_eq!(others_note["note"], true, "{others_note}");
    assert_eq!(cancelled["error"]["code"], "refused", "{cancelled}");
}

impl Home {
    /// Another project of this machine's, which it has worked in.
    fn project_of(&self, id: &str) -> PathBuf {
        let directory = self.file(id).canonicalize().unwrap_or_else(|_| {
            std::fs::create_dir_all(self.file(id)).unwrap();
            self.file(id).canonicalize().unwrap()
        });
        std::fs::write(
            directory.join("meridian.toml"),
            format!("[project]\nid = \"{id}\"\n"),
        )
        .unwrap();
        let zero = ["spawn", "--harness", "fake", "--program", AGENT];
        self.run_in(&directory, &[&zero[..], &["--prompt", "zero"]].concat());
        directory
    }

    /// Where its spawns with these words were started.
    fn places_of(&self, handles: &[&str]) -> Vec<PathBuf> {
        handles
            .iter()
            .map(|it| self.show(it).task_dir.unwrap())
            .collect()
    }
}

/// An agent can write to its project's files, and what they say of the project is nothing to go by for one.
#[test]
fn an_agent_stays_in_the_project_that_it_was_started_in_there_and_back() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    zero(&laptop);
    let (here, there) = (laptop.project_of("aaa"), desk.project_of("aaa"));
    for home in [&laptop, &desk] {
        install_agent(home);
    }
    let start = |machine: &str, prompt: &str| {
        json!([
            "spawn",
            "--harness",
            "fake",
            "--prompt",
            prompt,
            "--machine",
            machine
        ])
    };
    let mut to_desk = start("desk", "there");
    let back = start("laptop", "back").to_string();
    let more = to_desk.as_array_mut().unwrap();
    more.extend(["--arg", "--run-meridian", "--arg", &back].map(|it| json!(it)));
    let to_desk = to_desk.to_string();
    let list = json!(["spawn", "list", "--json"]).to_string();
    let mut args = vec![
        "spawn",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "one",
    ];
    for it in [&to_desk, &list] {
        args.extend(["--arg", "--run-meridian", "--arg", it]);
    }
    laptop.run_in(&here, &args);
    // p4 here is p3 there, and p4 there is p5 here again.
    assert_eq!(laptop.places_of(&["p3", "p5"]), [&*here, &*here]);
    assert_eq!(desk.places_of(&["p3"]), [&*there]);
    // The agent makes its project the other one, where it may not work.
    let both = "[project]\nid = \"both\"\n";
    std::fs::write(here.join("meridian.toml"), both).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let report = laptop.run(&["spawn", "--continue", "p3", "--prompt", "again"]);
    assert_eq!(desk.places_of(&["p5"]), [&*there], "{report}");
    let (_, unknown) = report
        .split_once("## p6: failed, laptop answers: ")
        .expect(&report);
    assert!(
        unknown.starts_with("Meridian doesn't know where this project is"),
        "{report}"
    );
    assert!(report.contains("\"project_id\":\"aaa\""), "{report}");
    assert_eq!((laptop.spawns(), desk.spawns()), (6, 6));
}

#[test]
fn what_an_agent_started_there_ends_with_it() {
    let mut hub = Hub::start();
    let [laptop, desk] = two(&hub);
    install_agent(&desk);
    let child = ["spawn", "--bg", "--harness", "fake", "--prompt", "two"];
    let child = [
        &child[..],
        &DESK,
        &["--arg", "--hold-ms", "--arg", "600000"],
    ]
    .concat();
    let child = json!(child).to_string();
    let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    args.extend([
        "--prompt",
        "one",
        "--arg",
        "--run-meridian",
        "--arg",
        &child,
    ]);
    assert_eq!(laptop.run(&args), "p1");
    // The parent is done and waits for the report of what it started.
    laptop.wait_until("p1", |it| {
        it.status == Status::Waiting && it.waiting_for == ["p2"]
    });
    desk.wait_until("p2", |it| !it.unfinished_text.is_empty());
    hub.kill();
    let cancel = laptop.in_background(&["spawn", "cancel", "p1", "--json"]);
    let waits = laptop.wait_until("p1", |it| {
        it.status == Status::Cancelling && it.waiting_for == ["p2"]
    });
    assert!(!waits.waiting_for.is_empty());
    hub.restart();
    reconnect(&[&laptop, &desk]);
    let output = output_of(cancel);
    let state: Value = serde_json::from_str(&text(&output.stdout)).unwrap();
    assert_eq!(state["status"], "cancelled", "{state}");
    assert_eq!(laptop.show("p2").status, Status::Cancelled);
    assert_eq!(desk.end("p2").status, Status::Cancelled);
}

#[test]
fn what_only_that_machine_can_do_it_does_for_the_spawn_here() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    // Its text so far, a message that joins, and its end.
    let [handle, there] = laptop.start_long(&desk);
    assert_eq!(laptop.show(&handle).unfinished_text, "echo: one");
    let sent = laptop.json(&["message", &handle, "more"]);
    assert_eq!(
        (&sent["handle"], &sent["joined"]),
        (&json!("p1"), &json!(true))
    );
    desk.wait_until(&there, |it| it.unfinished_text.contains("more"));
    let live = laptop.json(&["live", "--refresh"]);
    let rows = live["spawns"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{live}");
    assert_eq!(
        (&rows[0]["handle"], &rows[0]["machine"], &rows[0]["status"]),
        (&json!("p1"), &json!("desk"), &json!("running"))
    );
    assert!(rows[0]["cache_age_seconds"].is_u64(), "{live}");
    let only = laptop.json(&["live", "--refresh", "--machine", "desk"]);
    assert_eq!(only["spawns"][0]["handle"], "p1", "{only}");
    assert_eq!(only["spawns"].as_array().unwrap().len(), 1, "{only}");
    // On desk it is desk's own, and once.
    let own = desk.json(&["live", "--refresh"]);
    let own: Vec<_> = own["spawns"].as_array().unwrap().iter().collect();
    assert_eq!((own.len(), &own[0]["handle"]), (1, &json!("p2")), "{own:?}");

    let mut attach = laptop.command(&["attach", &handle]);
    let attach = attach.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut attach = attach.stderr(Stdio::piped()).spawn().unwrap();
    writeln!(attach.stdin.take().unwrap(), "/interrupt").unwrap();
    output_of(attach);
    let state = laptop.end(&handle);
    assert_eq!(state.reason.as_deref(), Some("interrupted"), "{state:?}");

    let asks = start("two", &["--permission"]);
    let handle = laptop.run(&[&asks[..], &["--bg"]].concat());
    let asking = laptop.wait_until(&handle, |it| !it.permissions.is_empty());
    let mut attach = laptop.command(&["attach", &handle]);
    let attach = attach.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut attach = attach.stderr(Stdio::piped()).spawn().unwrap();
    let id = &asking.permissions[0].id;
    writeln!(attach.stdin.take().unwrap(), "/allow {id}").unwrap();
    output_of(attach);
    assert_eq!(laptop.end(&handle).status, Status::Ok);

    // Without waiting for its own spawn.
    install_agent(&desk);
    let child = ["spawn", "--bg", "--harness", "fake", "--prompt", "three"];
    let child = json!([&child[..], &["--arg", "--hold-ms", "--arg", "600000"]].concat());
    let child = child.to_string();
    let waits = start("four", &["--run-meridian", &child]);
    let handle = laptop.run(&[&waits[..], &["--bg"]].concat());
    laptop.wait_until(&handle, |it| it.waiting_for == ["desk/p5"]);
    laptop.run(&["spawn", "done", &handle]);
    assert_eq!(laptop.end(&handle).status, Status::Ok);
    assert_eq!(desk.end("p5").status, Status::Cancelled);
}

/// Of a spawn of ours, and of one that is desk's own.
#[test]
fn attach_stays_while_the_hub_is_away_and_goes_on_where_it_was() {
    let mut hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let asks = start("ours", &["--permission"]);
    let ours = laptop.run(&[&asks[..], &["--bg"]].concat());
    let own = ["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    let own = desk.run(&[&own[..], &["--prompt", "its own", "--arg", "--permission"]].concat());
    let own = format!("desk/{own}");
    let attached = [(&*ours, "ours"), (&*own, "its own")].map(|(handle, prompt)| {
        let asking = laptop.wait_until(handle, |it| !it.permissions.is_empty());
        let log = laptop.work.path().join(format!("{prompt}.log"));
        let mut command = laptop.command(&["attach", handle]);
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let command = command.stderr(std::fs::File::create(&log).unwrap());
        let child = command.spawn().unwrap();
        let said = move || std::fs::read_to_string(&log).unwrap();
        until("it is shown", || said().contains("it asks to use"));
        (child, said, asking.permissions[0].id.clone(), prompt)
    });
    hub.kill();
    for (_, said, ..) in &attached {
        until("it says so", || said().contains("goes on by itself"));
    }
    // Longer than anything waits for a machine that was there a moment ago.
    std::thread::sleep(Duration::from_secs(8));
    hub.restart();
    for (mut child, said, id, prompt) in attached {
        until("it goes on", || said().contains("connected again"));
        writeln!(child.stdin.take().unwrap(), "/allow {id}").unwrap();
        let output = output_of(child);
        assert!(output.status.success(), "{}", said());
        let shown = String::from_utf8(output.stdout).unwrap();
        assert_eq!(count(&shown, &format!("echo: {prompt}")), 1, "{shown}");
        assert_eq!(count(&said(), "goes on by itself"), 1, "{}", said());
        assert_eq!(count(&said(), "it asks to use"), 1, "{}", said());
    }
}

/// Nobody here looks at it, until it has said by itself how it stands.
#[test]
fn a_spawn_there_says_that_it_waits_for_somebody_and_that_it_goes_on() {
    let mut hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let asks = start("one", &["--permission", "--hold-ms", "600000"]);
    let output = laptop.output(&[&asks[..], &["--json"]].concat());
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let waited: Value = serde_json::from_str(&text(&output.stdout)).unwrap();
    assert_eq!(waited["wait"], "permission", "{waited}");
    let request = waited["permissions"][0]["id"].as_str().unwrap();
    let allow = |home: &Home, handle: &str| {
        let mut attach = home.command(&["attach", handle]);
        let mut attach = attach
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        writeln!(attach.stdin.as_mut().unwrap(), "/allow {request}").unwrap();
        desk.wait_until("p2", |it| it.permissions.is_empty());
        attach.kill().unwrap();
        output_of(attach);
    };
    let is_waiting = || {
        let rows = laptop.json(&["spawn", "list"]);
        rows["spawns"][0]["waiting_permission"] == true
    };
    assert!(is_waiting());
    let table = desk.run(&["spawn", "list"]);
    assert!(table.contains("[for laptop]"), "{table}");
    // Somebody answers it on desk while the two can't hear each other.
    hub.kill();
    allow(&desk, "p2");
    assert!(is_waiting());
    hub.restart();
    reconnect(&[&laptop, &desk]);
    until("that it goes on", || !is_waiting());
    laptop.output(&["spawn", "cancel", "p1"]);
}

#[test]
fn only_the_person_here_hears_of_what_a_spawn_there_asks_for_and_answers_it() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    install_agent(&desk);
    let child = ["spawn", "--bg", "--harness", "fake", "--prompt", "two"];
    let child = [&child[..], &DESK, &["--arg", "--permission"]].concat();
    let gate = laptop.file("gate");
    let look = |handle: &str| json!(["spawn", "show", handle, "--json"]).to_string();
    let answer = json!(["spawn", "answer", "p2", "1.9", "--allow", "--json"]).to_string();
    let (child, looks, there) = (json!(child).to_string(), look("p2"), look("desk/p2"));
    let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", "one", "--arg", "--hold-until", "--arg"]);
    args.push(gate.to_str().unwrap());
    let wait = json!(["spawn", "wait", "p2", "--timeout", "3", "--json"]).to_string();
    for it in [&child, &wait, &looks, &there, &answer] {
        args.extend(["--arg", "--run-meridian", "--arg", it]);
    }
    let lead = laptop.run(&args);
    laptop.wait_until(&lead, |it| it.unfinished_text.contains("only a person may"));
    let said = laptop.show(&lead).unfinished_text;
    assert_eq!(count(&said, "\"permissions\":[]"), 3, "{said}");
    assert!(!said.contains("/etc/hosts"), "{said}");

    // What its agent isn't told, this machine knows all the same.
    let open = laptop.show("p2").permissions;
    assert_eq!(open.len(), 1);
    laptop.run(&["spawn", "answer", "p2", &open[0].id, "--allow"]);
    let ended = laptop.end("p2");
    assert!(ended.report.contains("[allowed]"), "{ended:?}");
    std::fs::write(gate, "").unwrap();
    laptop.output(&["spawn", "cancel", &lead]);
}

/// Each is known to this machine in another way: by being refused, from the hub, and by itself.
#[test]
fn why_nothing_comes_from_a_machine_is_said_with_what_to_do() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let file = laptop.work.path().join("meridian.toml");
    let config = "[project]\nid = \"both\"\n[timeouts]\nremote_unreachable_seconds = 1\n";
    std::fs::write(file, config).unwrap();
    let [handle, there] = laptop.start_long(&desk);
    let says = |words: &str| {
        for args in [
            &["spawn", "show", &handle][..],
            &["spawn", "list"],
            &["live"],
        ] {
            let said = laptop.run(args);
            assert!(said.contains(words), "{args:?}: {said}");
        }
    };
    desk.hub(&["trust", "--remove", "laptop"]);
    let waited = laptop.output(&["spawn", "wait", &handle]);
    assert_eq!(waited.status.code(), Some(3), "{waited:?}");
    let waited = text(&waited.stdout);
    let refuses = "desk is there and refuses this machine. Most likely it doesn't trust it";
    assert!(waited.contains(refuses), "{waited}");
    assert!(waited.contains("hub trust laptop"), "{waited}");
    says(refuses);
    // It is asked on, so that nobody has to look once it is trusted again.
    desk.trust(&laptop);
    until("it is heard again", || {
        !laptop.run(&["spawn", "list"]).contains("can't be reached")
    });

    desk.hub(&["leave"]);
    until("the hub says so", || {
        laptop.run(&["spawn", "list"]).contains("has left it")
    });
    says("the hub says that desk has left it");
    laptop.output(&["spawn", "cancel", &handle, "--give-up"]);
    let shown = laptop.run(&["spawn", "show", &handle]);
    let expected = format!("To end it on desk: meridian-next spawn cancel {there}");
    assert!(shown.contains(&expected), "{shown}");
    assert!(!shown.contains("once desk can be reached"), "{shown}");
    laptop.hub(&["trust", "--remove", "desk"]);
    let shown = laptop.run(&["spawn", "show", &handle]);
    assert!(shown.contains("isn't trusted here any more"), "{shown}");
}

/// What desk has by a name is one thing for `live`, for `spawn show` and for what is done to it.
#[test]
fn a_name_on_desk_is_the_spawn_here_only_while_that_runs() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let name = "desk/p2";
    let rows = || {
        let live = laptop.json(&["live", "--global", "--refresh"]);
        let rows = live["spawns"].as_array().unwrap().clone();
        rows.into_iter()
            .map(|it| it["handle"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        laptop.json(&["spawn", "show", name])["error"]["code"],
        "not_found"
    );
    let [handle, there] = laptop.start_long(&desk);
    assert_eq!((&*handle, &*there), ("p1", "p2"));
    assert_eq!(laptop.json(&["spawn", "show", name])["handle"], "p1");
    assert_eq!(rows(), ["p1"]);
    // Somebody who wonders where it is. What runs here is something else.
    for args in [&["--local"][..], &["--machine", "laptop"]] {
        let here = laptop.json(&[&["live", "--global"], args].concat());
        assert_eq!(here["spawns"], json!([]), "{args:?}");
    }
    // By that name it is the spawn here that is cancelled.
    assert_eq!(laptop.json(&["spawn", "cancel", name])["handle"], "p1");
    desk.wait_for("p2", "report.taken");

    let again = [
        "spawn",
        "--continue",
        "p2",
        "--bg",
        "--prompt",
        "second",
        "--arg",
        "--hold-ms",
    ];
    desk.run(&[&again[..], &["--arg", "600000"]].concat());
    desk.wait_until("p2", |it| it.unfinished_text.contains("second"));
    assert_eq!(rows(), [name]);
    let shown = laptop.json(&["spawn", "show", name]);
    assert_eq!(
        (&shown["handle"], &shown["status"]),
        (&json!(name), &json!("running")),
        "{shown}"
    );
    assert_eq!(laptop.show("p1").status, Status::Cancelled);
    assert_eq!(laptop.json(&["message", name, "more"])["handle"], name);
    let ended = laptop.json(&["spawn", "cancel", name]);
    assert_eq!(
        (&ended["handle"], &ended["status"]),
        (&json!(name), &json!("cancelled"))
    );
    assert_eq!(desk.show("p2").status, Status::Cancelled);
}

#[test]
fn neither_machine_is_drained_while_one_waits_for_the_other() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let [handle, there] = laptop.start_long(&desk);
    let admission = |home: &Home| home.status()["admission"].as_str().unwrap().to_owned();
    for home in [&laptop, &desk] {
        home.hub(&["drain"]);
        assert_eq!(admission(home), "draining");
    }
    let (code, message) = laptop.error(&start("two", &[]));
    assert_eq!(code, "machine_draining", "{message}");
    assert_eq!(laptop.spawns(), 1, "nothing was asked for");
    laptop.hub(&["drain", "--cancel"]);
    let (code, message) = laptop.error(&start("two", &[]));
    assert_eq!(code, "machine_draining", "{message}");
    laptop.hub(&["drain"]);
    // What was accepted before goes on.
    laptop.run(&["message", &handle, "more"]);
    laptop.output(&["spawn", "cancel", &handle]);
    for home in [&laptop, &desk] {
        home.until(&["status"], |it| it["admission"] == "drained");
    }
    assert_eq!(count(&desk.said(&there), "report.taken"), 1);
}

#[test]
fn whoever_ends_a_trust_hears_what_still_runs() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let [handle, there] = laptop.start_long(&desk);
    let said = laptop.run(&["hub", "trust", "--remove", "desk"]);
    let words = format!("Still running there for this machine: {handle}.");
    assert!(said.contains(&words), "{said}");
    let said = desk.run(&["hub", "trust", "--remove", "laptop"]);
    let words = format!("Still running here for it: {there}.");
    assert!(said.contains(&words), "{said}");
    assert_eq!(desk.show(&there).status, Status::Running);
    // Nothing is owed to a machine that can't be told.
    desk.output(&["spawn", "cancel", &there]);
    desk.hub(&["drain"]);
    desk.until(&["status"], |it| it["admission"] == "drained");
    let (_, message) = laptop.error(&["message", &handle, "x"]);
    assert!(message.contains("trusted"), "{message}");
    assert!(!laptop.show(&handle).ended);
    // Given again, it brings back what was owed.
    laptop.trust(&desk);
    desk.trust(&laptop);
    assert_eq!(laptop.end(&handle).status, Status::Cancelled);
    desk.wait_for(&there, "report.taken");
}

impl Home {
    /// What a backup has of it: everything that its daemon keeps.
    fn backed_up(&self) -> tempfile::TempDir {
        let copy = tempfile::tempdir().unwrap();
        copy_into(&self.state(), &copy.path().join("state"));
        copy
    }

    /// All that runs is killed, as a machine that is set back starts anew, and the next daemon finds that instead.
    fn set_back(&self, copy: &tempfile::TempDir) {
        let threads = self.every_thread().into_iter();
        let running = threads.filter(|it| !self.show(&handle_in(it)).ended);
        let logs = running.map(|it| first_log(&it));
        // One that runs on the other machine has no shim here.
        let shims: Vec<_> = logs
            .filter(|it| it.exists())
            .map(|it| shim_of(&it))
            .collect();
        self.kill_daemon_with(&shims);
        // Not the directory itself: Windows gives one that an administrator makes to all administrators.
        for entry in std::fs::read_dir(self.state()).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => std::fs::remove_dir_all(path).unwrap(),
                false => std::fs::remove_file(path).unwrap(),
            }
        }
        copy_into(&copy.path().join("state"), &self.state());
    }
}

fn copy_into(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    std::fs::set_permissions(to, from.metadata().unwrap().permissions()).unwrap();
    for entry in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy_into(&entry.path(), &to),
            // The daemon works on meanwhile, and what it writes has another name until it is whole.
            false => match std::fs::copy(entry.path(), to) {
                Err(gone) if gone.kind() == std::io::ErrorKind::NotFound => {}
                copied => drop(copied.unwrap()),
            },
        }
    }
}

#[test]
fn a_machine_that_is_set_back_to_an_older_copy_leaves_nobody_waiting() {
    let hub = Hub::start();
    let [laptop, desk] = two(&hub);
    let before = desk.backed_up();
    let [handle, there] = laptop.start_long(&desk);
    let waiting = laptop.backed_up();
    desk.output(&["spawn", "cancel", &there]);
    assert_eq!(laptop.end(&handle).status, Status::Cancelled);
    desk.wait_for(&there, "report.taken");

    // The one that asked: it still waits, for a report that was taken.
    laptop.set_back(&waiting);
    assert!(!laptop.said(&handle).contains("there.reported"));
    assert_eq!(laptop.end(&handle).status, Status::Cancelled);
    until("it is taken again", || {
        count(&desk.said(&there), "report.taken") == 2
    });

    // Both, and desk to before it had heard of it.
    desk.set_back(&before);
    laptop.set_back(&waiting);
    assert_eq!(desk.spawns(), 1);
    let ended = laptop.end(&handle);
    let why = ended.reason.unwrap();
    assert_eq!(ended.status, Status::Failed, "{why}");
    assert!(
        why.contains("may have been set back to an older copy"),
        "{why}"
    );
    assert_eq!(desk.spawns(), 1, "it isn't started again");
}

/// What is killed while something is on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Killed {
    /// Only the connection.
    Nothing,
    Hub,
    There,
    Here,
    Command,
}

/// At every step between this machine and the hub: of a start and its report, and of a cancel and its.
#[test]
fn a_spawn_runs_once_and_reports_once_whatever_is_killed_and_nobody_waits_for_ever() {
    use Killed::{Command, Here, Hub, Nothing, There};
    let tests = [Nothing, Hub, There, Here, Command].map(|killed| {
        [false, true].map(|cancels| std::thread::spawn(move || kill_at_each_step(killed, cancels)))
    });
    // All of them, so that each cleans up after itself.
    let ended: Vec<_> = tests.into_iter().flatten().map(|it| it.join()).collect();
    for steps in ended {
        assert!(steps.unwrap() > 3, "hardly a kill fell on a step");
    }
}

/// At once, instead of when they next try. With each time that is later.
fn reconnect(homes: &[&Home]) {
    for home in homes {
        home.until(&["status"], |it| {
            let is_there = it["connection"] == "connected";
            if !is_there {
                home.output(&["hub", "reconnect"]);
            }
            is_there
        });
    }
}

/// How many steps there were.
fn kill_at_each_step(killed: Killed, cancels: bool) -> usize {
    let mut hub = Hub::start();
    let relay = Relay::start(&hub, usize::MAX);
    let [laptop, desk] = ["laptop", "desk"].map(machine);
    laptop.share();
    desk.share();
    laptop.join_with(&relay.url, &hub.token(&[]));
    desk.join(&hub);
    laptop.trust(&desk);
    desk.trust(&laptop);
    zero(&desk);
    let desk_id = desk.id();
    let mut step = 0;
    loop {
        reconnect(&[&laptop, &desk]);
        laptop.sees(&desk_id, |it| it["presence"] == "online");
        let words = format!("{killed:?} {cancels} step {step}.");
        let (before, there_before) = (laptop.spawns(), desk.spawns());
        let long = if cancels { &LONG[..] } else { &[] };
        let started = start(&words, long);
        let handle = format!("p{}", before + 1);
        let args = match cancels {
            false => [&started[..], &["--json"]].concat(),
            true => {
                assert_eq!(laptop.run(&[&started[..], &["--bg"]].concat()), handle);
                vec!["spawn", "cancel", &handle, "--json"]
            }
        };
        relay.let_pass(step);
        let mut command = laptop.in_background(&args);
        let begun = Instant::now();
        let is_done = loop {
            if relay.held.recv_timeout(Duration::from_millis(5)).is_ok() {
                break false;
            }
            if command.try_wait().unwrap().is_some() {
                break true;
            }
            assert!(begun.elapsed() < LIMIT, "{words} It hangs");
        };
        if !is_done {
            match killed {
                Killed::Nothing => {}
                Killed::Hub => hub.restart(),
                Killed::There => desk.kill_daemon(),
                Killed::Here => kill(laptop.daemon()),
                Killed::Command => command.kill().unwrap(),
            }
        }
        relay.let_all_pass();
        relay.cut();
        reconnect(&[&laptop, &desk]);
        let output = output_of(command);
        if laptop.spawns() == before {
            // The command was killed before its daemon had read it.
            assert_eq!(killed, Killed::Command, "{words} {output:?}");
            assert_eq!(desk.spawns(), there_before, "{words}");
            step += 1;
            continue;
        }
        if cancels && !laptop.said(&handle).contains("cancel.requested") {
            // Killed before its daemon had read it, too.
            assert_eq!(killed, Killed::Command, "{words} {output:?}");
            laptop.output(&["spawn", "cancel", &handle]);
        }
        let state = laptop.end(&handle);
        let is_told = killed == Killed::Command && !is_done;
        let journal = laptop.said(&handle);
        assert_eq!(count(&journal, "process.ended"), 1, "{words} {journal}");
        assert_eq!(count(&journal, "assignment.ended"), 1, "{words} {journal}");
        let Some(there) = state.runs_on.and_then(|it| it.handle) else {
            // Only what nobody can have heard of ends without having run.
            assert_eq!(state.status, Status::Failed, "{words} {journal}");
            assert_eq!(desk.spawns(), there_before, "{words} {journal}");
            step += 1;
            continue;
        };
        assert_eq!(laptop.spawns(), before + 1, "{words}");
        assert_eq!(desk.spawns(), there_before + 1, "{words}");
        let there = there.strip_prefix("desk/").unwrap();
        desk.wait_for(there, "report.taken");
        let run = desk.said(there);
        let begun = count(&run, "cli.authorized");
        assert!(begun <= 1, "{words} {run}");
        assert_eq!(count(&run, "report.taken"), 1, "{words} {run}");
        let expected = if cancels {
            // It may be there before its CLI begins.
            Status::Cancelled
        } else if begun == 0 && killed == Killed::There {
            // Killed between accepting it and giving the shim its environment, which is never on disk.
            Status::Failed
        } else {
            Status::Ok
        };
        assert_eq!(state.status, expected, "{words} {journal}");
        assert!(begun == 1 || expected != Status::Ok, "{words} {run}");
        if expected == Status::Ok {
            assert_eq!(state.report, format!("echo: {words}"));
        }
        if !is_told {
            let answer: Value = serde_json::from_str(&text(&output.stdout)).unwrap();
            assert_eq!(answer["status"], json!(expected), "{words} {answer}");
        }
        if is_done {
            println!("[REMOTE SPAWN] {killed:?}, cancels {cancels}: {step} steps");
            return step;
        }
        step += 1;
    }
}
