//! The variables that a project sets, which count only once their owner has seen them. Its owner sits at a real pseudo-terminal here.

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
    ClientHello, ClientRequest, ClientResponse, EnvReview, NewSpawn, Opening, SpawnFrom,
    SpawnRequest, Task,
};
use meridian_engine::adapter::HarnessKind;
use spawning::{AGENT, json as line, wait_for};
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

    fn review(&self) -> EnvReview {
        let project_root = Some(self.work.path().to_owned());
        let review = ClientRequest::ConfigReview { project_root };
        match self.ask(Claim::Owner, None, review) {
            ClientResponse::ConfigReview(Some(review)) => review,
            other => panic!("{other:?}"),
        }
    }

    /// Its owner's own command, at their terminal.
    #[cfg(unix)]
    fn at_terminal(&self, args: &[&str]) -> Terminal {
        Terminal::run(self.command(args))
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
        directory: None,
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

fn yes_to(shown: EnvReview) -> ClientRequest {
    ClientRequest::ConfigConfirm {
        place: shown.place,
        seen: shown.seen,
        counts: true,
    }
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
    home.confirm(home.work.path(), true);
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
    home.confirm(home.work.path(), true);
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
    assert_eq!(code, "changed_meanwhile");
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

/// By the command and by the request behind it.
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
    let looks = home.as_limited(&["config", "confirm"], &[]);
    assert!(looks.contains("it can only look"), "{looks}");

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
    let ClientResponse::Unconfirmed(env) = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(env.variables[0].value, "hidden");
    let shown = home.as_limited(&["config", "show"], &[]);
    assert!(shown.contains(HOW) && !shown.contains("hidden"), "{shown}");
    assert!(!home.state().join("confirmed.json").exists());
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
        home.confirm(home.work.path(), answer);
        home.output(&quiet);
    }
    home.run(&["config", "show"]);
    let mut left = vec![home.root.path().to_owned()];
    let mut files = 0;
    while let Some(place) = left.pop() {
        if place.is_symlink() {
            // To what a session works on.
        } else if place.is_dir() {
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

/// A work link would give the agent the clone even if the CLI's list of folders left it out.
#[test]
fn a_project_cannot_give_a_spawn_a_clone_before_its_owner_agrees() {
    let home = Home::new();
    let work = home.root.path().join("git/me-notes/work/item");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("__status.json"), "{}").unwrap();
    home.set("[context.work]\nsource = 'git'\nremote = 'git@host:me/notes'\npath = 'work'\n");
    let start = [
        "spawn",
        "--harness",
        "fake",
        "--program",
        AGENT,
        "--work",
        "item",
        "--prompt",
        "one",
    ];
    let project = meridian::config::load::resolve_project_identity(home.work.path(), None);
    let links = home
        .root
        .path()
        .join("projects")
        .join(project.id)
        .join("sessions");
    let before = home.output(&start);
    assert!(before.status.success());
    assert!(text(&before.stderr).contains(HOW));
    assert!(!links.join("p1/work").exists());
    home.confirm(home.work.path(), true);
    home.run(&start);
    assert_eq!(
        links.join("p2/work").canonicalize().unwrap(),
        work.canonicalize().unwrap()
    );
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
    home.confirm(home.work.path(), true);
    let after = home.report("one", &agent);
    assert!(after.contains("api=shared."), "{after}");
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

#[cfg(unix)]
#[test]
fn a_message_that_waits_for_an_answer_is_still_there_after() {
    let home = Home::new();
    home.unasked(&start());
    home.set("[idle]\nwake = 'never'\n[env]\nAPI = 'x'\n");
    assert!(!home.output(&["message", "p1", "later"]).status.success());
    let wake = ["message", "p1", "--wake", "--held", "h1"];
    let mut at = home.at_terminal(&wake);
    at.sees("", ASKS);
    at.end_input();
    assert!(!at.end().0);
    assert_eq!(home.show("p1").held.len(), 1);
    let mut at = home.at_terminal(&wake);
    at.sees("", ASKS);
    at.enter("yes");
    let (done, shown) = at.end();
    assert!(done, "{shown}");
    let woken = home.wait_until("p1", |it| it.report.contains("later"));
    assert!(woken.held.is_empty());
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
    assert!(done && shown.contains("They count"), "{shown}");
    let shown = home.unasked(&["config", "confirm", "--json"]);
    assert!(shown.contains("\"unconfirmed\":[]"), "{shown}");
}
