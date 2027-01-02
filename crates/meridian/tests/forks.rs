//! Spawns that begin as a copy of a conversation, with a fake agent and a fake of `agy`, whose forks another run of it
//! makes first.

#[path = "support/home.rs"]
mod home;

use home::{Home, kill, said_by, text};
use meridian::wire::{Accepted, Status, ThreadState};
use serde_json::{Value, json};
use std::path::PathBuf;

const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

fn spawn<'a>(harness: &'a str, prompt: &'a str, agent: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["spawn", "--bg", "--harness", harness, "--program", AGENT];
    args.extend(["--prompt", prompt]);
    args.extend(agent.iter().flat_map(|arg| ["--arg", arg]));
    args
}

impl Home {
    fn facts(&self, handle: &str, kind: &str) -> Vec<Value> {
        let journal = std::fs::read_to_string(self.journal(handle)).unwrap();
        let lines = journal
            .lines()
            .map(|line| serde_json::from_str(line).unwrap());
        let facts = lines.flat_map(|line: Value| line["facts"].as_array().unwrap().clone());
        facts.filter(|fact| fact["type"] == kind).collect()
    }

    fn recipe(&self, handle: &str) -> Value {
        self.facts(handle, "process.started")[0]["recipe"].clone()
    }

    fn process_file(&self, handle: &str, name: &str) -> PathBuf {
        self.threads().join(handle).join("procs").join(name)
    }
}

#[test]
fn a_fork_runs_as_its_parent_does_and_is_a_spawn_of_its_own() {
    let home = Home::new();
    let instructions = home.work.path().join("instructions");
    std::fs::write(&instructions, "Be brief.").unwrap();
    let own = ["--model", "some-model", "--system-prompt-file"];
    let own = [&own[..], &[instructions.to_str().unwrap()]].concat();
    let parent = home.run(&[&spawn("fake", "one", &["--hold-ms", "3000"])[..], &own].concat());
    let before = home.wait_until(&parent, |state| !state.unfinished_text.is_empty());

    let fork = home.run(&["spawn", "--bg", "--fork", &parent, "--prompt", "two"]);
    let told = home.wait_until(&fork, |state| state.native_id.is_some());
    assert_eq!(told.forked_from.as_ref(), Some(&parent));
    assert_ne!(told.native_id, before.native_id);
    let mut expected = home.recipe(&parent);
    expected["fork"] = json!(before.native_id);
    assert_eq!(home.recipe(&fork), expected);

    let (fork, parent) = (home.end(&fork), home.end(&parent));
    let (whose, name) = (&parent.handle, &fork.handle);
    let begins = format!("echo: [Meridian] You are {name}, a fork of {whose}: ");
    assert!(fork.report.starts_with(&begins), "{fork:?}");
    assert!(fork.report.ends_with("\n\ntwo"), "{fork:?}");
    assert!(!fork.report.contains("tool call"), "{fork:?}");
    assert_eq!(
        (&*parent.report, &parent.native_id),
        ("echo: one", &before.native_id)
    );

    // It goes on in its own session, and isn't forked again.
    home.run(&["message", name, "three"]);
    let state = home.wait_until(name, |it| it.ended && it.report.ends_with("three"));
    assert_eq!(state.native_id, fork.native_id);
    let started = home.facts(name, "process.started");
    assert_eq!(started[1]["recipe"]["resume"], json!(fork.native_id));
}

#[test]
fn a_fork_out_of_a_tool_call_is_told_that_its_parent_still_runs_it() {
    let home = Home::new();
    let fork = json!(["spawn", "--fork", "--bg", "--prompt", "of itself"]).to_string();
    let nested = json!(
        spawn("fake", "below", &["--hold-ms", "4000"])
            .iter()
            .filter(|it| **it != "--bg")
            .collect::<Vec<_>>()
    );
    let nested = nested.to_string();
    let agent = ["--run-meridian", &fork, "--run-meridian", &nested];
    let parent = home.run(&spawn("fake", "one", &agent));
    // Its second call runs now.
    home.wait_until(&parent, |_| home.journal("p3").exists());
    // The next daemon finds that only in the log.
    home.kill_daemon();
    let by_a_person = home.run(&["spawn", "--fork", &parent, "--prompt", "by a person"]);
    let said = format!("{parent} was in a tool call when it was copied");
    assert!(by_a_person.contains(&said), "{by_a_person}");
    let told = |handle: &str| std::fs::read_to_string(home.journal(handle)).unwrap();
    assert!(told("p4").contains("Your user started you"));

    let own = home.end("p2");
    assert_eq!(
        (&own.forked_from, &own.parent),
        (&Some(parent.clone()), &Some(parent.clone()))
    );
    assert!(own.report.contains(&said), "{own:?}");
    assert!(told("p2").contains(&format!("{parent}, another agent, started you")));
    // One forked again carries on none of its parent's agents.
    home.end(&parent);
    let after = home.run(&["spawn", "--fork", &parent, "--prompt", "after", "--bg"]);
    let after = home.wait_until(&after, |it| !it.unfinished_text.is_empty() || it.ended);
    let shown = format!("{}{}", after.unfinished_text, after.report);
    assert!(!shown.contains("in a tool call"), "{shown}");
}

#[test]
fn what_a_fork_cannot_have_is_refused_with_the_way_out() {
    let home = Home::new();
    let parent = home.run(&spawn("fake", "one", &[]));
    home.end(&parent);
    let refusal = |more: &[&str]| {
        let output =
            home.output(&[&["spawn", "--fork", &parent, "--prompt", "two"], more].concat());
        assert_eq!(output.status.code(), Some(2), "{more:?}");
        text(&output.stderr)
    };
    for fixed in [
        "--agent",
        "--harness",
        "--model",
        "--program",
        "--arg",
        "--task-dir",
        "--machine",
    ] {
        let refused = refusal(&[fixed, "fake"]);
        assert!(
            refused.contains(&format!("--fork can't take {fixed}")),
            "{refused}"
        );
        assert!(
            refused.contains("without --fork starts a new agent"),
            "{refused}"
        );
    }
    let both = refusal(&["--continue", &parent]);
    assert!(both.contains("or --continue"), "{both}");
    let nobody = home.refusal(&["spawn", "--fork", "--prompt", "two"]);
    assert!(
        nobody.contains("say which conversation to fork"),
        "{nobody}"
    );

    // An agent gets no conversation that isn't its own or below it.
    let other = json!(["spawn", "--fork", &parent, "--prompt", "two"]).to_string();
    let report = home.run(
        &[
            &spawn("fake", "three", &["--run-meridian", &other])[..],
            &[],
        ]
        .concat(),
    );
    let report = home.end(&report).report;
    assert!(
        report.contains(&format!("{parent} isn't one of this session's spawns")),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn a_thread_goes_on_in_its_directory_or_without_it_where_its_cli_starts() {
    let home = Home::new();
    let [own, outside] = ["own", "outside"].map(|name| home.work.path().join(name));
    for project in [&own, &outside] {
        std::fs::create_dir(project).unwrap();
        std::fs::write(project.join("meridian.toml"), "").unwrap();
    }
    let task = own.join("task");
    std::fs::create_dir(&task).unwrap();
    let there = ["--task-dir", task.to_str().unwrap()];
    let parent = home.run(&[&spawn("fake", "one", &[])[..], &there].concat());
    home.end(&parent);
    let refused_as = |why: &str| {
        for how in ["--continue", "--fork"] {
            let refused = home.refusal(&["spawn", how, &parent, "--prompt", "two"]);
            let says = |it: &str| refused.contains(it);
            assert!(says(why) && says("own/task"), "{how}: {refused}");
            assert!(says("Put it back"), "{how}: {refused}");
        }
    };
    // The warnings, and what its agent was sent, which the fake CLI doesn't say of a fork.
    let goes_on = |how: &str| {
        let args = ["spawn", "--bg", how, &parent, "--prompt", "two", "--json"];
        let accepted: Accepted = serde_json::from_str(&home.run(&args)).unwrap();
        let state = home.end(&accepted.handle);
        assert!(state.task_dir.unwrap().ends_with("own/task"), "{how}");
        let journal = std::fs::read_to_string(home.journal(&accepted.handle)).unwrap();
        let mut sent = journal.lines().filter(|it| it.contains("two"));
        (
            accepted.warnings.join("\n"),
            sent.next_back().unwrap().to_owned(),
        )
    };
    for how in ["--continue", "--fork"] {
        std::fs::remove_dir(&task).unwrap();
        let (warned, sent) = goes_on(how);
        assert!(
            warned.contains("own/task can't be found"),
            "{how}: {warned}"
        );
        assert!(
            sent.contains("own/task` is gone. You work in"),
            "{how}: {sent}"
        );
        std::fs::create_dir(&task).unwrap();
        let (warned, sent) = goes_on(how);
        assert!(!warned.contains("can't be found"), "{how}: {warned}");
        assert!(!sent.contains("is gone"), "{how}: {sent}");
        assert_eq!(
            sent.contains("is there again"),
            how == "--continue",
            "{sent}"
        );
    }
    std::fs::remove_dir(&task).unwrap();
    std::fs::write(&task, "").unwrap();
    refused_as("isn't a directory");
    std::fs::remove_file(&task).unwrap();
    // One of them is in its workspace.
    for target in [&outside, &own] {
        std::os::unix::fs::symlink(target, &task).unwrap();
        refused_as("leads somewhere else");
        std::fs::remove_file(&task).unwrap();
    }
    std::fs::create_dir(&task).unwrap();
    for how in ["--continue", "--fork"] {
        home.run(&["spawn", how, &parent, "--prompt", "two"]);
    }
}

/// Runs its forks through a server of its own, as `agy` does.
fn agy(home: &Home) -> ThreadState {
    let parent = home.run(&spawn("agy", "one", &[]));
    let state = home.end(&parent);
    assert_eq!(state.status, Status::Ok, "{state:?}");
    state
}

fn fork_slowly(home: &Home, parent: &str, hold_ms: &str) -> String {
    let mut command = home.command(&[
        "spawn", "--bg", "--fork", parent, "--prompt", "two", "--json",
    ]);
    let output = said_by(command.env("FAKE_FORK_MS", hold_ms));
    let accepted: Accepted = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        accepted.warnings[0].contains("without its parent's prompt cache"),
        "{accepted:?}"
    );
    let making = home.process_file(&accepted.handle, "1.fork.pid");
    home.wait_until(&accepted.handle, |_| making.exists());
    accepted.handle
}

#[test]
fn a_fork_made_by_another_run_of_its_cli_survives_the_daemon() {
    let home = Home::new();
    let parent = agy(&home);
    let fork = fork_slowly(&home, &parent.handle, "1500");
    home.kill_daemon();
    let state = home.end(&fork);
    assert_eq!(state.status, Status::Ok, "{state:?}");
    assert!(state.report.ends_with("two"), "{state:?}");
    assert!(
        state.native_id.as_ref().unwrap().starts_with("forked-"),
        "{state:?}"
    );
    assert_eq!(home.show(&parent.handle).native_id, parent.native_id);
}

#[test]
fn one_that_is_stopped_while_it_is_made_never_has_a_conversation() {
    let home = Home::new();
    let parent = agy(&home);
    let killed = fork_slowly(&home, &parent.handle, "60000");
    kill(home.shim(&killed));
    let cancelled = fork_slowly(&home, &parent.handle, "60000");
    let output = home.output(&["spawn", "cancel", &cancelled]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    for (fork, status) in [(killed, Status::Failed), (cancelled, Status::Cancelled)] {
        let state = home.end(&fork);
        assert_eq!(
            (state.status, &state.native_id),
            (status, &None),
            "{state:?}"
        );
        let recorded = std::fs::read_to_string(home.process_file(&fork, "1.fork.pid")).unwrap();
        let recorded: Value = serde_json::from_str(&recorded).unwrap();
        let pid = recorded["started"]["pid"].as_u64().unwrap();
        #[cfg(target_os = "linux")]
        assert!(
            !PathBuf::from(format!("/proc/{pid}")).exists(),
            "{pid} still runs"
        );
        let _ = pid;
        let refused = home.refusal(&["spawn", "--continue", &fork, "--prompt", "again"]);
        assert!(refused.contains("nothing to continue"), "{refused}");
    }
    assert_eq!(home.show(&parent.handle).native_id, parent.native_id);
}

#[test]
fn a_fork_keeps_its_parents_work_item_unless_overridden() {
    let home = Home::new();
    let parent_args = [&spawn("fake", "one", &[])[..], &["--work", "alpha"]].concat();
    let parent = home.run(&parent_args);
    home.end(&parent);

    let kept = home.run(&["spawn", "--bg", "--fork", &parent, "--prompt", "two"]);
    home.end(&kept);
    assert_eq!(
        home.facts(&kept, "thread.created")[0]["work_dir_name"],
        json!("alpha")
    );

    let other = home.run(&[
        "spawn", "--bg", "--fork", &parent, "--work", "beta", "--prompt", "three",
    ]);
    home.end(&other);
    assert_eq!(
        home.facts(&other, "thread.created")[0]["work_dir_name"],
        json!("beta")
    );
}
