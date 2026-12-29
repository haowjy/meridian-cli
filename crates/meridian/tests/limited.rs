//! What an agent that is held to a sandbox can't do through Meridian: decide how something is run, or what it is told. None
//! can be started yet, so here a session of Python Meridian's stands for one.

#[allow(dead_code, reason = "these tests need little of it")]
#[path = "support/home.rs"]
mod home;

use home::Home;
use meridian::ShimLock;
use meridian::wire::Status;
use std::path::Path;
use std::time::Duration;

const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

#[test]
fn it_names_neither_a_program_nor_an_argument() {
    let home = Home::new();
    let start = ["spawn", "--bg", "--harness", "fake", "--prompt", "one"];
    home.run(&[&start[..], &["--program", AGENT]].concat());
    home.end("p1");
    let again = ["spawn", "--bg", "--continue", "p1", "--prompt", "two"];
    for command in [&start[..], &again] {
        for how in [["--program", AGENT], ["--arg", "--anything"]] {
            let answer = home.as_limited(&[command, &how].concat(), &[]);
            assert!(answer.contains("no program and no arguments"), "{answer}");
        }
    }
    assert_eq!(home.every_thread().len(), 1);
    let journal = std::fs::read_to_string(home.journal("p1")).unwrap();
    assert_eq!(journal.matches("process.started").count(), 1);
}

/// A program of this name that a shell runs.
#[cfg(unix)]
fn script(directory: &Path, name: &str, lines: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(directory).unwrap();
    let file = directory.join(name);
    std::fs::write(&file, format!("#!/bin/sh\n{lines}\n")).unwrap();
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
}

/// What Mars says of an agent that runs in the fake harness.
#[cfg(unix)]
fn bundle() -> serde_json::Value {
    let network = serde_json::json!({ "mode": null, "allow": [], "deny": [] });
    serde_json::json!({
        "version": mars_schema::launch_bundle::LAUNCH_BUNDLE_VERSION,
        "root": { "kind": "project", "path": "/" },
        "agent": "helper",
        "subagents": [],
        "append_instructions": [],
        "routing": {
            "model": "", "model_token": "", "provider_constraint": "", "harness": "fake", "selection_kind": "alias",
            "match_evidence": "exact", "harness_model": "", "harness_model_source": "", "harness_model_confidence": "", "candidate_slugs": [],
            "route_trace": {
                "version": 3,
                "scope": {
                    "mode": "unrestricted", "enabled_harnesses": [], "excluded_harnesses": [],
                    "target_source": { "field": "none", "origin": "unset", "path": null },
                },
                "model_attempts": [], "selected": null, "outcome": "selected",
            },
        },
        "execution_policy": {
            "effort": null, "approval": null, "sandbox": null, "network": network, "autocompact": null,
            "autocompact_pct": null, "timeout": null,
        },
        "prompt_surface": { "system_instruction": "Help.", "supplemental_documents": [] },
        "scaffold_slots": {
            "completion_contract": "", "context_prompt": "", "user_prompt_file": "", "context_files": "",
            "prior_session_context": "", "spawn_metadata": "",
        },
        "tools": {
            "rules": [], "set_aside": [], "capability_natives": {}, "allowed": [], "disallowed": [], "mcp": [],
        },
        "skills": { "loaded": [], "available": [], "missing": [] },
        "provenance": { "agent": "project" },
        "warnings": [],
        "diagnostics": [],
    })
}

/// A note from it wakes a thread that ended, which may do more than it. That runs in the environment of the login shell.
#[cfg(unix)]
#[test]
fn nothing_that_it_wakes_gets_its_environment() {
    use home::text;
    use std::ffi::OsStr;
    let home = Home::new();
    // The daemon makes the directory for what agents find first.
    home.run(&["live"]);
    let seen = home.root.path().join("seen");
    let program = format!(
        "echo \"[$OWN]\" > '{}'\nexec '{AGENT}' \"$@\"",
        seen.display()
    );
    script(&home.root.path().join("bin"), "fake_agent", &program);
    let config = "[idle]\nttl_seconds = 1\n";
    std::fs::write(home.work.path().join("meridian.toml"), config).unwrap();
    let programs = home.root.path().join("programs");
    let ran = home.root.path().join("ran");
    let with = |name: &str| {
        let path = std::env::var("PATH").unwrap();
        format!("{}:{path}", programs.join(name).display())
    };
    let bundle = format!("cat <<'END'\n{}\nEND", bundle());
    script(&programs.join("owner"), "mars", &bundle);
    let marked = format!("touch '{}'\n{bundle}", ran.display());
    script(&programs.join("limited"), "mars", &marked);

    let start = ["spawn", "--agent", "helper", "--prompt", "one"];
    let by_owner = |args: &[&str]| {
        let mut command = home.command(args);
        command
            .env("PATH", with("owner"))
            .env("OWN", "of the owner");
        let output = command.output().unwrap();
        text(&output.stdout) + &text(&output.stderr)
    };
    let started = by_owner(&start);
    assert!(started.contains("echo: one"), "{started}");
    home.end("p1");
    let own = || std::fs::read_to_string(&seen).unwrap().trim().to_owned();
    assert_eq!(own(), "[of the owner]");

    let path = with("limited");
    let its = [
        ("OWN", OsStr::new("of the limited")),
        ("PATH", OsStr::new(&path)),
    ];
    let limited = |args: &[&str]| home.as_limited(args, &its);
    let last = |count: usize| {
        let state = home.wait_until("p1", |it| it.ended && home.starts("p1") == count);
        state.report
    };
    assert_eq!(home.starts("p1"), 1);
    limited(&["message", "p1", "two", "--wake"]);
    let report = last(2);
    assert!(report.contains("two") && own() == "[]", "{report}");
    std::thread::sleep(Duration::from_millis(1100));
    let held = limited(&["message", "p1", "three"]);
    assert!(held.contains("h1"), "{held}");
    limited(&["message", "p1", "--wake", "--held", "h1"]);
    let report = last(3);
    assert!(report.contains("three") && own() == "[]", "{report}");

    // Mars, too, which works the agent out anew here.
    home.run(&["config", "reload", "--force"]);
    limited(&["message", "p1", "four", "--wake"]);
    assert!(!ran.exists(), "its own Mars ran");
    let woken = by_owner(&["message", "p1", "five", "--wake"]);
    assert!(!woken.contains("error"), "{woken}");
}

impl Home {
    #[cfg(unix)]
    fn starts(&self, handle: &str) -> usize {
        let journal = std::fs::read_to_string(self.journal(handle)).unwrap();
        journal.matches("process.started").count()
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
fn it_is_told_of_no_file_that_it_cannot_read() {
    let home = Home::new();
    home.run(&["live"]);
    let_agents_start_agents(&home);
    two_that_reply_twice(&home);
    // As if it had been started in a sandbox, which this build doesn't do yet.
    home.wait_until("p2", |it| it.status == Status::Waiting);
    let shim = home.shim("p1");
    home.kill_daemon();
    let lock = loop {
        if let Some(lock) =
            ShimLock::try_acquire(&home.root.path().join("run/daemon.lock")).unwrap()
        {
            break lock;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let journal = home.journal("p1");
    let written = std::fs::read_to_string(&journal).unwrap();
    let sandboxed = written.replace(r#""sandbox":"default""#, r#""sandbox":"workspace-write""#);
    assert_ne!(written, sandboxed);
    std::fs::write(&journal, sandboxed).unwrap();
    drop(lock);
    assert_eq!(home.shim("p1"), shim);

    let ended = home.end("p1");
    let command = "(Another reply: meridian spawn show p2 --assignment ";
    assert!(ended.report.contains(command), "{}", ended.report);
    assert!(
        !ended.report.contains("threads/p2/answers"),
        "{}",
        ended.report
    );

    // A person's own look names the file, and the session is given what is in it.
    let state = home.root.path().canonicalize().unwrap().join("state");
    assert!(home.show("p2").report.contains("(Another reply: "));
    assert!(home.show("p2").report.contains("answers"));
    for command in ["show", "wait"] {
        let seen = home.as_limited(&["spawn", command, "p2"], &[]);
        assert!(!seen.contains(state.to_str().unwrap()), "{seen}");
        assert!(seen.contains("(Another reply:)\necho: two"), "{seen}");
    }
}

/// What the `meridian` tool answers to these arguments. The program that reads them isn't in the agent's sandbox.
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
fn the_tool_reads_no_file_for_it_that_is_closed_to_it() {
    let home = Home::new();
    home.run(&["live"]);
    let_agents_start_agents(&home);
    let work = home.work.path();
    let config = home.root.path().join("config.toml");
    std::fs::write(&config, "# a marker\n").unwrap();
    std::fs::write(work.join("own.md"), "of its own").unwrap();
    let prompt = |file: &Path| {
        let file = file.to_str().unwrap();
        let start = ["spawn", "--harness", "fake", "--prompt-file", file];
        by_tool(&home, &start)
    };
    let answer = prompt(&work.join("own.md"));
    assert!(answer.contains("echo: of its own"), "{answer}");

    let refused = |answer: String| {
        assert!(answer.contains("closed to agents"), "{answer}");
        assert!(!answer.contains("takes these commands"), "{answer}");
        assert!(!answer.contains("a marker"), "{answer}");
    };
    refused(prompt(&config));
    let config = config.to_str().unwrap();
    let start = ["spawn", "--harness", "fake", "--prompt", "one"];
    let its = ["--system-prompt-file", config];
    refused(by_tool(&home, &[&start[..], &its].concat()));
    #[cfg(unix)]
    {
        let link = work.join("link.md");
        std::os::unix::fs::symlink(config, &link).unwrap();
        refused(prompt(&link));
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

/// It writes in its work directory and in its project, and the daemon reads there.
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
