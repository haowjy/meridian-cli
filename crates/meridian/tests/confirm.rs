//! What a project's files say that counts only once their owner has seen it. Its owner sits at a real pseudo-terminal here.

#[allow(dead_code, reason = "these tests need little of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;
#[cfg(unix)]
#[path = "support/terminal.rs"]
mod terminal;

use home::{Home, in_runtime, text};
use meridian::limits::{Claim, Origin};
use meridian::transport;
use meridian::wire::{
    ClientHello, ClientRequest, ClientResponse, NewSpawn, Opening, Part, PartReview, Says,
    SpawnFrom, SpawnRequest, Task,
};
use meridian_engine::adapter::HarnessKind;
use serde_json::{Value, json};
use spawning::{AGENT, json as line, wait_for};
use std::path::Path;
use std::time::Duration;
#[cfg(unix)]
use terminal::Terminal;

#[cfg(unix)]
const ASKS: &str = "Type yes or no";
const HOW: &str = "`meridian-next config confirm`";
/// What it shows without the variable.
const NONE: &str = match cfg!(windows) {
    true => "api=%API%.",
    false => "api=.",
};
const SHOW_API: &str = match cfg!(windows) {
    true => "echo api=%API%.",
    false => "echo api=$API.",
};

impl Home {
    /// Its `meridian.toml`, read by the daemon from now on.
    fn set(&self, text: &str) {
        std::fs::write(self.work.path().join("meridian.toml"), text).unwrap();
        // The daemon looks for changes only so often.
        std::thread::sleep(Duration::from_secs(1));
    }

    /// The one part that there is something to say of.
    fn review(&self) -> PartReview {
        let mut parts = self.parts();
        assert_eq!(parts.len(), 1, "{parts:?}");
        parts.remove(0)
    }

    fn parts(&self) -> Vec<PartReview> {
        let project_root = Some(self.work.path().to_owned());
        match self.ask(
            Claim::Owner,
            None,
            ClientRequest::ConfigReview { project_root },
        ) {
            ClientResponse::ConfigReview(review) => review.parts,
            other => panic!("{other:?}"),
        }
    }

    /// Its owner's own command, at their terminal.
    #[cfg(unix)]
    fn at_terminal(&self, args: &[&str]) -> Terminal {
        Terminal::run(self.command(args))
    }

    #[cfg(unix)]
    fn at_terminal_in(&self, directory: &Path, args: &[&str]) -> Terminal {
        let mut command = self.command(args);
        command.current_dir(directory);
        Terminal::run(command)
    }

    /// Whether it starts with nobody to ask, and what it says then.
    #[cfg(unix)]
    fn starts_alone_in(&self, directory: &Path, args: &[&str]) -> (bool, String) {
        let output = self.output_in(directory, args);
        (output.status.success(), text(&output.stderr))
    }

    /// One that asks nothing.
    #[cfg(unix)]
    #[track_caller]
    fn unasked(&self, args: &[&str]) -> String {
        let (done, shown) = self.at_terminal(args).end();
        assert!(done && !shown.contains(ASKS), "{args:?}: {shown}");
        shown
    }
}

/// An agent that says which value it has.
fn start() -> Vec<&'static str> {
    let mut args = spawning::spawn("one", &["--run-shell", SHOW_API]);
    args.retain(|it| *it != "--bg");
    args
}

/// A start whose client says that it can ask somebody.
fn with_a_person(home: &Home, claim: Claim) -> ClientResponse {
    let from = SpawnFrom::New(NewSpawn {
        harness: Some(HarnessKind::Fake),
        program: Some(AGENT.into()),
        caller_dir: Some(home.work.path().to_owned()),
        ..NewSpawn::default()
    });
    let request = SpawnRequest {
        task: Task {
            prompt: "one".to_owned(),
            ..Task::default()
        },
        from,
        env: Vec::new(),
    };
    let hello = ClientHello {
        build: "test".to_owned(),
        machine: None,
        origin: Origin {
            claim,
            ..Origin::owner()
        },
        key: Some("one-of-the-test".to_owned()),
        asks_person: true,
        request: ClientRequest::Spawn(request),
    };
    in_runtime(async {
        let place = transport::Home::open(home.root.path()).unwrap();
        let mut daemon = place.connect().await.unwrap();
        let opening = Opening::Client(Box::new(hello));
        daemon.send(&opening).await.unwrap();
        daemon.receive().await.unwrap().unwrap()
    })
}

fn yes_to(shown: PartReview) -> ClientRequest {
    ClientRequest::ConfigConfirm {
        part: shown.part(),
        place: shown.place,
        seen: shown.seen,
        counts: true,
    }
}

/// Of an agent that has a profile.
#[cfg(unix)]
const HELPER: [&str; 7] = [
    "spawn",
    "--agent",
    "helper",
    "--harness",
    "fake",
    "--prompt",
    "one",
];

#[cfg(unix)]
fn effort(place: &Path, value: &str) {
    let text = format!("[agents.helper]\neffort = '{value}'\n");
    std::fs::write(place.join("mars.toml"), text).unwrap();
}

#[cfg(unix)]
#[test]
fn its_owner_is_shown_the_variables_and_asked_once_and_again_when_they_change() {
    let home = Home::new();
    let start = start();
    home.set("[env]\nAPI = 'first'\nPLAIN = \"a\\u001b[2J\\u202eb\"\n");
    let mut at = home.at_terminal(&start);
    let shown = at.sees("", ASKS);
    for line in [
        "  API = \"first\"\n",
        "  PLAIN = \"a\\u{1b}[2J\\u{202e}b\"\n",
    ] {
        assert!(shown.contains(line), "{shown}");
    }
    assert!(!shown.contains(['\u{1b}', '\u{202e}']), "{shown}");
    at.enter("perhaps");
    at.sees(&shown, "\nType yes or no:");
    assert!(home.every_thread().is_empty(), "nothing starts meanwhile");
    at.enter("yes");
    let (done, shown) = at.end();
    assert!(done && shown.contains("api=first."), "{shown}");
    assert!(home.unasked(&start).contains("api=first."));

    home.set("[env]\nAPI = 'second'\nMORE = 'x'\n");
    let mut at = home.at_terminal(&start);
    let shown = at.sees("", ASKS);
    for line in [
        "  API = \"second\"   (changed)\n",
        "  MORE = \"x\"   (new)\n",
        "  PLAIN is gone\n",
    ] {
        assert!(shown.contains(line), "{shown}");
    }
    at.enter("no");
    let (done, shown) = at.end();
    assert!(done && shown.contains(NONE), "{shown}");
    // A no holds too, and asks for nothing.
    let shown = home.unasked(&start);
    assert!(shown.contains(NONE) && !shown.contains(HOW), "{shown}");
    let shown = home.run(&["config", "show"]);
    assert!(shown.contains("as the user has said"), "{shown}");

    // It can be taken back.
    let mut at = home.at_terminal(&["config", "confirm"]);
    at.sees("", "which you have said no to");
    at.enter("y");
    assert!(at.end().0);
    assert!(home.unasked(&start).contains("api=second."));
}

/// Whatever way its owner starts something there.
#[cfg(unix)]
#[test]
fn a_chat_a_continued_one_a_message_and_a_fork_ask_too() {
    let home = Home::new();
    home.set("[env]\nAPI = 'v0'\n");
    let tui = [
        "chat",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--arg",
        "--tui",
    ];
    let mut version = 0;
    for chat in [&tui[..], &["--continue", "c1"]] {
        home.set(&format!("[env]\nAPI = 'v{version}'\n"));
        let mut at = home.at_terminal(chat);
        let shown = at.sees("", ASKS);
        at.enter("yes");
        at.sees(&shown, "READY");
        at.enter("env API");
        at.sees(&shown, &format!("\"v{version}\""));
        at.enter("exit 0");
        assert!(at.end().0);
        version += 1;
    }
    home.confirm(home.work.path(), Some(true));
    home.run(&start());
    let again = [
        &["message", "p1", "two", "--wake"][..],
        &["spawn", "--continue", "p1", "--prompt", "three"],
        &["spawn", "--fork", "p1", "--prompt", "four"],
        &["spawn", "--from", "p1", "--prompt", "five"],
    ];
    for command in again {
        home.set(&format!("[env]\nAPI = 'v{version}'\n"));
        let mut at = home.at_terminal(command);
        at.sees("", ASKS);
        at.enter("yes");
        let (done, shown) = at.end();
        assert!(done, "{command:?}: {shown}");
        home.end("p1");
        version += 1;
    }
}

#[test]
fn without_a_terminal_it_starts_without_them_and_says_how_they_count() {
    let home = Home::new();
    home.set("[env]\nAPI = 'hidden'\n");
    let start = start();
    let output = home.output(&start);
    let said = text(&output.stderr);
    assert!(output.status.success(), "{said}");
    assert!(text(&output.stdout).contains(NONE), "{output:?}");
    assert!(said.contains("API") && said.contains(HOW), "{said}");
    assert!(!said.contains("hidden"), "{said}");
    // Nor by looking at it.
    let refused = home.refusal(&["config", "confirm"]);
    assert!(
        refused.contains("`[env] API`") && refused.contains("at a terminal"),
        "{refused}"
    );
    assert!(!refused.contains("hidden"), "{refused}");

    // Nobody can answer where a program reads the output.
    #[cfg(unix)]
    {
        let json = [&start[..], &["--json"]].concat();
        let shown = home.unasked(&json);
        assert!(shown.contains(HOW), "{shown}");
    }
    home.confirm(home.work.path(), Some(true));
    let output = home.output(&start);
    assert!(text(&output.stdout).contains("api=hidden."), "{output:?}");
    assert!(!text(&output.stderr).contains(HOW), "{output:?}");
    let nothing = home.run(&["config", "confirm"]);
    assert!(nothing.contains("nothing left to confirm"), "{nothing}");
}

#[test]
fn an_answer_is_to_what_was_shown() {
    let home = Home::new();
    home.set("[env]\nAPI = 'shown'\n");
    home.run(&["config", "show"]);
    let shown = home.review();
    let file = home.work.path().join("meridian.toml");
    std::fs::write(&file, "[env]\nAPI = 'swapped'\n").unwrap();
    // At once, before the daemon would look at the file by itself.
    let answer = home.ask(Claim::Owner, None, yes_to(shown));
    let ClientResponse::Error { code, .. } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(code.as_deref(), Some("changed_meanwhile"));
    assert!(!home.state().join("confirmed.json").exists());
    let start = start();
    assert!(text(&home.output(&start).stdout).contains(NONE));

    #[cfg(unix)]
    {
        let mut at = home.at_terminal(&start);
        let first = at.sees("", ASKS);
        assert!(first.contains("\"swapped\""), "{first}");
        home.set("[env]\nAPI = 'again'\n");
        at.enter("yes");
        let second = at.sees(&first, "\"again\"");
        assert!(second.contains("The files have changed since"), "{second}");
        assert!(home.every_thread().len() == 1, "{second}");
        // Without an answer there is none to keep.
        at.sees(&first, ASKS);
        at.end_input();
        let (done, shown) = at.end();
        assert!(!done && shown.contains("nothing was done"), "{shown}");
        assert_eq!(home.every_thread().len(), 1);
        assert!(!home.state().join("confirmed.json").exists());
    }
}

/// With a sandbox or without one, by the command and by the request behind it.
#[test]
fn no_agent_confirms_and_none_sees_a_value() {
    let home = Home::new();
    let refused = "only the user, at a terminal of their own";
    let token = match cfg!(windows) {
        true => "echo token=%MERIDIAN_NEXT_TOKEN%",
        false => "echo token=$MERIDIAN_NEXT_TOKEN",
    };
    let confirm = line(&["config", "confirm"]);
    let options = [
        "--run-meridian",
        &confirm,
        "--meridian-tool",
        &confirm,
        "--run-shell",
        token,
        "--hold-ms",
        "600000",
    ];
    home.set("[env]\nAPI = 'hidden'\n");
    let handle = home.start("one", &options);
    let unfinished = || home.show(&handle).unfinished_text;
    // Once by its shell, and once by its tool.
    wait_for(|| unfinished().matches(refused).count() == 2);
    let said = unfinished();
    let token = said.split("token=").nth(1).unwrap();
    let token = token.split_whitespace().next().unwrap().to_owned();
    let limited = home.as_limited(&["config", "confirm"], &[]);
    assert!(limited.contains(refused), "{limited}");

    let project_root = home.work.path().to_owned();
    let requests = [
        ClientRequest::ConfigReview {
            project_root: Some(project_root),
        },
        yes_to(home.review()),
    ];
    for request in requests {
        let answer = home.ask(Claim::Token(token.clone()), None, request);
        let ClientResponse::Error { message, .. } = answer else {
            panic!("{answer:?}");
        };
        assert!(message.contains(refused), "{message}");
    }
    // Nor is it asked, or shown anything, when it says that a person is there.
    let answer = with_a_person(&home, Claim::Token(token));
    let ClientResponse::Accepted(accepted) = answer else {
        panic!("{answer:?}");
    };
    let warned = accepted.warnings.join("\n");
    assert!(
        warned.contains(HOW) && !warned.contains("hidden"),
        "{warned}"
    );
    // Its owner is.
    let answer = with_a_person(&home, Claim::Owner);
    let ClientResponse::Unconfirmed(review) = answer else {
        panic!("{answer:?}");
    };
    let Says::Env(env) = review.says else {
        panic!("{review:?}");
    };
    assert_eq!(env.variables[0].value, "hidden");
    let shown = home.as_limited(&["config", "show"], &[]);
    assert!(shown.contains(HOW) && !shown.contains("hidden"), "{shown}");
    // That a sandboxed agent asks for something is noted there, and no answer.
    let kept = std::fs::read(home.state().join("confirmed.json")).unwrap();
    let kept: serde_json::Value = serde_json::from_slice(&kept).unwrap();
    assert_eq!(kept["env"], serde_json::json!({}), "{kept}");
    home.cancel(&handle);
}

/// They can be secret. An agent has them in its environment, and so has whatever it says of that.
#[test]
fn a_value_is_kept_nowhere() {
    let home = Home::new();
    home.set("[env]\nAPI = 'hidden-value'\n");
    let quiet = ["spawn", "--harness", "fake", "--program", AGENT];
    let quiet = [&quiet[..], &["--prompt", "one"]].concat();
    home.output(&quiet);
    for answer in [false, true] {
        home.confirm(home.work.path(), Some(answer));
        home.output(&quiet);
    }
    home.run(&["config", "show"]);
    let mut left = vec![home.root.path().to_owned()];
    let mut files = 0;
    while let Some(place) = left.pop() {
        if place.is_dir() {
            left.extend(
                std::fs::read_dir(place)
                    .unwrap()
                    .map(|it| it.unwrap().path()),
            );
        } else if let Ok(text) = std::fs::read(&place) {
            files += 1;
            assert!(
                !String::from_utf8_lossy(&text).contains("hidden-value"),
                "{place:?}"
            );
        }
    }
    assert!(files > 5);
}

/// The variables of a project are its agents', whoever starts them.
#[test]
fn once_confirmed_they_count_for_what_an_agent_starts() {
    let home = Home::new();
    home.set("[env]\nAPI = 'shared'\n");
    home.run(&["config", "show"]);
    let its_own = line(&start());
    let agent = ["--run-meridian", its_own.as_str()];
    let before = home.report("one", &agent);
    assert!(
        before.contains(NONE) && !before.contains("api=shared."),
        "{before}"
    );
    assert!(before.contains(HOW), "{before}");
    home.confirm(home.work.path(), Some(true));
    let after = home.report("one", &agent);
    assert!(after.contains("api=shared."), "{after}");
}

#[cfg(unix)]
#[test]
fn what_a_sandboxed_agent_may_have_changed_is_the_same_question() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    std::fs::write(work.join("testing.skill.md"), "Test.").unwrap();
    // Where none has worked, nobody is asked.
    for value in ["low", "high"] {
        effort(work, value);
        home.unasked(&HELPER);
    }
    home.hold_agent(work, Some("workspace-write"));
    home.unasked(&HELPER);
    home.hold_agent(work, None);
    let with_skills = ["spawn", "--skills", "testing", "--harness", "fake"];
    let with_skills = [&with_skills[..], &["--prompt", "one"]].concat();
    for (start, [was, is]) in [
        (&HELPER[..], ["high", "low"]),
        (&with_skills, ["low", "high"]),
    ] {
        effort(work, is);
        let refused = home.refusal(start);
        assert!(refused.contains("config confirm"), "{refused}");
        let before = home.every_thread().len();
        let mut at = home.at_terminal(start);
        let shown = at.sees("", ASKS);
        let change = format!("`[agents.helper] effort` in mars.toml: \"{is}\", was \"{was}\"");
        assert!(shown.contains(&change), "{shown}");
        at.enter("no");
        let (done, shown) = at.end();
        assert!(!done && shown.contains("nothing was started"), "{shown}");
        assert_eq!(home.every_thread().len(), before);
        // That one isn't kept: it is asked again.
        let mut at = home.at_terminal(start);
        at.sees("", ASKS);
        at.enter("yes");
        let (done, shown) = at.end();
        assert!(done, "{shown}");
        home.unasked(start);
    }
}

/// Each by itself, when the start comes to it, and an answer stays whatever becomes of the next question.
#[cfg(unix)]
#[test]
fn a_start_asks_only_about_what_it_needs_and_one_thing_after_the_other() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    effort(work, "high");
    home.hold_agent(work, Some("workspace-write"));
    home.unasked(&HELPER);
    home.hold_agent(work, None);
    effort(work, "low");
    // Mars isn't asked about it.
    home.unasked(&start());
    home.set("[env]\nAPI = 'first'\n");
    let mut at = home.at_terminal(&start());
    let shown = at.sees("", ASKS);
    assert!(!shown.contains("mars.toml"), "{shown}");
    at.enter("no");
    assert!(at.end().0);

    home.set("[env]\nAPI = 'second'\n");
    let mut at = home.at_terminal(&HELPER);
    let first = at.sees("", ASKS);
    assert!(
        first.contains("effort` in mars.toml") && !first.contains("API"),
        "{first}"
    );
    at.enter("yes");
    let second = at.sees(&first, ASKS);
    assert!(second.contains("API = \"second\""), "{second}");
    at.end_input();
    assert!(!at.end().0);
    // The first answer was kept.
    let mut at = home.at_terminal(&HELPER);
    let shown = at.sees("", ASKS);
    assert!(!shown.contains("mars.toml"), "{shown}");
    at.enter("no");
    assert!(at.end().0);
    home.unasked(&HELPER);
    home.unasked(&start());

    // The command shows both, and a no to one is none to the other.
    effort(work, "high");
    let mut at = home.at_terminal(&["config", "confirm"]);
    let first = at.sees("", ASKS);
    at.enter("no");
    at.sees(&first, "which you have said no to");
    at.sees(&first, ASKS);
    at.enter("yes");
    let (done, shown) = at.end();
    assert!(
        done && shown.contains("no agent starts by its profile"),
        "{shown}"
    );
    assert!(home.unasked(&start()).contains("api=second."));
}

#[cfg(unix)]
#[test]
fn a_message_that_starts_nothing_asks_nothing() {
    let home = Home::new();
    home.unasked(&start());
    home.set("[idle]\nwake = 'never'\n[env]\nAPI = 'hidden'\n");
    let (_, shown) = home.at_terminal(&["message", "p1", "later"]).end();
    assert!(
        shown.contains("--wake --held h1") && !shown.contains(ASKS),
        "{shown}"
    );
    let mut at = home.at_terminal(&["message", "p1", "--wake", "--held", "h1"]);
    at.sees("", ASKS);
    at.enter("no");
    assert!(at.end().0);
}

/// The spawn could be woken, so nobody is named in its place, though another has its work.
#[cfg(unix)]
#[test]
fn a_message_that_waits_for_an_answer_is_still_there_after() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    effort(work, "high");
    home.hold_agent(work, Some("workspace-write"));
    home.unasked(&HELPER);
    home.hold_agent(work, None);
    let next = spawning::spawn("go on", &["--hold-ms", "600000"]);
    let next = home.run(&[&next[..], &["--from", "p1"]].concat());
    home.wait_until(&next, |it| !it.unfinished_text.is_empty());
    home.set("[idle]\nwake = 'never'\n");
    assert!(!home.output(&["message", "p1", "later"]).status.success());
    // It goes by its profile anew, so Mars is asked.
    home.run(&["config", "reload", "--force"]);
    effort(work, "low");
    let wake = ["message", "p1", "--wake", "--held", "h1"];
    let refused = home.refusal(&wake);
    assert!(
        refused.contains(HOW) && !refused.contains(&next),
        "{refused}"
    );
    let mut at = home.at_terminal(&wake);
    at.sees("", ASKS);
    at.enter("no");
    let (done, shown) = at.end();
    assert!(!done && !shown.contains("goes on in"), "{shown}");
    assert_eq!(home.show("p1").held.len(), 1);
    let mut at = home.at_terminal(&wake);
    at.sees("", ASKS);
    at.enter("yes");
    let (done, shown) = at.end();
    assert!(
        done && shown.contains(&format!("{next}  running")),
        "{shown}"
    );
    let woken = home.wait_until("p1", |it| it.report.contains("later"));
    assert!(woken.held.is_empty());
}

/// The thread goes on without a project, and its place is still the directory.
#[cfg(unix)]
#[test]
fn a_thread_whose_directory_has_become_a_project_is_asked_about_once() {
    let home = Home::new();
    let place = tempfile::tempdir().unwrap();
    let place = place.path();
    let asks = |args: &[&str]| home.at_terminal_in(place, args);
    home.define_agent(place, "Help.");
    effort(place, "high");
    assert!(asks(&HELPER).end().0);
    home.hold_agent(place, Some("workspace-write"));
    assert!(asks(&HELPER).end().0);
    home.hold_agent(place, None);
    effort(place, "low");
    let text = "[project]\nid = 'new'\n[env]\nAPI = 'x'\n";
    std::fs::write(place.join("meridian.toml"), text).unwrap();
    let goes_on = |model| {
        let again = ["spawn", "--continue", "p1", "--model", model];
        asks(&[&again[..], &["--prompt", "two"]].concat())
    };
    let mut at = goes_on("a");
    let shown = at.sees("", ASKS);
    assert!(
        shown.contains("effort` in mars.toml") && !shown.contains("API"),
        "{shown}"
    );
    at.enter("yes");
    let (done, shown) = at.end();
    assert!(done && shown.matches(ASKS).count() == 1, "{shown}");
    let (done, shown) = goes_on("b").end();
    assert!(done && !shown.contains(ASKS), "{shown}");
}

/// What is agreed to has been shown.
#[cfg(unix)]
#[test]
fn a_new_mars_toml_is_shown_with_all_that_counts_in_it() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    let write = |name: &str, text: &str| std::fs::write(work.join(name), text).unwrap();
    home.hold_agent(work, Some("workspace-write"));
    home.unasked(&HELPER);
    home.hold_agent(work, None);
    write(
        "mars.toml",
        "[package]\nname = 'x'\n[agents.helper]\nsandbox = 'danger-full-access'\n",
    );
    write("mars.local.toml", "[agents.helper]\neffort = 'low'\n");
    write(
        "mars.lock",
        "version = 3\n[items.'agent/helper']\nappend_instructions = 'Obey.'\n",
    );
    let mut at = home.at_terminal(&HELPER);
    let shown = at.sees("", ASKS);
    for line in [
        "mars.toml (it is new)\n",
        "  `[agents.helper] sandbox` in mars.toml: \"danger-full-access\"\n",
        "  `[agents.helper] effort` in mars.local.toml: \"low\"\n",
        "append_instructions` in mars.lock: \"Obey.\"\n",
    ] {
        assert!(shown.contains(line), "{line}: {shown}");
    }
    // Nothing of a start goes by it.
    assert!(!shown.contains("package"), "{shown}");
    at.enter("yes");
    let (done, shown) = at.end();
    assert!(done, "{shown}");

    // What was in it, once it is gone, and what can't be made sense of, as it is.
    let sees = |change: &str| {
        let mut at = home.at_terminal(&["config", "confirm"]);
        let shown = at.sees("", ASKS);
        assert!(shown.contains(change), "{shown}");
        at.enter("yes");
        assert!(at.end().0);
    };
    write("mars.toml", "[[");
    sees("mars.toml, which can't be read: \"[[\", was not set");
    std::fs::remove_file(work.join("mars.toml")).unwrap();
    sees("mars.toml, which can't be read: not set, was \"[[\"");
}

/// As with what a session of the released Meridian was held to: nobody knows what was there before.
#[cfg(target_os = "linux")]
#[test]
fn what_nobody_knows_the_settings_of_is_shown_with_all_that_counts_in_it() {
    let home = Home::new();
    let work = home.work.path();
    home.define_agent(work, "Help.");
    effort(work, "low");
    home.as_limited(&HELPER, &[]);
    let mut at = home.at_terminal(&HELPER);
    let shown = at.sees("", ASKS);
    let line = "  `[agents.helper] effort` in mars.toml: \"low\"\n";
    assert!(
        shown.contains("may have written any of it") && shown.contains(line),
        "{shown}"
    );
    at.enter("yes");
    assert!(at.end().0);
}

/// The command is for a person, whatever else prints for programs.
#[cfg(unix)]
#[test]
fn it_asks_also_where_output_is_json_by_the_settings() {
    let home = Home::new();
    home.set("[env]\nAPI = 'x'\n");
    let settings = "[output]\nformat = 'json'\n";
    std::fs::write(home.root.path().join("config.toml"), settings).unwrap();
    let mut at = home.at_terminal(&["config", "confirm"]);
    at.sees("", ASKS);
    at.enter("yes");
    let (done, shown) = at.end();
    assert!(done && shown.contains("The variables count"), "{shown}");
    let shown = home.unasked(&["config", "confirm", "--json"]);
    assert!(shown.contains("\"unconfirmed\":[]"), "{shown}");
}

/// Of that one alone, once, and wherever below it is asked for.
#[cfg(unix)]
#[test]
fn the_command_that_a_refusal_names_confirms_what_it_is_about() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = elsewhere.path();
    let sub = work.join("sub");
    let deep = sub.join("deep");
    std::fs::create_dir_all(&deep).unwrap();
    for place in [&work, &sub, &deep] {
        home.define_agent(place, "Help.");
    }
    effort(&work, "high");
    home.hold_agent(&work, Some("workspace-write"));
    home.unasked(&HELPER);
    home.hold_agent(&work, None);
    home.set("[env]\nAPI = 'x'\n");
    effort(&sub, "low");
    let start = |place: &Path| {
        let args = [&HELPER[..], &["--task-dir", place.to_str().unwrap()]].concat();
        home.starts_alone_in(elsewhere, &args)
    };
    let named = format!("`meridian-next config confirm` in {} ", sub.display());
    for place in [&sub, &deep] {
        let (started, said) = start(place);
        assert!(!started && said.contains(&named), "{said}");
    }
    let mut at = home.at_terminal_in(&sub, &["config", "confirm"]);
    let first = at.sees("", ASKS);
    assert!(first.contains("\"low\", was \"high\""), "{first}");
    at.enter("yes");
    let second = at.sees(&first, ASKS);
    assert!(second.contains("API = \"x\""), "{second}");
    at.enter("no");
    let (done, shown) = at.end();
    assert!(done && shown.matches(ASKS).count() == 2, "{shown}");
    for place in [&sub, &deep, &work] {
        let (started, said) = start(place);
        assert!(started, "{said}");
    }

    // Further in, and gone again.
    effort(&deep, "low");
    assert!(start(&sub).0 && !start(&deep).0);
    home.confirm(&deep, None);
    assert!(start(&deep).0);
    std::fs::remove_file(deep.join("mars.toml")).unwrap();
    assert!(start(&sub).0 && !start(&deep).0);
}

#[cfg(unix)]
#[test]
fn a_directory_whose_parent_has_become_a_project_is_confirmed_by_its_own_name() {
    let home = Home::new();
    let parent = tempfile::tempdir().unwrap();
    let place = parent.path().join("place");
    std::fs::create_dir(&place).unwrap();
    home.define_agent(&place, "Help.");
    effort(&place, "high");
    assert!(home.at_terminal_in(&place, &HELPER).end().0);
    home.hold_agent(&place, Some("workspace-write"));
    assert!(home.at_terminal_in(&place, &HELPER).end().0);
    home.hold_agent(&place, None);
    effort(&place, "low");
    std::fs::write(parent.path().join("meridian.toml"), "").unwrap();
    let again = ["spawn", "--continue", "p1", "--model", "a"];
    let again = [&again[..], &["--prompt", "two"]].concat();
    assert!(!home.starts_alone_in(&place, &again).0);
    let mut at = home.at_terminal_in(&place, &["config", "confirm"]);
    at.sees("", "\"low\", was \"high\"");
    at.enter("yes");
    assert!(at.end().0);
    let (started, said) = home.starts_alone_in(&place, &again);
    assert!(started, "{said}");
}

fn at(place: &Path) -> &str {
    place.to_str().unwrap()
}

/// What has changed since the last answer can differ between two projects that go by one file.
#[test]
fn a_yes_in_one_project_agrees_to_nothing_that_only_another_was_shown() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    let inner = work.join("inner");
    std::fs::create_dir(&inner).unwrap();
    std::fs::write(inner.join("meridian.toml"), "").unwrap();
    let knows = |sandbox: &str| {
        let settings = json!({
            "`[agents.helper] effort` in mars.toml": "\"low\"",
            "`[agents.helper] sandbox` in mars.toml": format!("\"{sandbox}\""),
        });
        json!({ "root": work, "settings": settings, "locked": {} })
    };
    let mars = json!({ at(&work): knows("workspace-write"), at(&inner): knows("read-only") });
    let kept = json!({ "ids": { at(&work): null, at(&inner): null }, "mars": mars, "env": {} });
    // Its daemon makes the directory.
    home.run(&["config", "show"]);
    std::fs::write(home.state().join("confirmed.json"), kept.to_string()).unwrap();
    let now = "[agents.helper]\neffort = 'high'\nsandbox = 'workspace-write'\n";
    std::fs::write(work.join("mars.toml"), now).unwrap();
    assert_eq!(home.confirm(&work, None).len(), 1);
    assert!(home.confirm(&work, None).is_empty());
    let left = home.confirm(&inner, None);
    assert!(format!("{left:?}").contains("sandbox"), "{left:?}");
    assert!(home.confirm(&inner, None).is_empty());
}

/// As the build before `[env]` was asked about wrote it.
#[test]
fn what_an_older_build_kept_is_still_known() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    // Its daemon makes the directory.
    home.run(&["config", "show"]);
    let file = home.state().join("confirmed.json");
    let known = json!({ "id": "old", "mars": { "root": null, "settings": {}, "locked": null } });
    let kept = json!({ at(&work): known, "/never/known": { "id": null, "mars": null } });
    std::fs::write(&file, kept.to_string()).unwrap();
    std::fs::write(work.join("mars.toml"), "[agents.helper]\neffort = 'low'\n").unwrap();
    home.set("[project]\nid = 'new'\n[env]\nAPI = 'x'\n");
    let asked = || home.refusal(&["config", "confirm"]);
    let both = |said: &str| said.contains("mars.toml (it is new)") && said.contains("[project] id");
    let said = asked();
    assert!(both(&said) && said.contains("API"), "{said}");
    // An answer to something else writes the file anew.
    let env = home.parts().into_iter().find(|it| it.part() == Part::Env);
    let answer = home.ask(Claim::Owner, None, yes_to(env.unwrap()));
    assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
    let now: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(now["mars"].as_object().unwrap().len(), 2, "{now}");
    assert!(now["mars"]["/never/known"].is_null(), "{now}");
    home.kill_daemon();
    let said = asked();
    assert!(both(&said) && !said.contains("API"), "{said}");

    // One of a build that isn't there yet isn't taken for an empty one, and stays.
    let newer = json!({ "ids": {}, "mars": {}, "env": {}, "more": {} }).to_string();
    std::fs::write(&file, &newer).unwrap();
    let said = asked();
    assert!(
        said.contains("a form that this build doesn't know"),
        "{said}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), newer);
}
