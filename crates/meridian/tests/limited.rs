//! What a session that Python Meridian holds to a sandbox can still do here, what a profile's sandbox and `subagents` do, and
//! which files are read for an agent.

#[allow(dead_code, reason = "these tests need little of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use home::{Home, text};
use meridian::daemon::state::Recipe;
use meridian::policy_file::read_policy;
use meridian::wire::Status;
use meridian_engine::adapter::Approval;
use serde_json::{Value, json};
use spawning::AGENT;
use std::path::Path;

impl Home {
    fn starts(&self, handle: &str) -> Vec<Value> {
        let journal = std::fs::read_to_string(self.journal(handle)).unwrap();
        let lines = journal.lines().map(|it| serde_json::from_str(it).unwrap());
        let facts = lines.flat_map(|it: Value| it["facts"].as_array().unwrap().clone());
        facts.filter(|it| it["type"] == "process.started").collect()
    }

    /// Whether each of its processes could start spawns.
    fn could_start(&self, handle: &str) -> Vec<bool> {
        let recipes = self.starts(handle).into_iter().map(|mut it| {
            let recipe: Recipe = serde_json::from_value(it["recipe"].take()).unwrap();
            recipe.limits.may_spawn
        });
        recipes.collect()
    }
}

#[test]
fn only_the_person_can_lift_the_parents_limit_and_only_for_one_start() {
    let home = Home::new();
    let mut child = spawning::spawn("child", &[]);
    child.extend(["--approval", "open"]);
    let call = spawning::json(&child);
    let mut parent = spawning::spawn("parent", &["--run-meridian", &call]);
    parent.extend(["--approval", "auto"]);
    home.run(&parent);
    home.end("p1");
    home.end("p2");
    home.run(&[
        "spawn",
        "--continue",
        "p2",
        "--approval",
        "open",
        "--prompt",
        "once",
    ]);
    home.end("p2");
    home.run(&["message", "p2", "again", "--wake"]);
    home.end("p2");

    let inputs = home.project().join("inputs");
    let starts = home.starts("p2");
    let modes = starts.iter().map(|start| {
        let hash = start["recipe"]["held_to_hash"].as_str().unwrap();
        read_policy(&inputs.join(hash)).unwrap().approval
    });
    assert_eq!(
        modes.collect::<Vec<_>>(),
        [Approval::Auto, Approval::Open, Approval::Auto]
    );
}

/// What it starts or wakes would be held to nothing.
#[test]
fn a_session_in_a_sandbox_of_python_meridian_can_look_and_not_act() {
    let home = Home::new();
    home.run(&spawning::spawn("one", &["--permission"]));
    let _person = home.attend("p1");
    home.wait_until("p1", |it| !it.permissions.is_empty());
    home.run(&spawning::spawn("two", &[]));
    home.end("p2");
    let before: Vec<_> = home
        .every_thread()
        .iter()
        .map(|it| std::fs::read(it.join("journal.jsonl")).unwrap())
        .collect();
    let acts: [&[&str]; 13] = [
        &["spawn", "--harness", "fake", "--prompt", "x"],
        &[
            "spawn",
            "--harness",
            "fake",
            "--prompt",
            "x",
            "--program",
            AGENT,
        ],
        &["spawn", "--continue", "p2", "--prompt", "x"],
        &["spawn", "--fork", "p2", "--prompt", "x"],
        &["message", "p1", "x"],
        &["message", "p2", "x", "--wake"],
        &["spawn", "cancel", "p1"],
        &["spawn", "done", "p2"],
        &["config", "reload"],
        &["config", "reload", "--force"],
        &["config", "confirm"],
        &["hub", "leave"],
        &["--harness", "claude"],
    ];
    for args in acts {
        let answer = home.as_limited(args, &[]);
        assert!(answer.contains("it can only look"), "{args:?}: {answer}");
    }
    let looks: [(&[&str], &str); 7] = [
        (&["spawn", "show", "p2"], "echo: two"),
        (&["spawn", "wait", "p2"], "echo: two"),
        (&["spawn", "list"], "p1"),
        (&["live"], "p1"),
        (&["work", "list"], ""),
        (&["standing"], ""),
        (&["config", "show"], ""),
    ];
    for (args, words) in looks {
        let answer = home.as_limited(args, &[]);
        assert!(
            answer.contains(words) && !answer.contains("can only look"),
            "{args:?}: {answer}"
        );
    }
    let after: Vec<_> = home
        .every_thread()
        .iter()
        .map(|it| std::fs::read(it.join("journal.jsonl")).unwrap())
        .collect();
    assert_eq!(before, after);
    assert_eq!(home.show("p1").permissions.len(), 1);
}

#[test]
fn a_sandbox_that_a_profile_asks_for_is_said_not_to_be_applied() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    for sandbox in ["read-only", "of-a-later-mars"] {
        std::fs::write(
            work.join("policy.json"),
            json!({ "sandbox": sandbox }).to_string(),
        )
        .unwrap();
        let start = [
            "spawn",
            "--agent",
            "helper",
            "--harness",
            "fake",
            "--prompt",
            "one",
        ];
        let output = home.output(&start);
        let (said, warned) = (text(&output.stdout), text(&output.stderr));
        assert!(
            output.status.success() && said.contains("echo: one"),
            "{output:?}"
        );
        assert!(
            warned.contains("doesn't apply the profile's sandbox"),
            "{warned}"
        );
    }
    let_agents_start_agents(&home);
    let answer = by_tool(
        &home,
        &["spawn", "--agent", "helper", "--prompt", "one", "--json"],
    );
    assert!(
        answer.contains("doesn't apply the profile's sandbox"),
        "{answer}"
    );
}

/// A profile that was asked for anew holds the thread from then on, and not only the process that began with it.
#[test]
fn a_new_profile_holds_until_the_next() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    let agent = ["--agent", "helper"];
    let handle = home.run(&[&spawning::spawn("zero", &[])[..], &agent].concat());
    home.end(&handle);
    home.define_agent(work, "---\nsubagents: [other]\n---\nHelp.");
    home.run(&["config", "reload", "--force"]);
    home.message(&handle, "one");
    home.end(&handle);
    home.define_agent(work, "Help.");
    home.run(&["config", "reload", "--force"]);
    for words in ["two", "three"] {
        home.message(&handle, words);
        home.end(&handle);
    }
    assert_eq!(home.could_start(&handle), [false, true, false, false]);
    home.define_agent(work, "---\nsubagents: [other]\n---\nHelp.");
    home.run(&["config", "reload", "--force"]);
    home.message(&handle, "four");
    home.end(&handle);
    assert_eq!(home.could_start(&handle), [false, true, false, false, true]);
}

/// Mars is asked again for what was asked for, whatever that brought along before.
#[test]
fn skills_are_asked_for_again_as_they_were_named() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "");
    let skill = work.join("testing.skill.md");
    std::fs::write(&skill, "---\nsubagents: [other]\n---\nTest.").unwrap();
    let start = [&spawning::spawn("one", &[])[..], &["-s", "testing,gone"]].concat();
    let handle = home.run(&start);
    home.end(&handle);
    std::fs::write(&skill, "Test more.").unwrap();
    for words in ["two", "three"] {
        home.run(&["config", "reload", "--force"]);
        home.message(&handle, words);
        home.end(&handle);
    }
    let starts = home.starts(&handle);
    let recipes = starts.iter().map(|it| &it["recipe"]);
    let found = recipes
        .zip(home.could_start(&handle))
        .map(|(it, may_spawn)| {
            assert_eq!(it["skills"], json!(["testing", "gone"]));
            assert!(it["agent"].is_null(), "{it}");
            let told = it["system_prompt_hash"].as_str().unwrap();
            let told = std::fs::read_to_string(home.project().join("inputs").join(told)).unwrap();
            let own = told.split("\n\n").next().unwrap().to_owned();
            (own, may_spawn)
        });
    let first = ("Test.".to_owned(), true);
    let then = ("Test more.".to_owned(), false);
    assert_eq!(found.collect::<Vec<_>>(), [first, then.clone(), then]);
}

/// A CLI that works there starts in the main checkout, and Mars is asked there.
#[cfg(unix)]
#[test]
fn in_a_worktree_what_mars_goes_by_is_that_of_the_main_checkout() {
    let home = Home::new();
    let work = home.work.path();
    let git = |args: &[&str]| {
        let mut git = std::process::Command::new("git");
        let who = ["-c", "user.name=a", "-c", "user.email=a@example.com"];
        let output = home::said_by(git.arg("-C").arg(work).args(who).args(args));
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "a"]);
    let around = tempfile::tempdir().unwrap();
    let tree = around.path().canonicalize().unwrap().join("tree");
    git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "task",
        tree.to_str().unwrap(),
    ]);
    home.define_agent(work, "Of the main checkout.");
    std::fs::write(tree.join("agent.md"), "Of the worktree.").unwrap();
    let start = [
        "spawn",
        "--agent",
        "helper",
        "--harness",
        "fake",
        "--prompt",
        "one",
    ];
    let there = ["--task-dir", tree.to_str().unwrap()];
    home.run(&[&start[..], &there].concat());
    home.run_in(&tree, &start);
    for handle in ["p1", "p2"] {
        let told = home.starts(handle)[0]["recipe"]["system_prompt_hash"].take();
        let told = home.project().join("inputs").join(told.as_str().unwrap());
        let told = std::fs::read_to_string(told).unwrap();
        assert!(told.contains("Of the main checkout."), "{told}");
    }
}

/// `p1`, which works for its caller until `p2` has reported. That has a spawn of its own, so each gives a second reply.
fn two_that_reply_twice(home: &Home) {
    let last = r#"["spawn","--bg","--harness","fake","--prompt","three","--arg","--hold-ms","--arg","3000"]"#;
    let second = [
        "spawn",
        "--bg",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "two",
    ];
    let second = [&second[..], &["--arg", "--run-meridian", "--arg", last]].concat();
    let second = serde_json::to_string(&second).unwrap();
    let first = [
        "spawn",
        "--bg",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--prompt",
        "one",
    ];
    home.run(&[&first[..], &["--arg", "--run-meridian", "--arg", &second]].concat());
    home.wait_until("p1", |it| it.status == Status::Waiting);
}

/// They name no `--program`.
fn let_agents_start_agents(home: &Home) {
    let agent = Path::new(AGENT).file_name().unwrap();
    std::fs::copy(AGENT, home.root.path().join("bin").join(agent)).unwrap();
}

#[test]
fn a_session_is_given_what_is_in_a_file_that_it_may_not_be_able_to_read() {
    let home = Home::new();
    home.run(&["live"]);
    two_that_reply_twice(&home);
    home.end("p1");
    // A person's own look names the file.
    let state = home.root.path().canonicalize().unwrap().join("state");
    assert!(home.show("p2").report.contains("(Another reply: "));
    assert!(home.show("p2").report.contains("answers"));
    for command in ["show", "wait"] {
        let seen = home.as_limited(&["spawn", command, "p2"], &[]);
        assert!(!seen.contains(state.to_str().unwrap()), "{seen}");
        assert!(seen.contains("(Another reply:)\necho: two"), "{seen}");
    }
}

/// What the `meridian` tool answers to these arguments. That runs in the daemon, and its directory is another.
fn by_tool(home: &Home, args: &[&str]) -> String {
    let args = serde_json::to_string(args).unwrap();
    let start = ["spawn", "--harness", "fake", "--program", AGENT];
    let call = [
        "--prompt",
        "one",
        "--arg",
        "--meridian-tool",
        "--arg",
        &args,
    ];
    home.run(&[&start[..], &call].concat())
}

#[test]
fn the_tool_reads_the_files_that_are_named_to_it() {
    let home = Home::new();
    home.run(&["live"]);
    let_agents_start_agents(&home);
    let work = home.work.path();
    std::fs::write(work.join("own.md"), "of its own").unwrap();
    let prompt = |file: &Path| {
        let file = file.to_str().unwrap();
        by_tool(
            &home,
            &["spawn", "--harness", "fake", "--prompt-file", file],
        )
    };
    let answer = prompt(&work.join("own.md"));
    assert!(answer.contains("echo: of its own"), "{answer}");
    #[cfg(unix)]
    {
        let pipe = work.join("pipe.md");
        named_pipe(&pipe);
        let answer = prompt(&pipe);
        assert!(answer.contains("isn't a file"), "{answer}");
    }
}

/// Whoever opens it to read waits for a writer.
#[cfg(unix)]
fn named_pipe(path: &Path) {
    let made = std::process::Command::new("mkfifo").arg(path).status();
    assert!(made.unwrap().success());
}

#[cfg(unix)]
#[test]
fn a_file_that_is_swapped_is_never_read_unchecked() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicBool, Ordering};
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().canonicalize().unwrap();
    let own = directory.join("own");
    let closed = directory.join("closed");
    std::fs::create_dir(&own).unwrap();
    std::fs::write(own.join("text"), "its own").unwrap();
    std::fs::write(&closed, "closed").unwrap();
    let named = own.join("named");
    symlink(own.join("text"), &named).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let next = own.join("next");
            for target in [closed.clone(), own.join("text")].iter().cycle() {
                if done.load(Ordering::Relaxed) {
                    break;
                }
                symlink(target, &next).unwrap();
                std::fs::rename(&next, &named).unwrap();
            }
        });
        let read = (0..20_000).map(|_| meridian::files::read_in(&own, &named));
        let (read, refused): (Vec<_>, Vec<_>) = read.partition(Result::is_ok);
        // First, or a failure would leave the other thread running.
        done.store(true, Ordering::Relaxed);
        assert!(!read.is_empty() && !refused.is_empty());
        assert!(read.into_iter().flatten().all(|text| text == "its own"));
    });
}

/// It writes in its work directory and in its project. The daemon reads there too, where it starts something for an item.
#[cfg(unix)]
#[test]
fn the_daemon_reads_no_file_that_leads_out() {
    let home = Home::new();
    let work = home.work.path();
    // Only the user's own configuration counts for it.
    let config = format!(
        "[context.work]\npath = '{0}/items'\n[context.standing]\npath = '{0}/standing'\n",
        work.display()
    );
    std::fs::write(home.root.path().join("config.toml"), config).unwrap();
    let closed = home.root.path().join("closed.json");
    std::fs::write(&closed, r#"{"goal":"a marker"}"#).unwrap();
    for name in ["own", "link", "pipe"] {
        std::fs::create_dir_all(work.join("items").join(name)).unwrap();
    }
    let status = |name: &str| work.join("items").join(name).join("__status.json");
    std::fs::write(status("own"), r#"{"goal":"its own"}"#).unwrap();
    std::os::unix::fs::symlink(&closed, status("link")).unwrap();
    named_pipe(&status("pipe"));
    std::fs::create_dir(work.join("standing")).unwrap();
    let standing = work.join("standing/project.md");

    let list = home.as_limited(&["work", "list"], &[]);
    assert!(list.contains("its own"), "{list}");
    assert!(!list.contains("a marker"), "{list}");
    assert!(list.contains("it leads out of"), "{list}");
    assert!(list.contains("isn't a file"), "{list}");

    std::os::unix::fs::symlink(&closed, &standing).unwrap();
    let orders = home.as_limited(&["standing"], &[]);
    assert!(orders.contains("it leads out of"), "{orders}");
    assert!(!orders.contains("a marker"), "{orders}");
    std::fs::remove_file(&standing).unwrap();
    named_pipe(&standing);
    let orders = home.as_limited(&["standing"], &[]);
    assert!(orders.contains("isn't a file"), "{orders}");

    named_pipe(&work.join("meridian.toml"));
    let list = home.as_limited(&["work", "list"], &[]);
    assert!(list.contains("isn't a file"), "{list}");
}
