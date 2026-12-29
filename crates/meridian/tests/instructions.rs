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

/// Claude goes by what a conversation began with, unless each launch says otherwise.
#[test]
fn a_changed_claude_session_is_launched_so_for_good_and_another_as_ever() {
    let home = Home::new();
    let define = |text: &str| home.define_agent(home.work.path(), text);
    let config = home.work.path().join("claude");
    let launch = |args: &[&str]| {
        let mut command = home.command(args);
        command.env("CLAUDE_CONFIG_DIR", &config);
        let chat = Chat::start_with(command);
        let given: Vec<String> = serde_json::from_str(&chat.given).unwrap();
        chat.exit();
        given
    };
    let is_renewed = |given: &[String]| {
        let option = ["--system-prompt-snapshot", "off"];
        given.windows(2).any(|it| it == option)
    };
    define("Say RUBY.");
    let first = launch(&[&CLAUDE[..], &["--agent", "probe", "--model", "haiku"]].concat());
    let id = home.show("c1").native_id.unwrap();
    let saved = config.join("projects/of-this-one");
    std::fs::create_dir_all(&saved).unwrap();
    std::fs::write(saved.join(format!("{id}.jsonl")), "").unwrap();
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
}
