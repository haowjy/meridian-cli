//! `session search` across the conversations of every CLI, and one that goes on. The conversations are made up.

#[allow(dead_code, reason = "this test needs little of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use home::{Home, LIMIT};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn write_lines(path: &Path, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines: String = lines.iter().map(|it| format!("{it}\n")).collect();
    std::fs::write(path, lines).unwrap();
}

/// A thread that was over when it got here.
fn write_thread(home: &Home, handle: &str, cli: &str, id: &str, store: &Path) {
    let created = json!({"type": "thread.created", "handle": handle, "parent": null, "remaining_depth": 2,
        "project": home.project().file_name().unwrap().to_str(), "harness": cli, "native_store": store});
    let bound = json!({"type": "log", "event": {"type": "native.bound", "native_id": id}});
    let ended = json!({"type": "process.ended", "error": null, "cancelled": false, "leftovers": [],
        "leftovers_may_be_incomplete": false});
    let line = json!({"ts_ms": 1_000, "facts": [created, bound, ended]});
    write_lines(&home.journal(handle), &[line]);
}

/// The answer once everything is in the index, and by then nothing fills it any more.
fn search(home: &Home, args: &[&str]) -> Value {
    let begun = Instant::now();
    loop {
        let answer = home.run(&[&["session", "search", "--json"], args].concat());
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let filled = home.run(&["session", "index"]);
        if answer["sources_pending"] == 0 && !filled.contains("already") {
            return answer;
        }
        assert!(begun.elapsed() < LIMIT, "{answer}");
    }
}

/// Which items of which threads have it.
fn places(answer: &Value) -> Vec<String> {
    let matches = answer["matches"].as_array().unwrap().iter();
    let places = matches.map(|it| format!("{} {}", it["chat_id"], it["item"]).replace('"', ""));
    let mut places: Vec<_> = places.collect();
    places.sort();
    places
}

/// Each CLI's conversation is the same: a question, a call of a tool with its result, and an answer.
fn write_all(stores: &Path) -> BTreeMap<&'static str, (&'static str, PathBuf)> {
    let claude = |kind: &str, content: Value| json!({"type": kind, "sessionId": "claude-1", "message": {"role": kind, "content": content}});
    write_lines(
        &stores.join("claude/projects/p/claude-1.jsonl"),
        &[
            claude("user", json!("Where is the blue lamp?")),
            claude(
                "assistant",
                json!([{"type": "tool_use", "id": "1", "name": "Bash", "input": {"command": "ls attic"}}]),
            ),
            claude(
                "user",
                json!([{"type": "tool_result", "tool_use_id": "1", "content": "blue_lamp.txt"}]),
            ),
            claude("assistant", json!("In the attic.")),
        ],
    );
    let codex = |payload: Value| json!({"type": "response_item", "payload": payload});
    let said = |role: &str, text: &str| json!({"type": "message", "role": role, "content": [{"text": text}]});
    let codex_id = "22222222-2222-4222-8222-222222222222";
    write_lines(
        &stores.join(format!(
            "codex/sessions/2026/12/31/rollout-2026-12-31T00-00-00-{codex_id}.jsonl"
        )),
        &[
            json!({"type": "session_meta", "payload": {"id": codex_id}}),
            codex(said("user", "Where is the blue lamp?")),
            codex(
                json!({"type": "function_call", "call_id": "1", "name": "shell", "arguments": "{\"cmd\": \"ls attic\"}"}),
            ),
            codex(
                json!({"type": "function_call_output", "call_id": "1", "output": "blue_lamp.txt"}),
            ),
            codex(said("assistant", "In the attic.")),
        ],
    );
    let pi = |id: u32, message: Value| {
        let parent = (id > 1).then(|| (id - 1).to_string());
        json!({"type": "message", "id": id.to_string(), "parentId": parent, "message": message})
    };
    write_lines(
        &stores.join("pi/p/2026_pi-1.jsonl"),
        &[
            json!({"type": "session", "id": "pi-1", "version": 3, "cwd": "/"}),
            pi(
                1,
                json!({"role": "user", "content": "Where is the blue lamp?"}),
            ),
            pi(
                2,
                json!({"role": "assistant", "provider": "x", "model": "x", "content":
                [{"type": "toolCall", "id": "1", "name": "bash", "arguments": {"command": "ls attic"}}]}),
            ),
            pi(
                3,
                json!({"role": "toolResult", "toolCallId": "1", "content": [{"type": "text", "text": "blue_lamp.txt"}]}),
            ),
            pi(
                4,
                json!({"role": "assistant", "provider": "x", "model": "x", "content": "In the attic."}),
            ),
        ],
    );
    let agy = |kind: &str, content: &str| json!({"step_index": 0, "type": kind, "source": "USER_EXPLICIT", "content": content});
    write_lines(
        &stores.join("agy/program/brain/agy-1/.system_generated/logs/transcript_full.jsonl"),
        &[
            agy(
                "USER_INPUT",
                "<USER_REQUEST>\nWhere is the blue lamp?\n</USER_REQUEST>",
            ),
            json!({"type": "PLANNER_RESPONSE", "content": "", "tool_calls": [{"name": "run_command", "args": {"CommandLine": "ls attic"}}]}),
            agy("GENERIC", "blue_lamp.txt"),
            agy("PLANNER_RESPONSE", "In the attic."),
        ],
    );
    let opencode = rusqlite::Connection::open(stores.join("opencode.db")).unwrap();
    let call = json!({"type": "tool", "tool": "bash", "callID": "1", "state": {"status": "completed",
        "input": {"command": "ls attic"}, "output": "blue_lamp.txt"}});
    let answer = json!({"content": [call, {"type": "text", "text": "In the attic."}]});
    opencode
        .execute_batch(&format!(
            "CREATE TABLE session_v2 (id TEXT);
            CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, data TEXT, seq INTEGER, time_created INTEGER);
            INSERT INTO session_v2 VALUES ('ses_1');
            INSERT INTO session_message VALUES ('m1', 'ses_1', 'user', '{{\"text\": \"Where is the blue lamp?\"}}', 1, 1);
            INSERT INTO session_message VALUES ('m2', 'ses_1', 'assistant', '{answer}', 2, 2);"
        ))
        .unwrap();
    BTreeMap::from([
        ("claude", ("claude-1", stores.join("claude"))),
        ("codex", (codex_id, stores.join("codex"))),
        ("pi", ("pi-1", stores.join("pi"))),
        ("agy", ("agy-1", stores.join("agy"))),
        ("opencode", ("ses_1", stores.join("opencode.db"))),
    ])
}

#[test]
fn every_cli_s_conversation_is_found_and_opened() {
    let home = Home::new();
    let stores = tempfile::tempdir().unwrap();
    let all = write_all(stores.path());
    // The daemon makes its own directories, and reads the journals when it has no index.
    home.run(&["spawn", "list"]);
    home.kill_daemon();
    let mut handles = Vec::new();
    for (at, (cli, (id, store))) in all.iter().enumerate() {
        handles.push(format!("p{}", at + 1));
        write_thread(&home, &handles[at], cli, id, store);
    }
    home.delete_index();

    let in_each = |items: &[&str]| {
        let all = handles.iter();
        let all = all.flat_map(|it| items.iter().map(move |item| format!("{it} {item}")));
        all.collect::<Vec<_>>()
    };
    // Words side by side, whatever is between them, and the beginning of the last.
    let answer = search(&home, &["blue lamp"]);
    assert_eq!(places(&answer), in_each(&["1.1", "2.1"]), "{answer}");
    assert_eq!(answer["complete"], true, "{answer}");
    assert_eq!(places(&search(&home, &["ATT"])), in_each(&["2.1", "2.2"]));
    for none in ["lam blue", "lue lamp", "lamp in the attic", "at"] {
        assert_eq!(places(&search(&home, &[none])), [""; 0], "{none}");
    }
    for it in answer["matches"].as_array().unwrap() {
        let command = it["open_command"].as_str().unwrap();
        let words: Vec<_> = command.split(' ').skip(1).collect();
        let shown = home.run(&words);
        let has_it = shown.contains("blue lamp") || shown.contains("blue_lamp.txt");
        assert!(has_it, "{command}: {shown}");
    }
    // In one, any piece of text.
    let one = search(&home, &["ue_la", "p1"]);
    assert_eq!(places(&one), ["p1 2.1"], "{one}");
}

#[test]
fn a_conversation_that_changed_is_found_as_it_is_now() {
    let home = Home::new();
    let stores = tempfile::tempdir().unwrap();
    let all = write_all(stores.path());
    let (id, store) = &all["claude"];
    home.run(&["spawn", "list"]);
    home.kill_daemon();
    write_thread(&home, "p1", "claude", id, store);
    home.delete_index();
    assert_eq!(places(&search(&home, &["attic"])), ["p1 2.1", "p1 2.2"]);

    let said = |kind: &str, text: &str| json!({"type": kind, "sessionId": id, "message": {"role": kind, "content": text}});
    write_lines(
        &store.join("projects/p/claude-1.jsonl"),
        &[
            said("user", "Where is the red lamp?"),
            said("assistant", "In the cellar."),
        ],
    );
    // Nothing of Meridian's was there when that was said, so a filling of the index looks.
    home.run(&["session", "index"]);
    assert_eq!(places(&search(&home, &["cellar"])), ["p1 2.1"]);
    assert_eq!(places(&search(&home, &["red lamp"])), ["p1 1.1"]);
    for gone in ["attic", "blue"] {
        assert_eq!(places(&search(&home, &[gone])), [""; 0], "{gone}");
    }

    std::fs::remove_file(store.join("projects/p/claude-1.jsonl")).unwrap();
    home.run(&["session", "index"]);
    let answer = search(&home, &["cellar"]);
    assert_eq!(places(&answer), [""; 0]);
    assert_eq!(answer["sources_unavailable"], 1, "{answer}");
}
