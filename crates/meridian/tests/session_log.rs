//! `session log` finds a conversation by each of its IDs, where its CLI keeps it. The conversations are made up.

#[allow(dead_code, reason = "this test needs little of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use home::Home;
use serde_json::{Value, json};
use std::path::Path;

const UNTRACKED: &str = "01234567-89ab-cdef-0123-456789abcdef";
const SAID: &str = "How many moons has Mars?";

fn keep(store: &Path, id: &str, text: &str) {
    let project = store.join("projects").join("somewhere");
    std::fs::create_dir_all(&project).unwrap();
    let line =
        json!({"type": "user", "sessionId": id, "message": {"role": "user", "content": text}});
    std::fs::write(project.join(format!("{id}.jsonl")), format!("{line}\n")).unwrap();
}

/// A thread that was over when it got here, with its conversation in this store.
fn write_thread(home: &Home, handle: &str, id: &str, store: &Path) {
    let created = json!({"type": "thread.created", "handle": handle, "project": home.project().file_name().unwrap().to_str(), "parent": null, "remaining_depth": 2,
        "old_ids": [format!("p9{}", &handle[1..])], "harness": "claude", "agent": "helper", "native_store": store});
    let bound = json!({"type": "log", "event": {"type": "native.bound", "native_id": id}});
    let ended = json!({"type": "process.ended", "error": null, "cancelled": false, "leftovers": [],
        "leftovers_may_be_incomplete": false});
    let journal = home.journal(handle);
    std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
    let line = json!({"ts_ms": 1_000, "facts": [created, bound, ended]});
    std::fs::write(journal, format!("{line}\n")).unwrap();
}

#[test]
fn a_conversation_is_found_by_each_of_its_ids() {
    let home = Home::new();
    let stores = tempfile::tempdir().unwrap();
    // What the shell names isn't where the thread's CLI was.
    let (usual, other) = (stores.path().join("usual"), stores.path().join("other"));
    keep(&usual, UNTRACKED, "Not started by Meridian");
    keep(&usual, "bbbb-2", "A copy");
    keep(&other, "cccc-3", SAID);
    keep(&other, "bbbb-2", "A copy that went on");
    // The daemon makes its own directories, and reads the journals when it has no index.
    home.run(&["spawn", "list"]);
    home.kill_daemon();
    write_thread(&home, "p1", "cccc-3", &other);
    write_thread(&home, "p2", "bbbb-2", &usual);
    write_thread(&home, "c3", "bbbb-2", &other);
    write_thread(&home, "p4", "dddd-4", &other);
    home.delete_index();

    let database = stores.path().join("opencode.db");
    let writer = rusqlite::Connection::open(&database).unwrap();
    writer
        .execute_batch(
            r#"PRAGMA journal_mode = WAL;
            CREATE TABLE session_v2 (id TEXT);
            CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, data TEXT, seq INTEGER, time_created INTEGER);
            INSERT INTO session_v2 VALUES ('ses_5');
            INSERT INTO session_message VALUES ('m1', 'ses_5', 'user', '{"text": "Said to OpenCode"}', 1, 1);
            BEGIN EXCLUSIVE;
            INSERT INTO session_v2 VALUES ('ses_6');"#,
        )
        .unwrap();

    let ask = |session: &str| {
        let mut command = home.command(&["session", "log", session, "--json"]);
        command
            .env("CLAUDE_CONFIG_DIR", &usual)
            .env("OPENCODE_DB", &database);
        let output = command.output().unwrap();
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let said = |session: &str| {
        let answer = ask(session);
        let text = answer["entries"][0]["content"].as_str();
        text.map_or_else(|| answer.to_string(), str::to_owned)
    };
    for id in ["p1", "p91", "cccc-3"] {
        assert_eq!(said(id), SAID, "{id}");
    }
    assert_eq!(ask("cccc-3")["spawn_agent"], "helper");
    assert_eq!(said(UNTRACKED), "Not started by Meridian");
    assert_eq!(ask(UNTRACKED)["view_label"], "untracked");
    // OpenCode is in the middle of writing.
    assert_eq!(said("ses_5"), "Said to OpenCode");
    assert_eq!(said("c3"), "A copy that went on");
    for (id, words) in [
        ("bbbb-2", "c3 and p2"),
        ("p4", "no conversation dddd-4 of p4"),
        ("ses_7", "no session ses_7"),
    ] {
        let answer = ask(id);
        let why = answer["error"]["message"].as_str().unwrap_or_default();
        assert!(why.contains(words), "{answer}");
    }
}

#[test]
fn missing_handle_and_mismatched_file_identity_are_refused() {
    let home = Home::new();
    let stores = tempfile::tempdir().unwrap();
    let claude = stores.path().join("claude");
    let codex = stores.path().join("codex");
    let pi = stores.path().join("pi");
    std::fs::create_dir_all(claude.join("projects/p")).unwrap();
    std::fs::create_dir_all(codex.join("sessions/2026/12/31")).unwrap();
    std::fs::create_dir_all(pi.join("p")).unwrap();

    // A Pi file whose own ID looks like a Meridian handle (`p999`) must never be reached by `session log p999`.
    let pi_handle = format!(
        "{}\n{}\n",
        json!({"type": "session", "id": "p999", "version": 3, "cwd": "/"}),
        json!({"type": "message", "id": "1", "parentId": null, "message": {"role": "user", "content": "Wrong session"}}),
    );
    std::fs::write(pi.join("p/2026_p999.jsonl"), pi_handle).unwrap();

    // Claude file with >20 history rows before a message claiming another sessionId.
    let claude_id = "11111111-1111-4111-8111-111111111111";
    let mut claude_body = String::new();
    for _ in 0..25 {
        claude_body.push_str(&format!("{}\n", json!({"type": "file-history-snapshot"})));
    }
    claude_body.push_str(&format!(
        "{}\n",
        json!({"type": "user", "sessionId": "other-claude", "message": {"role": "user", "content": "Hi"}})
    ));
    let claude_file = claude.join(format!("projects/p/{claude_id}.jsonl"));
    std::fs::write(&claude_file, claude_body).unwrap();

    // Codex file with an event_msg before session_meta claiming another id.
    let codex_id = "22222222-2222-4222-8222-222222222222";
    let codex_body = format!(
        "{}\n{}\n",
        json!({"type": "event_msg", "payload": {}}),
        json!({"type": "session_meta", "payload": {"id": "other-codex"}}),
    );
    std::fs::write(
        codex.join(format!(
            "sessions/2026/12/31/rollout-2026-12-31T00-05-07-{codex_id}.jsonl"
        )),
        codex_body,
    )
    .unwrap();

    // Pi file with >20 blank lines before a header claiming another id.
    let pi_body = format!(
        "{}{}\n{}\n",
        "\n".repeat(25),
        json!({"type": "session", "id": "team_1234", "version": 3, "cwd": "/"}),
        json!({"type": "message", "id": "1", "parentId": null, "message": {"role": "user", "content": "Hi"}}),
    );
    let pi_file = pi.join("p/2026_prefixed.jsonl");
    std::fs::write(&pi_file, pi_body).unwrap();

    let ask = |args: &[&str]| {
        let mut command = home.command(args);
        command
            .env("CLAUDE_CONFIG_DIR", &claude)
            .env("CODEX_HOME", &codex)
            .env("PI_CODING_AGENT_SESSION_DIR", &pi);
        let output = command.output().unwrap();
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };

    // Missing Meridian handle never falls through to Pi's `p999` file.
    let missing = ask(&["session", "log", "p999", "--json"]);
    assert_eq!(missing["error"]["code"], "not_found", "{missing}");

    // Each mismatched file is refused by ID.
    for (id, own) in [
        (claude_id, "other-claude"),
        (codex_id, "other-codex"),
        ("prefixed", "team_1234"),
    ] {
        let answer = ask(&["session", "log", id, "--json"]);
        let why = answer["error"]["message"].as_str().unwrap_or_default();
        assert!(
            why.contains(own) && why.contains("--file"),
            "{id}: {answer}"
        );
    }

    // With --file, the conversation's own ID is shown.
    let via_file = ask(&[
        "session",
        "log",
        "--file",
        pi_file.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(via_file["session_id"], "team_1234", "{via_file}");
}
