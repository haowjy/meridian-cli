//! A spawn that one machine starts on another: two real daemons at a real hub, and a fake agent. What can go wrong
//! between them is in `specs/remote_spawn.qnt`.

#[path = "support/home.rs"]
mod home;
#[path = "support/machines.rs"]
mod machines;
#[path = "support/hub.rs"]
mod serving;

use home::{Home, LIMIT, kill, text};
use machines::{Relay, machine};
use meridian::wire::Status;
use serde_json::{Value, json};
use serving::Hub;
use std::path::PathBuf;
use std::process::{Child, Output, Stdio};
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

    fn json(&self, args: &[&str]) -> Value {
        let output = self.output(&[args, &["--json"]].concat());
        serde_json::from_str(&text(&output.stdout))
            .unwrap_or_else(|_| panic!("{args:?}: {output:?}"))
    }

    fn error(&self, args: &[&str]) -> (String, String) {
        let answer = self.json(args);
        let word = |name: &str| match answer["error"][name].as_str() {
            Some(word) => word.to_owned(),
            None => panic!("{args:?}: {answer}"),
        };
        (word("code"), word("message"))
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
        let list = self.json(&["spawn", "list", "--global", "--view", "all"]);
        list["spawns"].as_array().unwrap().len()
    }
}

fn until(what: &str, mut check: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !check() {
        assert!(begun.elapsed() < LIMIT, "{what} never came");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn count(text: &str, words: &str) -> usize {
    text.matches(words).count()
}

/// Two that trust each other, with the same project, which desk has worked in.
fn two(hub: &Hub) -> [Home; 2] {
    let both = ["laptop", "desk"].map(machine);
    for it in &both {
        it.share();
        it.join(hub);
    }
    let [laptop, desk] = &both;
    laptop.trust(desk);
    desk.trust(laptop);
    desk.run(&[
        "spawn",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "zero",
    ]);
    both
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
    println!("{shown:#}\n{}", laptop.run(&["spawn", "show", "p1"]));
    println!("{}\n{}", laptop.said("p1"), desk.said("p2"));
}
