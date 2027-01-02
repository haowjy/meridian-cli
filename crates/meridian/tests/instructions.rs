//! What an agent goes by whose instructions changed while its session was there. Each harness keeps the first ones in its own
//! way, and so do the stand-ins for them.

#[path = "support/chats.rs"]
mod chats;
#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;

use chats::{CLAUDE, Chat};
use home::Home;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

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

/// To give it its instructions anew costs the whole prompt cache, and nobody would notice that it was for nothing.
#[test]
fn a_session_gets_its_profile_anew_only_for_another_effort() {
    let claude = Claude::new();
    let settings = claude.home.root.path().join("config.toml");
    std::fs::write(settings, "[primary]\neffort = \"high\"\n").unwrap();
    let effort = |given: &[String]| {
        let at = given.iter().position(|it| it == "--effort");
        at.map(|it| given[it + 1].clone())
    };
    claude.define("Say RUBY.");
    let first = claude.begin();
    assert_eq!(effort(&first).as_deref(), Some("high"), "{first:?}");

    claude.define("Say COBALT.");
    for same in [&[][..], &["--effort", "high"], &["--model", "claude/haiku"]] {
        let given = claude.launch(&[&["--continue", "c1"], same].concat());
        assert!(!is_renewed(&given), "{same:?}: {given:?}");
        assert_eq!(effort(&given).as_deref(), Some("high"), "{given:?}");
    }
    let low = claude.launch(&["--continue", "c1", "--effort", "low"]);
    assert!(is_renewed(&low), "{low:?}");
    assert_eq!(effort(&low).as_deref(), Some("low"), "{low:?}");

    // Mars names none where the model takes none.
    let policy = claude.home.work.path().join("policy.json");
    std::fs::write(policy, r#"{ "effort": null }"#).unwrap();
    let none = claude.launch(&["--continue", "c1", "--effort", "max"]);
    assert_eq!(effort(&none), None, "{none:?}");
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
    let (saved, away) = (claude.config.join("projects"), claude.config.join("away"));
    std::fs::rename(&saved, &away).unwrap();
    let failed = home::said_by(&mut claude.command(&missing));
    std::fs::rename(&away, &saved).unwrap();
    assert!(!failed.status.success(), "{failed:?}");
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
