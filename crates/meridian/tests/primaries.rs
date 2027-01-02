//! Chats through the command line: a fake TUI that has a terminal to itself, with `meridian-next` and the
//! daemon killed beside it.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;

use chats::{CLAUDE, CODEX, Chat, Codex, PI};
use home::{Home, Lines, end_of, in_runtime, kill, output_of, said_by, text};
use meridian::config::load::resolve_project_identity;
use meridian::limits::{Claim, Origin};
use meridian::transport::{self, DaemonKey};
use meridian::wire::{ClientRequest, ClientResponse, ShimOf, Status};
use meridian_engine::plain_path;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

const TUI: [&str; 7] = [
    "chat",
    "--harness",
    "fake",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
    "--arg",
    "--tui",
];

/// Its streams are pipes here, which it inherits as it does a terminal, so this runs on every system.
#[test]
fn a_chat_outlives_what_runs_beside_it_and_can_be_continued() {
    let home = Home::new();
    let chat = |args: &[&str]| {
        let mut command = home.command(args);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut chat = command.spawn().unwrap();
        let lines = Lines::of(chat.stdout.take().unwrap());
        let first = lines.next("its start").unwrap();
        (chat, lines, first)
    };
    let (mut next, lines, _) = chat(&TUI);
    let begun = home.show("c1");
    assert_eq!(begun.status, Status::Running);
    assert!(begun.assignment.is_empty() && begun.native_id.is_some() && !begun.ended);
    for args in [
        &["--continue", "c1"][..],
        &["spawn", "cancel", "c1"],
        &["spawn", "wait", "c1"],
    ] {
        let refusal = home.refusal(args);
        let expected = ["is still running", "is a person's chat"];
        assert!(expected.iter().any(|it| refusal.contains(it)), "{refusal}");
    }
    home.kill_daemon();
    writeln!(next.stdin.as_mut().unwrap(), "exit 7").unwrap();
    assert!(lines.next("exit 7").is_none());
    assert_eq!(end_of(&mut next, "exit 7").code(), Some(7));
    // Without a wait: the command ends only once the chat has.
    let ended = home.show("c1");
    assert!(ended.ended);
    assert_eq!((ended.status, ended.exit_code), (Status::Failed, Some(7)));

    let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
    assert!(!journal.contains("c1.1."), "a token is on disk: {journal}");

    let (mut next, lines, _) = chat(&["--continue", "c1"]);
    let continued = home.show("c1");
    assert_eq!(continued.status, Status::Running);
    assert_eq!(continued.native_id, begun.native_id);
    let mut stdin = next.stdin.take().unwrap();
    kill(next.id());
    end_of(&mut next, "it was killed");
    writeln!(stdin, "still here").unwrap();
    assert_eq!(lines.next("still here").unwrap(), "got: still here");
    assert!(!home.show("c1").ended);
    drop(stdin);
    let ended = home.end("c1");
    assert_eq!((ended.exit_code, ended.exit_signal), (None, None));
    assert_eq!(ended.status, Status::Ok, "nobody knows how it went");
}

/// A thread's project is the one it began in, or none, and never that of where its person stands.
#[test]
fn what_began_outside_any_project_goes_on_from_one_whose_configuration_is_broken() {
    let home = Home::new();
    // Not a temporary one: a machine may have a repository above those.
    let outside = home.work.path().ancestors().last().unwrap();
    std::fs::write(home.work.path().join("meridian.toml"), "broken").unwrap();
    let run = |args: &[&str], directory: &std::path::Path| {
        let output = said_by(home.command(args).current_dir(directory));
        assert!(
            output.status.success(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        text(&output.stdout)
    };
    run(&TUI, outside);
    run(&["--continue", "c1"], home.work.path());
    let project = home.show("c1").project;
    assert_eq!(project, resolve_project_identity(outside, None).id);

    let spawn = ["spawn", "--harness", "fake", "--prompt", "one"];
    assert_eq!(run(&spawn, outside), "echo: one");
    let again = ["spawn", "--continue", "p1", "--prompt", "two"];
    assert_eq!(run(&again, home.work.path()), "echo: two");
    let refused = home.refusal(&spawn);
    assert!(refused.contains("can't be used"), "{refused}");
}

#[test]
fn a_tui_that_cannot_start_ends_its_chat_at_once() {
    let home = Home::new();
    let refused = home.refusal(&["--harness", "fake", "--program", "no-such-program"]);
    assert!(refused.contains("no-such-program"), "{refused}");
    let state = home.show("c1");
    assert!(state.ended, "{state:?}");
    assert_eq!(state.reason.as_deref(), Some("the TUI couldn't be started"));
    // Nor can the server behind it.
    let refused = home.refusal(&["--harness", "codex", "--program", "no-such-program"]);
    assert!(
        refused.contains("the server behind the TUI ended: it didn't start"),
        "{refused}"
    );
    let state = home.end("c2");
    assert_eq!(state.status, Status::Failed);
    assert!(state.reason.unwrap().contains("no-such-program"));
}

/// Without a `--program`, which the tool refuses.
const SPAWN: [&str; 6] = ["spawn", "--bg", "--harness", "fake", "--prompt", "hello"];

fn native_id(home: &Home, handle: &str) -> String {
    home.show(handle).native_id.unwrap()
}

#[test]
fn a_call_acts_as_the_conversation_it_comes_from() {
    let home = Home::new();
    let mut chat = Chat::start(&home, &CLAUDE);
    let a = native_id(&home, "c1");
    let parent = |handle: &str| home.show(handle).parent.unwrap();

    assert_eq!(chat.go_to("session-b"), Value::Null);
    assert_eq!(native_id(&home, "c2"), "session-b");
    assert_eq!(chat.cli("session-b", &SPAWN), ("p1".to_owned(), true));
    assert_eq!(parent("p1"), "c2");
    // A command that began before the move.
    assert_eq!(chat.cli(&a, &SPAWN), ("p2".to_owned(), true));
    assert_eq!(parent("p2"), "c1");
    let (refused, _) = chat.cli(&a, &["spawn", "cancel", "p1"]);
    assert!(refused.contains("isn't one of your spawns"), "{refused}");

    let (refused, done) = chat.cli("session-x", &SPAWN);
    assert!(!done && refused.contains("does not hold conversation session-x"));
    let shown = chat.cli("", &SPAWN);
    assert!(
        !shown.1 && shown.0.contains("hook did not run"),
        "{shown:?}"
    );

    // The limits are the process's, and it is found again by its own name.
    chat.go_to(&a);
    chat.go_to("session-b");
    assert_eq!(chat.cli("session-b", &SPAWN).0, "p3");
    assert_eq!(parent("p3"), "c2");
    let missing = home.output(&["spawn", "show", "c3"]);
    assert!(text(&missing.stderr).contains("no thread c3"));
    chat.exit();
    assert!(home.show("c2").ended);
}

#[test]
fn a_call_of_the_tool_is_known_by_what_the_hook_said_of_it() {
    let home = Home::new();
    let mut chat = Chat::start(&home, &CLAUDE);
    let a = native_id(&home, "c1");
    let parent = |handle: &str| home.show(handle).parent.unwrap();
    chat.enter(r#"mcp {"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#);
    assert_eq!(chat.json()["result"]["protocolVersion"], "2025-06-18");
    chat.enter(r#"mcp {"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    chat.enter(r#"mcp {"jsonrpc":"2.0","id":"x","method":"tools/list"}"#);
    let listed = chat.json();
    assert_eq!(listed["id"], "x");
    assert_eq!(listed["result"]["tools"][0]["name"], "meridian");

    // The server's own environment says A from here on.
    assert_eq!(chat.tool("tool", &SPAWN), ("p1".to_owned(), true));
    assert_eq!(parent("p1"), "c1");
    chat.go_to("session-b");
    assert_eq!(chat.tool("tool", &SPAWN), ("p2".to_owned(), true));
    assert_eq!(parent("p2"), "c2");
    // Its person takes long to allow a call.
    chat.enter(&format!("hook {}", json!({ "args": SPAWN })));
    assert_eq!(chat.line(), "announced");
    chat.go_to(&a);
    home.kill_daemon();
    assert_eq!(chat.tool("bare-tool", &SPAWN), ("p3".to_owned(), true));
    assert_eq!(parent("p3"), "c2");

    let (refused, done) = chat.tool("bare-tool", &SPAWN);
    assert!(!done && refused.contains("hook did not run"), "{refused}");
    for command in ["daemon", "shim", "chat", "hook", "mcp"] {
        let (refused, done) = chat.tool("tool", &[command]);
        assert!(!done && refused.contains("unknown command"), "{refused}");
    }
    chat.exit();
}

/// `spawn wait` runs while its TUI goes elsewhere and the daemon is killed.
#[test]
fn a_wait_says_that_its_chat_moved_on() {
    let home = Home::new();
    let mut chat = Chat::start(&home, &CLAUDE);
    let gate = home.work.path().join("gate");
    let until = ["--arg", "--hold-until", "--arg", gate.to_str().unwrap()];
    let slow = [&SPAWN[..], &until].concat();
    assert_eq!(chat.tool("tool", &slow).0, "p1");
    let wait = json!({ "args": ["spawn", "wait", "p1"] });
    chat.enter(&format!("tool {wait}"));
    chat.go_to("session-b");
    home.kill_daemon();
    std::fs::write(&gate, "").unwrap();
    let (report, done) = chat.tool_answer();
    assert!(done && report.contains("echo: hello"), "{report}");
    assert!(report.contains("the chat moved to another conversation"));
    // In the conversation that is on the screen there is nothing to say.
    let (report, _) = chat.tool("tool", &["spawn", "wait", "p1"]);
    assert_eq!(report, "echo: hello");
    chat.exit();
}

#[test]
fn only_the_tui_itself_says_where_it_is() {
    let home = Home::new();
    let mut chat = Chat::start(&home, &CLAUDE);
    chat.enter("env MERIDIAN_NEXT_TOKEN");
    let line = chat.line();
    let token = line.split('"').nth(1).unwrap();
    // This program isn't the TUI's child, and neither is a harness inside it.
    let shows = ClientRequest::ReportConversation {
        native_id: "session-x".to_owned(),
        shown: true,
        tool_use_id: None,
        instructions: None,
        begins: false,
        chat: None,
    };
    let ask = |request: &ClientRequest, from_mcp| {
        let origin = Origin {
            claim: Claim::Token(token.to_owned()),
            conversations: Vec::new(),
            tool_use_id: None,
            from_mcp,
        };
        match home.ask_as(origin, None, request.clone()) {
            ClientResponse::Error { message, .. } => message,
            other => panic!("{other:?}"),
        }
    };
    for request in [shows, ClientRequest::ChatFollow] {
        assert!(ask(&request, false).contains("doesn't come from the chat's own TUI"));
        assert!(ask(&request, true).contains("through the meridian MCP tool"));
    }

    // Nor would a shim's key do for one that is followed from inside.
    let own = transport::Home::open(home.root.path()).unwrap();
    let key = DaemonKey::load(&own, &[]).unwrap();
    let chat_of = ShimOf {
        thread_handle: "c1".to_owned(),
        proc_num: 1,
        shim_key: key.shim_key("c1", 1),
    };
    let shows = ClientRequest::ReportConversation {
        native_id: "session-x".to_owned(),
        shown: true,
        tool_use_id: None,
        instructions: None,
        begins: false,
        chat: Some(chat_of.clone()),
    };
    assert!(ask(&shows, false).contains("not the shim of a chat"));
    let follows = in_runtime(async {
        let mut daemon = own.connect().await.unwrap();
        daemon.send(&json!({ "chat": chat_of })).await.unwrap();
        daemon.receive::<ClientResponse>().await.unwrap()
    });
    assert!(
        format!("{follows:?}").contains("not the shim of a chat"),
        "{follows:?}"
    );

    // A nested TUI inherits the token, and has the same hooks.
    let settings = {
        let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
        let entry: Value = serde_json::from_str(journal.lines().next().unwrap()).unwrap();
        let args = &entry["request"]["answer"]["chat_launch"]["args"];
        let args = args.as_array().unwrap();
        let at = args.iter().position(|arg| arg == "--settings").unwrap();
        args[at + 1].as_str().unwrap().to_owned()
    };
    let agent = env!("CARGO_BIN_EXE_fake_agent");
    let mut nested = home.command_of(agent, &["--tui", "--settings", &settings]);
    nested.env("MERIDIAN_NEXT_TOKEN", token);
    nested.stdin(Stdio::piped()).stdout(Stdio::null());
    let mut nested = nested.stderr(Stdio::piped()).spawn().unwrap();
    let mut stdin = nested.stdin.take().unwrap();
    writeln!(stdin, "move session-x resume").unwrap();
    drop(stdin);
    let refused = text(&output_of(nested).stderr);
    assert!(refused.contains("from a program inside it"), "{refused}");
    let (refused, _) = chat.cli("session-x", &SPAWN);
    assert!(refused.contains("does not hold"), "{refused}");
    assert!(home.show("c1").conflicted_with.is_empty() && !home.show("c1").ended);
    chat.exit();
}

/// Every file of Meridian's plugins that is written out, and what is in it.
fn plugins(home: &Home) -> Vec<(std::path::PathBuf, String)> {
    let mut directories = vec![home.root.path().join("clients")];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).into_iter().flatten() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => directories.push(path),
                false => files.push((path.clone(), std::fs::read_to_string(path).unwrap())),
            }
        }
    }
    files
}

/// A chat keeps those that it was started with for as long as it runs, whichever daemon comes.
#[test]
fn a_chat_has_meridians_plugin_which_is_written_out_whole_and_without_secrets() {
    let home = Home::new();
    let chat = Chat::start(&home, &CLAUDE);
    let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
    let written = plugins(&home);
    let manifest = written
        .iter()
        .find(|(path, _)| path.ends_with(".claude-plugin/plugin.json"));
    let plugin = manifest.unwrap().0.ancestors().nth(2).unwrap();
    // macOS' temporary directory is behind a link.
    let plugin = plugin.canonicalize().unwrap();
    let plugin = serde_json::to_string(&plugin).unwrap();
    assert!(
        journal.contains(&format!("\"--plugin-dir\",{plugin}")),
        "{journal}"
    );
    let program = serde_json::to_string(home.program.to_str().unwrap()).unwrap();
    assert!(written.iter().any(|(_, text)| text.contains(&program)));
    for (path, text) in &written {
        assert!(!text.contains("c1.1."), "a token is in {}", path.display());
        assert_ne!(path.extension(), Some("tmp".as_ref()));
    }
    home.kill_daemon();
    home.show("c1");
    assert_eq!(plugins(&home), written);
    // The next one finds them there.
    Chat::start(&home, &CLAUDE).exit();
    assert_eq!(plugins(&home), written);
    chat.exit();
    home.end("c1");
    home.end("c2");
    home.kill_daemon();
    home.show("c1");
    assert_eq!(plugins(&home), []);
}

/// The first conversation that it shows is the chat's own, and which of Pi's options opens that again depends on whether
/// Pi has saved it.
#[test]
fn pi_names_its_conversation_itself() {
    let home = Home::new();
    let sessions = home.work.path().join("sessions");
    let given = |chat: &Chat| -> Vec<String> { serde_json::from_str(&chat.given).unwrap() };
    let start = |args: &[&str]| {
        let mut command = home.command(args);
        command.env("PI_CODING_AGENT_DIR", home.work.path());
        Chat::start_with(command)
    };
    let mut chat = start(&PI);
    let args = given(&chat);
    let extension = args.iter().position(|it| it == "--extension").unwrap() + 1;
    assert!(std::path::Path::new(&args[extension]).is_file(), "{args:?}");
    assert!(
        !args.iter().any(|it| it.starts_with("--session")),
        "{args:?}"
    );
    assert_eq!(home.show("c1").native_id, None);
    chat.turn_to("pi-a");
    assert_eq!(native_id(&home, "c1"), "pi-a");
    chat.turn_to("pi-b");
    assert_eq!(home.show("c1").moved_to.as_deref(), Some("c2"));
    chat.exit();
    for (is_saved, option) in [(false, "--session-id"), (true, "--session")] {
        if is_saved {
            std::fs::create_dir_all(sessions.join("--work--")).unwrap();
            std::fs::write(sessions.join("--work--").join("2026-01-01_pi-a.jsonl"), "").unwrap();
        }
        let chat = start(&["--continue", "c1"]);
        assert!(given(&chat).windows(2).any(|it| it == [option, "pi-a"]));
        chat.exit();
    }
}

#[test]
fn a_chat_that_was_left_can_be_opened_again_and_two_in_one_are_told() {
    let home = Home::new();
    let mut first = Chat::start(&home, &CLAUDE);
    let a = native_id(&home, "c1");
    first.go_to("session-b");
    let left = home.show("c1");
    assert!(left.ended && left.moved_to.as_deref() == Some("c2"));
    assert_eq!(home.show("c2").status, Status::Running);
    let refused = home.refusal(&["--continue", "c2"]);
    assert!(refused.contains("the chat that began as c1"), "{refused}");

    let mut second = Chat::start(&home, &["--continue", "c1"]);
    let refused = home.refusal(&["--continue", "c1"]);
    assert!(refused.contains("is still running"), "{refused}");
    for handle in ["c1", "c2"] {
        let state = home.show(handle);
        assert!(!state.ended && state.conflicted_with.is_empty());
    }
    // Both processes of c1 are known again after a restart, each with its own conversations.
    home.kill_daemon();
    assert_eq!(first.cli("session-b", &SPAWN), ("p1".to_owned(), true));
    assert_eq!(second.cli(&a, &SPAWN), ("p2".to_owned(), true));
    assert!(!second.cli("session-b", &SPAWN).1);

    let mut third = Chat::start(&home, &CLAUDE);
    let warning = third.go_to("session-b");
    let warning = warning["systemMessage"].as_str().unwrap();
    assert!(warning.contains("open in another program too (c1)"));
    assert_eq!(home.show("c1").conflicted_with, ["c3"]);
    assert_eq!(home.show("c3").conflicted_with, ["c1"]);
    assert_eq!(home.show("c2").conflicted_with, ["c1", "c3"]);
    assert!(home.run(&["spawn", "show", "c3"]).contains("Conflict"));

    first.exit();
    assert!(home.show("c3").conflicted_with.is_empty());
    assert_eq!(home.show("c1").status, Status::Running, "in the second");
    third.exit();
    assert!(home.show("c2").ended);
    let mut again = Chat::start(&home, &["--continue", "c2"]);
    assert_eq!(native_id(&home, "c2"), "session-b");
    home.end("p1");
    let left = again.go_to("session-d");
    let left = left["systemMessage"].as_str().unwrap();
    assert!(
        left.contains("that you left (c2) don't come here. Ready: p1. /resume"),
        "{left}"
    );
    assert_eq!(
        again.go_to("session-b"),
        Value::Null,
        "nothing is left there"
    );
    again.exit();
    second.exit();
    assert_eq!(home.show("c1").exit_code, Some(0));
}

/// A person with two accounts has the CLI's directory twice, and a copy of one has the same IDs.
#[test]
fn one_id_in_two_stores_is_two_conversations() {
    let home = Home::new();
    let config = |name: &str| home.work.path().join(name);
    let within = |name: &str, args: &[&str]| {
        let mut command = home.command(args);
        command.env("CLAUDE_CONFIG_DIR", config(name));
        command
    };
    let mut chats = ["one", "two"].map(|it| Chat::start_with(within(it, &CLAUDE)));
    for chat in &mut chats {
        assert_eq!(chat.go_to("session-x"), Value::Null, "no other shows it");
    }
    let threads = ["c1", "c2"].map(|it| home.show(it).moved_to.unwrap());
    assert_ne!(threads[0], threads[1]);
    for ((chat, thread), name) in chats.iter_mut().zip(&threads).zip(["one", "two"]) {
        let state = home.show(thread);
        assert_eq!(state.native_id.as_deref(), Some("session-x"));
        let store = state.native_store.unwrap();
        assert_eq!(PathBuf::from(&store).file_name().unwrap(), name);
        let shown = home.run(&["spawn", "show", thread]);
        assert!(shown.contains(&format!("session-x in {store}")), "{shown}");
        let (spawn, done) = chat.cli("session-x", &SPAWN);
        assert!(done, "{spawn}");
        assert_eq!(home.show(&spawn).parent.as_ref(), Some(thread));
        home.end(&spawn);
    }
    for chat in chats {
        chat.exit();
    }

    home.kill_daemon();
    let refused = text(&said_by(&mut within("one", &["--continue", &threads[1]])).stderr);
    let words = [&*threads[1], "two", "one"];
    assert!(words.iter().all(|it| refused.contains(it)), "{refused}");
    let mut again = Chat::start_with(within("two", &["--continue", &threads[1]]));
    let (spawn, _) = again.cli("session-x", &SPAWN);
    assert_eq!(home.show(&spawn).parent.as_ref(), Some(&threads[1]));
    again.exit();
}

/// The CLI's usual place, which another home directory or another link makes another one.
#[test]
fn a_store_is_what_its_path_leads_to_now() {
    let home = Home::new();
    let work = plain_path(&home.work.path().canonicalize().unwrap());
    let [person, other, one, two] = ["person", "other", "one", "two"].map(|name| work.join(name));
    for directory in [&person, &other, &one, &two] {
        std::fs::create_dir(directory).unwrap();
    }
    let within = |own: &Path, args: &[&str]| {
        let mut command = home.command(args);
        command.env("HOME", own).env("USERPROFILE", own);
        command.env_remove("CLAUDE_CONFIG_DIR");
        command
    };
    let refusal = |own: &Path| {
        let said = said_by(&mut within(own, &["--continue", "c1"]));
        assert!(!said.status.success());
        text(&said.stderr)
    };
    let store = || PathBuf::from(home.show("c1").native_store.unwrap());
    let (usual, aside) = (person.join(".claude"), person.join("aside"));
    meridian::link(&one, &usual).unwrap();
    Chat::start_with(within(&person, &CLAUDE)).exit();
    assert_eq!(store(), one);

    let refused = refusal(&other);
    let how = format!("Start it with CLAUDE_CONFIG_DIR={}", one.display());
    assert!(refused.contains(&how), "{refused}");
    std::fs::rename(&usual, &aside).unwrap();
    meridian::link(&two, &usual).unwrap();
    let refused = refusal(&person);
    let why = format!("which leads to {} now", two.display());
    let names_it = refused.contains(&*one.to_string_lossy());
    assert!(names_it && refused.contains(&why), "{refused}");
    assert!(!refused.contains("Start it with"), "{refused}");

    // The first is moved, and a link to it left behind.
    let moved = work.join("moved");
    std::fs::rename(&usual, person.join("wrong")).unwrap();
    std::fs::rename(&aside, &usual).unwrap();
    std::fs::rename(&one, &moved).unwrap();
    meridian::link(&moved, &one).unwrap();
    let mut chat = Chat::start_with(within(&person, &["--continue", "c1"]));
    let id = native_id(&home, "c1");
    assert_eq!(chat.go_to(&id), Value::Null);
    assert_eq!(store(), moved);
    let (spawn, done) = chat.cli(&id, &SPAWN);
    assert!(done, "{spawn}");
    assert_eq!(home.show(&spawn).parent.as_deref(), Some("c1"));
    chat.exit();
}

/// A TUI can show a conversation that began in another chat's, which worked elsewhere.
#[test]
fn a_conversation_goes_on_where_its_own_thread_says() {
    let home = Home::new();
    std::fs::create_dir(home.work.path().join("sub")).unwrap();
    let work = home.work.path().canonicalize().unwrap();
    let sub = work.join("sub");
    let place = |handle: &str| home.show(handle).task_dir.unwrap();
    let first = Chat::start(&home, &CLAUDE);
    let a = native_id(&home, "c1");
    first.exit();

    let mut second = Chat::start(&home, &[&CLAUDE[..], &["--task-dir", "sub"]].concat());
    second.go_to(&a);
    // Until then it is held to what the open CLI was given, and was told where that one works.
    let (spawn, done) = second.cli(&a, &SPAWN);
    assert!(done, "{spawn}");
    assert_eq!(home.show(&spawn).parent.as_deref(), Some("c1"));
    assert_eq!(home.show(&spawn).task_dir.as_ref(), Some(&sub));
    // A conversation that can't be read isn't a caller without one.
    let journal = std::fs::read(home.journal("c1")).unwrap();
    home.kill_daemon();
    std::fs::write(home.journal("c1"), "{\n{\n").unwrap();
    let (refused, done) = second.cli(&a, &SPAWN);
    assert!(!done && refused.contains("c1"), "{refused}");
    home.kill_daemon();
    std::fs::write(home.journal("c1"), journal).unwrap();
    second.go_to("session-b");
    second.exit();
    let places = ["c1", "c2", "c3"].map(place);
    assert_eq!(places, [work.clone(), sub.clone(), sub.clone()]);

    for (handle, place, session) in [("c1", &work, &*a), ("c3", &sub, "session-b")] {
        let mut again = Chat::start(&home, &["--continue", handle]);
        let (spawn, done) = again.cli(session, &SPAWN);
        assert!(done, "{spawn}");
        assert_eq!(home.show(&spawn).task_dir.as_ref(), Some(place));
        again.exit();
        assert_eq!(home.show(handle).task_dir.as_ref(), Some(place));
    }
}

/// Windows lets only an administrator make a link.
#[cfg(unix)]
#[test]
fn a_link_in_place_of_a_running_session_s_directory_is_not_followed() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    let sub = work.join("sub");
    for directory in ["sub", "other"] {
        std::fs::create_dir(work.join(directory)).unwrap();
    }
    let mut first = Chat::start(&home, &[&CLAUDE[..], &["--task-dir", "sub"]].concat());
    first.go_to("session-b");
    Chat::start(&home, &["--continue", "c1"]).exit();
    home.kill_daemon();
    assert_eq!(first.cli("session-b", &SPAWN), ("p1".to_owned(), true));
    assert_eq!(home.show("p1").task_dir.as_ref(), Some(&sub));

    std::fs::rename(&sub, work.join("moved")).unwrap();
    std::os::unix::fs::symlink(&work, &sub).unwrap();
    let (refused, done) = first.cli("session-b", &SPAWN);
    assert!(
        !done && refused.contains("leads somewhere else now"),
        "{refused}"
    );
    // Where it isn't used, nobody asks for it.
    let elsewhere = [&SPAWN[..], &["--task-dir", "other"]].concat();
    assert_eq!(first.cli("session-b", &elsewhere), ("p2".to_owned(), true));
    let (waited, done) = first.cli("session-b", &["spawn", "wait", "p1"]);
    assert!(done, "{waited}");
    first.exit();
}

fn log(home: &Home, handle: &str) -> String {
    let log = home.threads().join(handle).join("procs/1.log");
    std::fs::read_to_string(log).unwrap()
}

#[test]
fn a_codex_call_acts_as_the_conversation_it_comes_from() {
    let home = Home::new();
    std::fs::create_dir(home.work.path().join("sub")).unwrap();
    let there = [&CODEX[..], &["--task-dir", "sub"]].concat();
    let (mut codex, a) = Codex::start(&home, &there);
    let shown = |id: &str| format!(r#""type":"conversation.shown","native_id":"{id}""#);
    assert!(log(&home, "c1").contains(&shown(&a)), "before the TUI knew");
    assert_eq!(native_id(&home, "c1"), a);
    let parent = |handle: &str| home.show(handle).parent.unwrap();
    let p = |number: u32| (format!("p{number}"), true);
    assert_eq!(codex.meridian("shell", &a, &SPAWN), p(1));
    assert_eq!(codex.meridian("tool", &a, &SPAWN), p(2));
    assert_eq!((parent("p1"), parent("p2")), ("c1".into(), "c1".into()));

    // `/new`, with a call of A's still under way.
    let slow = [&SPAWN[..], &["--arg", "--hold-ms", "--arg", "1000"]].concat();
    assert_eq!(codex.meridian("tool", &a, &slow), p(3));
    let args = json!(["spawn", "wait", "p3"]);
    let waits = codex.ask("", "tool", json!({ "threadId": a, "args": args }));
    let b = codex.open("", json!({}));
    assert_eq!(codex.meridian("tool", &b, &SPAWN), p(4));
    assert_eq!(codex.meridian("shell", &a, &SPAWN), p(5));
    assert_eq!((parent("p4"), parent("p5")), ("c2".into(), "c1".into()));
    assert_eq!(codex.said(&waits), ("echo: hello".to_owned(), true));
    assert_eq!(home.show("c1").moved_to.as_deref(), Some("c2"));

    // Codex's own tool opens one that the person doesn't go to.
    let c = codex.open("tui-dynamic-", json!({}));
    assert_eq!(codex.meridian("shell", &c, &SPAWN), p(6));
    assert_eq!(parent("p6"), "c3");
    assert_eq!(home.show("c1").moved_to.as_deref(), Some("c2"));
    for params in [json!({ "ephemeral": true }), json!({ "parent": b })] {
        let id = codex.open("", params);
        let (refused, done) = codex.meridian("tool", &id, &SPAWN);
        assert!(!done && refused.contains("does not hold"), "{refused}");
    }

    codex.resume(&a);
    home.wait_until("c1", |it| !it.ended && it.moved_to.is_none());
    for (params, own, is_told) in [
        (json!({}), "Mine.", true),
        // What a TUI says itself takes the place of what is configured, and has it already.
        (
            json!({ "developerInstructions": "Mine.\n\nDraw." }),
            "Mine.\n\nDraw.",
            true,
        ),
        (
            json!({ "config": { "developer_instructions": "Now." } }),
            "Now.",
            true,
        ),
        (json!({ "ephemeral": true }), "", false),
    ] {
        for method in ["thread/start", "thread/resume"] {
            let mut params = params.clone();
            params["threadId"] = json!(a);
            let asked = codex.ask("", method, params);
            let told = codex.answer(&asked)["thread"]["told"].take();
            let told = told.as_str().unwrap_or_default();
            let ours = told
                .strip_prefix(own)
                .unwrap_or_else(|| panic!("{method}: {told}"));
            assert_eq!(ours.starts_with("\n\n# Meridian\n"), is_told, "{told}");
            assert!(!ours.contains("Mine."), "{told}");
        }
    }
    codex.chat.exit();
    let ended = home.show("c1");
    assert_eq!((ended.status, ended.exit_code), (Status::Ok, Some(0)));
    assert!(ended.ended && home.show("c2").ended);

    let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
    let record = home.threads().join("c1/procs/1.pid");
    let record = std::fs::read_to_string(record).unwrap();
    for text in [&journal, &log(&home, "c1"), &record] {
        assert!(!text.contains("c1.1."), "a token is on disk: {text}");
    }
    // Its server is gone too.
    assert!(log(&home, "c1").contains("server.exited"));
    let (codex, resumed) = Codex::start(&home, &["--continue", "c1"]);
    assert_eq!(resumed, a);
    codex.chat.exit();
}

#[test]
fn a_codex_conversation_keeps_its_directory_in_another_ones_tui() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let outside = outside.path().canonicalize().unwrap();
    for directory in ["a", "b"] {
        std::fs::create_dir(work.join(directory)).unwrap();
    }
    std::fs::write(outside.join("meridian.toml"), "").unwrap();
    let start = |task_dir: &Path| {
        let place = ["--task-dir", task_dir.to_str().unwrap()];
        Codex::start(&home, &[&CODEX[..], &place].concat())
    };
    // What the agent there was told, and where what it starts works.
    let goes_by = |codex: &mut Codex, id: &str, place: &Path| {
        let asked = codex.ask("", "told", json!({ "threadId": id }));
        let (told, _) = codex.said(&asked);
        let line = format!("Your task directory is `{}`.", plain_path(place).display());
        assert_eq!(told.matches("Your task directory is ").count(), 1, "{told}");
        assert!(told.contains(&line), "{place:?}: {told}");
        let (spawn, done) = codex.meridian("tool", id, &SPAWN);
        assert!(done, "{spawn}");
        assert_eq!(home.show(&spawn).task_dir.as_deref(), Some(place));
    };
    let (a, b) = (work.join("a"), work.join("b"));
    let (first, of_a) = start(&a);
    first.chat.exit();
    let (third, of_outside) = start(&outside);
    third.chat.exit();

    let (mut codex, of_b) = start(&b);
    codex.resume(&of_a);
    let asked = codex.ask("", "thread/fork", json!({ "threadId": of_a }));
    let copy = codex.answer(&asked)["thread"]["id"].take();
    let copy = copy.as_str().unwrap();
    for _ in ["before a summary", "after it"] {
        for (id, place) in [(&*of_a, &a), (copy, &a), (&of_b, &b)] {
            goes_by(&mut codex, id, place);
            let asked = codex.ask("", "summarize", json!({ "threadId": id }));
            codex.answer(&asked);
        }
    }
    // That is outside of where the process began.
    codex.resume(&of_outside);
    goes_by(&mut codex, &of_outside, &outside);
    codex.chat.exit();

    let (mut again, resumed) = Codex::start(&home, &["--continue", "c4"]);
    assert_eq!(resumed, copy);
    goes_by(&mut again, copy, &a);
    again.chat.exit();
}

/// What an agent was told is what was sent to it, whatever its thread goes by meanwhile.
#[test]
fn a_codex_conversation_holds_the_instructions_that_it_was_sent() {
    let home = Home::new();
    let define = |text: &str| {
        home.define_agent(home.work.path(), text);
        home.run(&["config", "reload", "--force"]);
    };
    let go_on = |program: &str| {
        let on = ["--prompt", "on", "--program", program];
        home.run(&[&["spawn", "--bg", "--continue", "p1"], &on[..]].concat());
        home.end("p1")
    };
    home.define_agent(home.work.path(), "Say RUBY.");
    let begin = ["spawn", "--bg", "--harness", "codex", "--program", CODEX[3]];
    home.run(&[&begin[..], &["--agent", "probe", "--prompt", "go"]].concat());
    let id = home.end("p1").native_id.unwrap();
    define("Say COBALT.");
    go_on("/nowhere/codex");

    let (mut chat, _) = Codex::start(&home, &CODEX);
    let held = home.root.path().join("held");
    std::fs::write(&held, "").unwrap();
    let asked = chat.ask("", "thread/resume", json!({ "threadId": id }));
    let is_asked = home.root.path().join("asked-to-add");
    while !is_asked.exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    define("Say AMBER.");
    go_on("/nowhere/codex");
    std::fs::remove_file(held).unwrap();
    chat.answer(&asked);
    chat.chat.exit();
    let state = go_on(CODEX[3]);
    assert!(state.report.contains("Say AMBER."), "{state:?}");
}

/// `codex fork` makes one without Meridian.
#[test]
fn a_codex_copy_made_outside_goes_by_the_tui_that_opens_it_first() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    let start = |name: &str| {
        let place = work.join(name);
        std::fs::create_dir(&place).unwrap();
        let named = ["--task-dir", place.to_str().unwrap()];
        let (codex, id) = Codex::start(&home, &[&CODEX[..], &named].concat());
        (codex, id, place)
    };
    let (mut a, of_a, _) = start("a");
    let file = |id: &str| home.root.path().join(format!("{id}.history"));
    let history =
        |id: &str| -> Value { serde_json::from_slice(&std::fs::read(file(id)).unwrap()).unwrap() };
    let mut copied = history(&of_a);
    copied["forked_from"] = json!(of_a);
    for id in ["copy", "in-the-root"] {
        std::fs::write(file(id), copied.to_string()).unwrap();
    }
    // This one was told of another directory.
    let (mut root, _) = Codex::start(&home, &CODEX);
    root.resume("in-the-root");
    let told = history("in-the-root")["told"].take();
    let line = format!("Your task directory is `{}`.", plain_path(&work).display());
    let places = told.as_str().unwrap().matches("Your task directory is ");
    assert_eq!(places.count(), 1, "{told}");
    assert!(told.as_str().unwrap().contains(&line), "{told}");
    root.chat.exit();

    let (mut b, _, place) = start("b");
    b.resume("copy");
    for how in ["before a summary", "after it"] {
        for codex in [&mut b, &mut a] {
            codex.resume("copy");
            let line = format!("Your task directory is `{}`.", plain_path(&place).display());
            let history = history("copy");
            assert!(
                history["told"].as_str().unwrap().contains(&line),
                "{how}: {history}"
            );
            let (spawn, done) = codex.meridian("tool", "copy", &SPAWN);
            assert!(done, "{spawn}");
            assert_eq!(home.show(&spawn).task_dir.as_ref(), Some(&place), "{how}");
        }
        let asked = b.ask("", "summarize", json!({ "threadId": "copy" }));
        b.answer(&asked);
    }
    a.chat.exit();
    b.chat.exit();
}

/// Windows lets only an administrator make a link.
#[cfg(unix)]
#[test]
fn a_codex_conversation_whose_directory_moved_is_not_opened() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    let sub = work.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let there = [&CODEX[..], &["--task-dir", "sub"]].concat();
    let (first, of_sub) = Codex::start(&home, &there);
    first.chat.exit();
    let (mut codex, _) = Codex::start(&home, &CODEX);
    std::fs::rename(&sub, work.join("moved")).unwrap();
    std::os::unix::fs::symlink(&work, &sub).unwrap();
    for method in ["thread/resume", "thread/fork"] {
        let asked = codex.ask("", method, json!({ "threadId": of_sub }));
        let why = codex.refused(&asked);
        assert!(why.contains("leads somewhere else now"), "{method}: {why}");
    }
    std::fs::remove_file(&sub).unwrap();
    std::fs::rename(work.join("moved"), &sub).unwrap();
    codex.resume(&of_sub);
    codex.chat.exit();
}

#[cfg(unix)]
#[test]
fn a_daemon_that_does_not_answer_keeps_no_codex_tui_waiting() {
    let home = Home::new();
    let (first, a) = Codex::start(&home, &CODEX);
    first.chat.exit();
    let (mut codex, _) = Codex::start(&home, &CODEX);
    let daemon = home.daemon().to_string();
    let signal = |name: &str| {
        let mut kill = std::process::Command::new("kill");
        assert!(kill.args([name, &daemon]).status().unwrap().success());
    };
    signal("-STOP");
    let asked = codex.ask("", "thread/resume", json!({ "threadId": a }));
    // What needs no daemon goes on meanwhile.
    codex.open("", json!({}));
    let is_answered = codex.early.iter().any(|it| it["id"] == asked);
    let why = codex.refused(&asked);
    signal("-CONT");
    assert!(!is_answered && why.contains("didn't answer"), "{why}");
    codex.resume(&a);
    codex.chat.exit();
}

#[test]
fn only_its_own_tui_gets_into_a_codex_server() {
    let home = Home::new();
    let (codex, _) = Codex::start(&home, &CODEX);
    let log = log(&home, "c1");
    let (_, address) = log.split_once(r#""url":"ws://"#).unwrap();
    let address = address.split('"').next().unwrap();
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    let answer = BufReader::new(stream).lines().next().unwrap().unwrap();
    assert!(answer.contains("401"), "{answer}");
    codex.chat.exit();
}

#[test]
fn a_codex_chat_that_was_left_opens_again_once_it_has_stopped_working() {
    let home = Home::new();
    let (mut first, a) = Codex::start(&home, &CODEX);
    first.turn(&a, "turn/started");
    let b = first.open("", json!({}));
    for _ in 0..2 {
        let refused = home.refusal(&["--continue", "c1"]);
        assert!(
            refused.contains("still has an execution running in another process"),
            "{refused}"
        );
        home.kill_daemon();
    }
    first.turn(&a, "turn/completed");
    let (mut second, resumed) = Codex::start(&home, &["--continue", "c1"]);
    assert_eq!(resumed, a);
    // Both processes of c1 have a shim, whose logs are read side by side.
    home.kill_daemon();
    assert_eq!(first.meridian("shell", &b, &SPAWN).0, "p1");
    let c = first.open("", json!({}));
    assert_eq!(second.meridian("tool", &a, &SPAWN).0, "p2");
    assert_eq!(first.meridian("tool", &c, &SPAWN).0, "p3");
    let parents = ["p1", "p2", "p3"].map(|it| home.show(it).parent.unwrap());
    assert_eq!(parents, ["c2", "c1", "c3"]);

    first.resume(&a);
    let conflict = home.wait_until("c1", |it| !it.conflicted_with.is_empty());
    assert_eq!(conflict.conflicted_with, ["c1"]);
    first.chat.exit();
    assert!(home.show("c1").conflicted_with.is_empty());
    assert_eq!(home.show("c1").status, Status::Running);
    let (mut third, _) = Codex::start(&home, &CODEX);
    third.resume(&a);
    home.wait_until("c1", |it| it.conflicted_with == ["c4"]);
    assert_eq!(home.show("c4").conflicted_with, ["c1"]);
    third.chat.exit();
    second.chat.exit();
    assert!(home.show("c1").ended);
}

#[test]
fn a_codex_chat_goes_on_while_the_daemon_is_killed_and_replaced() {
    let mut home = Home::new();
    let installed = home.work.path().join("installed");
    let next = home.work.path().join("next");
    std::fs::copy(&home.program, &installed).unwrap();
    std::fs::copy(&home.program, &next).unwrap();
    home.program = installed.clone();
    let (mut codex, a) = Codex::start(&home, &CODEX);
    let first = home.daemon();
    home.kill_daemon();
    // In the log only, until there is a daemon again.
    let b = codex.open("", json!({}));
    assert_eq!(codex.meridian("tool", &b, &SPAWN), ("p1".to_owned(), true));
    let second = home.daemon();
    assert_ne!(second, first);

    std::fs::rename(&next, &installed).unwrap();
    assert_eq!(codex.meridian("shell", &a, &SPAWN), ("p2".to_owned(), true));
    assert_ne!(home.daemon(), second, "the old build's daemon stayed");
    let parents = ["p1", "p2"].map(|it| home.show(it).parent.unwrap());
    assert_eq!(parents, ["c2", "c1"]);

    // With `meridian-next` gone, only the daemon sees the TUI end.
    kill(codex.chat.next.id());
    codex.chat.end();
    codex.resume(&a);
    home.wait_until("c1", |it| !it.ended && it.moved_to.is_none());
    codex.chat.enter("exit 0");
    let ended = home.end("c1");
    assert_eq!((ended.exit_code, ended.exit_signal), (None, None));
    assert!(log(&home, "c1").contains("server.exited"));
}

/// In a real terminal.
#[cfg(unix)]
mod unix {
    use super::*;
    use crate::home::LIMIT;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    /// A terminal and the shell that leads it.
    struct Terminal {
        shell: Child,
        keyboard: Option<File>,
        screen: Receiver<String>,
        /// What came after the last thing that was waited for.
        seen: String,
    }

    impl Terminal {
        /// As a person has it: the shell gives the terminal to one job at a time.
        fn new(home: &Home) -> Self {
            Self::open(home, &["-i"])
        }

        fn open(home: &Home, shell: &[&str]) -> Self {
            let (mut master, mut slave) = (-1, -1);
            // SAFETY: both numbers are written to, and each descriptor is owned here alone.
            let (master, slave) = unsafe {
                let (name, settings, size) = (
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                );
                let opened = libc::openpty(&mut master, &mut slave, name, settings, size);
                assert_eq!(opened, 0);
                libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
                (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
            };
            let mut command = Command::new("sh");
            for (name, value) in home.command(&[]).get_envs() {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                };
            }
            command
                .args(shell)
                .env("PS1", "$ ")
                .env_remove("ENV")
                .env("HC_TERMINAL_ID", "t9")
                .env_remove("TMUX_PANE")
                .current_dir(home.work.path())
                .stdin(slave.try_clone().unwrap())
                .stdout(slave.try_clone().unwrap())
                .stderr(slave);
            // SAFETY: both calls are async-signal-safe.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let shell = command.spawn().unwrap();
            // It holds the terminal's other end, which has to close with the shell.
            drop(command);
            let mut output = master.try_clone().unwrap();
            let (sender, screen) = channel();
            std::thread::spawn(move || {
                let mut bytes = [0; 4096];
                while let Ok(read @ 1..) = std::io::Read::read(&mut output, &mut bytes) {
                    let _ = sender.send(String::from_utf8_lossy(&bytes[..read]).into_owned());
                }
            });
            Self {
                shell,
                keyboard: Some(master),
                screen,
                seen: String::new(),
            }
        }

        fn press(&mut self, keys: &str) {
            let keyboard = self.keyboard.as_mut().unwrap();
            keyboard.write_all(keys.as_bytes()).unwrap();
        }

        fn enter(&mut self, line: &str) {
            self.press(&format!("{line}\n"));
        }

        /// Returns the rest of its line.
        fn wait_for(&mut self, wanted: &str) -> String {
            loop {
                if let Some((_, after)) = self.seen.split_once(wanted)
                    && let Some((line, rest)) = after.split_once('\n')
                {
                    let line = line.trim_end().to_owned();
                    self.seen = rest.to_owned();
                    return line;
                }
                let more = self.screen.recv_timeout(LIMIT);
                self.seen += &more.unwrap_or_else(|_| panic!("no {wanted:?} in {:?}", self.seen));
            }
        }

        /// Returns the TUI's PID.
        fn start(&mut self, home: &Home, args: &[&str]) -> u32 {
            let program = home.program.display();
            self.enter(&format!("{program} {}", args.join(" ")));
            pid(&format!("READY{}", self.wait_for("READY")))
        }

        /// Type at the TUI, and see that it answers.
        fn talk(&mut self, words: &str) {
            self.enter(words);
            self.wait_for(&format!("got: {words}"));
        }

        /// End the TUI with this code, which `meridian-next` passes on to the shell.
        fn finish(&mut self, handle: &str, code: i32) {
            self.enter(&format!("exit {code}"));
            self.wait_for("To continue with meridian:");
            self.wait_for(&format!("meridian-next --continue {handle}"));
            self.enter("echo code-$?");
            self.wait_for(&format!("code-{code}"));
        }
    }

    impl Drop for Terminal {
        fn drop(&mut self) {
            drop(self.keyboard.take());
            let _ = self.shell.kill();
            let _ = self.shell.wait();
        }
    }

    /// The PID in the TUI's first line.
    fn pid(line: &str) -> u32 {
        let mut words = line.split_whitespace();
        let pid = words.nth(1).and_then(|pid| pid.parse().ok());
        pid.unwrap_or_else(|| panic!("no PID in {line:?}"))
    }

    fn ps(pid: u32, column: &str) -> String {
        let mut ps = Command::new("ps");
        ps.args(["-o", &format!("{column}="), "-p", &pid.to_string()]);
        text(&ps.output().unwrap().stdout)
    }

    fn parent(pid: u32) -> u32 {
        ps(pid, "ppid").parse().unwrap()
    }

    #[test]
    fn a_tui_has_the_terminal_to_itself() {
        let home = Home::new();
        let mut terminal = Terminal::new(&home);
        terminal.enter("export MERIDIAN_SECRET_KEY=hush CLAUDECODE=1");
        let tui = terminal.start(&home, &TUI);
        let next = parent(tui);
        terminal.talk("hello");
        let token = "MERIDIAN_NEXT_TOKEN";
        terminal.enter(&format!("env {token}"));
        assert!(terminal.wait_for(&format!("{token} is")).contains("c1.1."));
        for name in ["MERIDIAN_SECRET_KEY", "CLAUDECODE"] {
            terminal.enter(&format!("env {name}"));
            assert_eq!(terminal.wait_for(&format!("{name} is")), " None");
        }

        terminal.press("\x03");
        terminal.wait_for("interrupted");
        terminal.talk("after Ctrl-C");
        assert_eq!(parent(tui), next, "Ctrl-C ended meridian-next");

        let size = libc::winsize {
            ws_row: 33,
            ws_col: 101,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let keyboard = terminal.keyboard.as_ref().unwrap().as_raw_fd();
        // SAFETY: `size` outlives the call.
        assert_eq!(unsafe { libc::ioctl(keyboard, libc::TIOCSWINSZ, &size) }, 0);
        terminal.wait_for("window: 101x33");

        terminal.press("\x1a");
        // That is about `meridian-next` alone. A TUI that still runs would read the next line.
        terminal.wait_for("Stopped");
        while !ps(tui, "stat").starts_with('T') {
            std::thread::sleep(Duration::from_millis(5));
        }
        terminal.enter("echo shell-$((40 + 2))");
        terminal.wait_for("shell-42");
        assert!(!home.show("c1").ended);
        terminal.enter("fg");
        terminal.talk("after fg");
        terminal.finish("c1", 3);
        let ended = home.show("c1");
        assert!(ended.ended);
        assert_eq!((ended.exit_code, ended.exit_signal), (Some(3), None));
        let journal = std::fs::read_to_string(home.journal("c1")).unwrap();
        assert!(journal.contains(r#""terminal":{"kind":"herdr","id":"t9""#));
    }

    #[test]
    fn a_codex_chat_ends_with_the_command_that_works_without_its_server() {
        let home = Home::new();
        let mut terminal = Terminal::new(&home);
        terminal.enter(&format!("export CODEX_HOME={}", home.root.path().display()));
        terminal.start(&home, &CODEX);
        let state = home.wait_until("c1", |it| it.native_id.is_some());
        let id = state.native_id.unwrap();
        // Codex has saved nothing of it yet.
        terminal.enter("exit 0");
        while !terminal.seen.contains("meridian-next --from c1") {
            terminal.seen += &terminal.screen.recv_timeout(LIMIT).unwrap();
        }
        assert!(!terminal.seen.contains("codex resume"), "{}", terminal.seen);

        terminal.start(&home, &["--continue", "c1"]);
        terminal.wait_for("\"result\"");
        let day = home.root.path().join("sessions/2026/12/29");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-01-02T03-04-05-{id}.jsonl")),
            "",
        )
        .unwrap();
        terminal.enter("exit 0");
        terminal.wait_for(&format!("\ncodex resume {id}"));
        terminal.wait_for("meridian-next --from c1");

        // The next command wouldn't look where Meridian had it saved, which is relative to where Codex ran.
        let theirs = home.work.path().canonicalize().unwrap().join("theirs");
        let config = "[env]\nCODEX_HOME = \"theirs\"\n";
        std::fs::write(home.root.path().join("config.toml"), config).unwrap();
        home.run(&["config", "reload"]);
        terminal.enter("unset CODEX_HOME");
        terminal.start(&home, &CODEX);
        let state = home.wait_until("c2", |it| it.native_id.is_some());
        let id = state.native_id.unwrap();
        let day = theirs.join("sessions/2026/12/29");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-2026-01-02T03-04-05-{id}.jsonl")),
            "",
        )
        .unwrap();
        terminal.enter("exit 0");
        terminal.wait_for(&format!(
            "\nCODEX_HOME='{}' codex resume {id}",
            theirs.display()
        ));
    }

    #[test]
    fn closing_the_terminal_ends_the_chat() {
        let home = Home::new();
        let mut terminal = Terminal::new(&home);
        terminal.start(&home, &TUI);
        terminal.talk("hello");
        drop(terminal);
        assert!(home.end("c1").ended);
    }

    #[test]
    fn a_tui_keeps_its_terminal_when_meridian_next_is_killed() {
        let home = Home::new();
        let program = home.program.display();
        // This shell has no jobs, so it doesn't take the terminal back for itself.
        let script = format!("{program} {}; echo it died; sleep 30", TUI.join(" "));
        let mut terminal = Terminal::open(&home, &["-c", &script]);
        let tui = pid(&format!("READY{}", terminal.wait_for("READY")));
        kill(parent(tui));
        terminal.wait_for("it died");
        terminal.talk("alone");
        assert!(!home.show("c1").ended);
        terminal.enter("exit 0");
        let ended = home.end("c1");
        assert_eq!((ended.exit_code, ended.exit_signal), (None, None));
    }

    #[test]
    fn a_chat_goes_on_while_the_daemon_is_killed_and_replaced() {
        let mut home = Home::new();
        let installed = home.work.path().join("installed");
        let next = home.work.path().join("next");
        std::fs::copy(&home.program, &installed).unwrap();
        std::fs::copy(&home.program, &next).unwrap();
        home.program = installed.clone();
        let mut terminal = Terminal::new(&home);
        terminal.start(&home, &TUI);
        let first = home.daemon();
        home.kill_daemon();
        terminal.talk("without a daemon");
        assert_eq!(home.show("c1").status, Status::Running);
        let second = home.daemon();
        assert_ne!(second, first);

        std::fs::rename(&next, &installed).unwrap();
        terminal.talk("with a new build there");
        assert_eq!(home.show("c1").status, Status::Running);
        assert_ne!(home.daemon(), second, "the old build's daemon stayed");
        terminal.finish("c1", 0);
        let ended = home.show("c1");
        assert_eq!((ended.status, ended.exit_code), (Status::Ok, Some(0)));
        terminal.start(&home, &["--continue", "c1"]);
        terminal.talk("again");
        terminal.finish("c1", 0);
    }
}
