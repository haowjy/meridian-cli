//! What an agent goes by whose instructions changed while its session was there. Each harness keeps the first ones in its own
//! way, and so do the stand-ins for them.

#[path = "support/chats.rs"]
mod chats;
#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;

use chats::{CLAUDE, Chat};
use home::Home;
#[cfg(unix)]
use meridian::wire::Accepted;
use meridian::wire::ClientResponse;
use serde_json::Value;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
#[cfg(unix)]
use std::{process::Stdio, time::Duration};

/// With a directory of its own for what Claude saves.
struct Claude {
    home: Home,
    config: PathBuf,
}

impl Claude {
    fn new() -> Self {
        let home = Home::new();
        let config = home.work.path().join("claude");
        Self { home, config }
    }

    fn define(&self, text: &str) {
        self.home.define_agent(self.home.work.path(), text);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.home.command(args);
        command.env("CLAUDE_CONFIG_DIR", &self.config);
        command
    }

    /// Returns the arguments that Claude got.
    fn launch(&self, args: &[&str]) -> Vec<String> {
        let chat = Chat::start_with(self.command(args));
        let given = serde_json::from_str(&chat.given).unwrap();
        chat.exit();
        given
    }

    /// One that runs this to say its version.
    #[cfg(unix)]
    fn program(&self, name: &str, version: &str) -> String {
        let path = self.home.work.path().join(name);
        let version = format!("[ \"$1\" = --version ] && {{ {version}; exit; }}");
        let script = format!("#!/bin/sh\n{version}\nexec {} \"$@\"\n", CLAUDE[3]);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    /// The first chat, which Claude has saved.
    fn begin(&self) -> Vec<String> {
        let first = self.launch(&[&CLAUDE[..], &["--agent", "probe", "--model", "haiku"]].concat());
        let id = self.home.show("c1").native_id.unwrap();
        let saved = self.config.join("projects/of-this-one");
        std::fs::create_dir_all(&saved).unwrap();
        std::fs::write(saved.join(format!("{id}.jsonl")), "").unwrap();
        first
    }
}

fn is_renewed(given: &[String]) -> bool {
    let option = ["--system-prompt-snapshot", "off"];
    given.windows(2).any(|it| it == option)
}

/// Claude goes by what a conversation began with, unless each launch says otherwise.
#[test]
fn a_changed_claude_session_is_launched_so_for_good_and_another_as_ever() {
    let claude = Claude::new();
    let (home, define) = (&claude.home, |text: &str| claude.define(text));
    let launch = |args: &[&str]| claude.launch(args);
    define("Say RUBY.");
    let first = claude.begin();
    let unchanged = launch(&["--continue", "c1"]);
    assert!(!is_renewed(&first) && !is_renewed(&unchanged));
    // Only the model is another one.
    let other_model = launch(&["--continue", "c1", "--model", "opus"]);
    assert!(!is_renewed(&other_model), "{other_model:?}");

    define("Say COBALT.");
    assert_eq!(launch(&["--continue", "c1"]), other_model);
    for args in [
        &["--continue", "c1", "--model", "sonnet"][..],
        &["--continue", "c1"],
        &["--continue", "c1"],
    ] {
        home.kill_daemon();
        let given = launch(args);
        assert!(is_renewed(&given), "{args:?}: {given:?}");
    }
}

/// Its session can't be found for a while, and what is started in its place never runs.
#[test]
fn a_claude_session_that_failed_to_begin_again_is_not_taken_for_a_new_one() {
    let claude = Claude::new();
    claude.define("Say RUBY.");
    claude.begin();
    claude.define("Say COBALT.");
    let again = ["--continue", "c1", "--model", "sonnet"];
    let missing = [&again[..], &["--program", "/nowhere/claude"]].concat();
    let mut elsewhere = claude.command(&missing);
    elsewhere.env("CLAUDE_CONFIG_DIR", claude.config.join("empty"));
    let failed = home::said_by(&mut elsewhere);
    assert!(!failed.status.success(), "{failed:?}");
    // It is asked for its version, though that start went on with nothing.
    #[cfg(unix)]
    {
        let old = claude.program("old", "echo 2.1.252");
        let given = claude.launch(&["--continue", "c1", "--program", &old]);
        assert!(!is_renewed(&given), "{given:?}");
    }
    let given = claude.launch(&["--continue", "c1", "--program", CLAUDE[3]]);
    assert!(is_renewed(&given), "{given:?}");
}

/// Claude refuses to begin a session under an ID that it has saved one with.
#[test]
fn a_session_is_looked_for_where_the_configuration_has_it_saved() {
    let claude = Claude::new();
    claude.define("Say RUBY.");
    claude.begin();
    let goes_on = |command: Command| {
        let chat = Chat::start_with(command);
        assert!(chat.given.contains("--resume"), "{}", chat.given);
        chat.exit();
    };
    // Claude takes a relative one from where it runs.
    let relative = claude.config.file_name().unwrap();
    let mut exported = claude.home.command(&["--continue", "c1"]);
    exported.env("CLAUDE_CONFIG_DIR", relative);
    goes_on(exported);
    for set in [claude.config.as_os_str(), relative] {
        let config = format!("[env]\nCLAUDE_CONFIG_DIR = '{}'\n", set.display());
        std::fs::write(claude.home.root.path().join("config.toml"), config).unwrap();
        claude.home.run(&["config", "reload"]);
        goes_on(claude.home.command(&["--continue", "c1"]));
    }
}

/// What its CLI can do is asked before the fork, and its parent may go on by another CLI meanwhile.
#[cfg(unix)]
#[test]
fn a_fork_goes_by_the_cli_that_it_is_started_with() {
    let claude = Claude::new();
    let work = claude.home.work.path();
    let program = |name: &str, version: &str| claude.program(name, version);
    claude.define("Say RUBY.");
    claude.begin();
    claude.define("Say COBALT.");
    let new = program("new", "echo 99.0.0");
    let given = claude.launch(&["--continue", "c1", "--model", "sonnet", "--program", &new]);
    assert!(is_renewed(&given));

    let slow = "touch asked; while [ ! -e answer ]; do sleep 0.01; done; echo 99.0.0";
    program("new", slow);
    let mut fork = claude.command(&["spawn", "--bg", "--fork", "c1", "--prompt", "go", "--json"]);
    let fork = fork.stdout(Stdio::piped()).spawn().unwrap();
    while !work.join("asked").exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let old = program("old", "echo 2.0.0");
    assert!(!is_renewed(&claude.launch(&[
        "--continue",
        "c1",
        "--program",
        &old
    ])));
    std::fs::write(work.join("answer"), "").unwrap();
    let fork = home::output_of(fork);
    let accepted: Accepted = serde_json::from_slice(&fork.stdout).unwrap();
    let warned = |it: &String| it.contains("may keep its old ones");
    assert!(accepted.warnings.iter().any(warned), "{accepted:?}");
}

/// Codex goes by what is in a conversation's history.
#[test]
fn a_changed_codex_session_is_told_once_and_again_when_nobody_knows_that_it_was() {
    let home = Home::new();
    let define = |text: &str| {
        home.define_agent(home.work.path(), text);
        home.run(&["config", "reload", "--force"]);
    };
    let program = env!("CARGO_BIN_EXE_fake_agent");
    home.define_agent(home.work.path(), "Say RUBY.");
    let begin = ["spawn", "--bg", "--harness", "codex", "--program", program];
    let begin = [&begin[..], &["--agent", "probe", "--prompt", "go"]].concat();
    let handle = home.run(&begin);
    // What it was told last, and how often anew.
    let goes_by = |word: &str, times: u64| {
        let state = home.end(&handle);
        assert!(state.report.contains(word), "{state:?}");
        let id = state.native_id.unwrap();
        let history = home.root.path().join(format!("{id}.history"));
        let history: Value = serde_json::from_slice(&std::fs::read(history).unwrap()).unwrap();
        assert_eq!(history["added"], times, "{history}");
    };
    let go_on = || {
        home.run(&["spawn", "--bg", "--continue", &handle, "--prompt", "on"]);
    };
    goes_by("Say RUBY.", 0);
    go_on();
    goes_by("Say RUBY.", 0);

    define("Say COBALT.");
    for _ in 0..2 {
        go_on();
        goes_by("Say COBALT.", 1);
        home.kill_daemon();
    }
    // Codex is killed after it wrote them down and before it says so.
    define("Say AMBER.");
    let gone = home.root.path().join("gone");
    std::fs::write(&gone, "").unwrap();
    go_on();
    home.end(&handle);
    std::fs::remove_file(&gone).unwrap();
    for _ in 0..2 {
        go_on();
        goes_by("Say AMBER.", 3);
    }
    // Having none is news to it as well.
    define("");
    for _ in 0..2 {
        go_on();
        goes_by("", 4);
        assert!(!home.show(&handle).report.contains("AMBER"));
    }
}

/// A daemon of before that says nothing of whether a conversation has them, or what they are called.
#[test]
fn what_an_older_daemon_does_not_say_counts_as_lacking() {
    let said = r#"{"chat_instructions":{"file":"/x","told_by":null}}"#;
    let answer: ClientResponse = serde_json::from_str(said).unwrap();
    let ClientResponse::ChatInstructions {
        name, is_changed, ..
    } = answer
    else {
        panic!("{answer:?}")
    };
    assert_eq!((name, is_changed), (None, true));
}
