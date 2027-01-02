//! The numbers of turns and items are cited in people's notes, so each CLI's reader keeps them. The conversations are made up.

use meridian_engine::adapter::{HarnessKind, conversations};
use meridian_engine::transcript::{Builder, Content, Kept, Step};
use serde_json::{Value, json};

/// A line for each item: its number, and what it says.
fn read(cli: HarnessKind, lines: &[Value], unfinished: &str) -> Vec<String> {
    let store = tempfile::tempdir().unwrap();
    let path = store.path().join("made-up.jsonl");
    let lines: String = lines.iter().map(|it| format!("{it}\n")).collect();
    std::fs::write(&path, lines + unfinished).unwrap();
    let Kept::InFiles { read, .. } = conversations(cli).unwrap().kept else {
        panic!("{} has a database", cli.name());
    };
    let mut said = Vec::new();
    let mut tell = |step| match step {
        Step::Turn { .. } => {}
        Step::Item {
            turn,
            item,
            content,
            ..
        } => said.push(match content {
            Content::Setup(text) => format!("{turn}.{item} setup {text}"),
            Content::Said { by, text } => format!("{turn}.{item} {by:?} {text}"),
            Content::Call(tool) => format!("{turn}.{item} {} {}", tool.name, tool.body),
            Content::Output => format!("{turn}.{item} output"),
            Content::Note(text) => format!("{turn}.{item} note {text}"),
        }),
        Step::Result {
            turn, item, text, ..
        } => said.push(format!("{turn}.{item} gave {text}")),
    };
    let mut builder = Builder::new(&mut tell);
    read(std::fs::File::open(&path).unwrap(), &mut builder).unwrap();
    assert!(!builder.finish().incomplete, "{}", cli.name());
    said
}

/// The same conversation as each CLI writes it, with a line that it is still writing at the end.
#[test]
fn every_cli_s_conversation_has_the_same_numbers() {
    let claude = |kind: &str, content: Value| json!({"type": kind, "sessionId": "x", "message": {"role": kind, "content": content}});
    let claude = vec![
        claude("user", json!("Which files?")),
        claude("assistant", json!([{"type": "text", "text": "I look."}])),
        claude(
            "assistant",
            json!([
                {"type": "tool_use", "id": "1", "name": "Bash", "input": {"command": "ls"}},
                {"type": "tool_use", "id": "2", "name": "Bash", "input": {"command": "pwd"}},
            ]),
        ),
        claude(
            "user",
            json!([{"type": "tool_result", "tool_use_id": "2", "content": "/"}]),
        ),
        claude(
            "user",
            json!([{"type": "tool_result", "tool_use_id": "1", "content": "a b"}]),
        ),
        claude("assistant", json!("Two files.")),
        json!({"type": "system", "subtype": "compact_boundary", "summary": "It was about files."}),
        claude("user", json!("Thanks")),
    ];
    let codex = |payload: Value| json!({"type": "response_item", "payload": payload});
    let said = |role: &str, text: &str| json!({"type": "message", "role": role, "content": [{"text": text}]});
    let called = |id: &str, command: &str| json!({"type": "function_call", "call_id": id, "name": "shell", "arguments": json!({"cmd": command}).to_string()});
    let gave = |id: &str, text: &str| json!({"type": "function_call_output", "call_id": id, "output": text});
    let codex = vec![
        codex(said("user", "Which files?")),
        codex(said("assistant", "I look.")),
        codex(called("1", "ls")),
        codex(called("2", "pwd")),
        codex(gave("2", "/")),
        codex(gave("1", "a b")),
        codex(said("assistant", "Two files.")),
        json!({"type": "compacted", "payload": {"message": "It was about files."}}),
        codex(said("user", "Thanks")),
    ];
    let pi = |id: u32, parent: u32, message: Value| json!({"type": "message", "id": id.to_string(), "parentId": parent.to_string(), "message": message});
    let call = |id: &str, command: &str| json!({"type": "toolCall", "id": id, "name": "bash", "arguments": {"command": command}});
    let result = |id: &str, text: &str| json!({"role": "toolResult", "toolCallId": id, "content": [{"type": "text", "text": text}]});
    let mut pi = vec![
        json!({"type": "session", "id": "x", "version": 3, "cwd": "/"}),
        json!({"type": "message", "id": "1", "parentId": null, "message": {"role": "user", "content": "Which files?"}}),
        pi(
            9,
            1,
            json!({"role": "assistant", "provider": "x", "model": "x", "content": "Taken back."}),
        ),
        pi(
            2,
            1,
            json!({"role": "assistant", "provider": "x", "model": "x", "content": "I look."}),
        ),
        pi(
            3,
            2,
            json!({"role": "assistant", "provider": "x", "model": "x", "content": [call("1", "ls"), call("2", "pwd")]}),
        ),
        pi(4, 3, result("2", "/")),
        pi(5, 4, result("1", "a b")),
        pi(
            6,
            5,
            json!({"role": "assistant", "provider": "x", "model": "x", "content": "Two files."}),
        ),
    ];
    pi.push(
        json!({"type": "compaction", "id": "7", "parentId": "6", "summary": "It was about files."}),
    );
    pi.push(json!({"type": "message", "id": "8", "parentId": "7", "message": {"role": "user", "content": "Thanks"}}));
    let step = |kind: &str, content: &str| json!({"step_index": 0, "type": kind, "source": "USER_EXPLICIT", "content": content});
    let run = |command: &str| json!({"name": "run_command", "args": {"CommandLine": command}});
    let agy = vec![
        step(
            "USER_INPUT",
            "<USER_REQUEST>\nWhich files?\n</USER_REQUEST>",
        ),
        step("PLANNER_RESPONSE", "I look."),
        json!({"type": "PLANNER_RESPONSE", "content": "", "tool_calls": [run("ls"), run("pwd")]}),
        // It names no call, and answers them in order.
        step("GENERIC", "Created At: now\na b"),
        step("GENERIC", "/"),
        step("PLANNER_RESPONSE", "Two files."),
        step("CHECKPOINT", "It was about files."),
        step("USER_INPUT", "Thanks"),
    ];
    let expected = [
        "1.1 User Which files?",
        "2.1 Assistant I look.",
        "2.2 bash ls",
        "2.3 bash pwd",
        "2.2 gave a b",
        "2.3 gave /",
        "2.4 Assistant Two files.",
        "3.1 setup It was about files.",
        "4.1 User Thanks",
    ];
    for (cli, lines, unfinished) in [
        (HarnessKind::Claude, claude, r#"{"type":"assistant","mess"#),
        (
            HarnessKind::Codex,
            codex,
            r#"{"type":"response_item","payl"#,
        ),
        (HarnessKind::Pi, pi, r#"{"type":"message","id":"10","par"#),
        (HarnessKind::Agy, agy, r#"{"step_index":9,"type":"PLAN"#),
    ] {
        let mut said = read(cli, &lines, unfinished);
        // In the order of the calls, not of their results, and a summary when its segment ends.
        said.sort_by_key(|it| {
            let number = it.split(' ').next().unwrap().to_owned();
            (number, it.contains(" gave "))
        });
        let mut wanted = expected.map(str::to_owned);
        wanted.sort_by_key(|it| {
            let number = it.split(' ').next().unwrap().to_owned();
            (number, it.contains(" gave "))
        });
        assert_eq!(said, wanted, "{}", cli.name());
    }
}

#[test]
fn a_damaged_pi_entry_does_not_become_the_branch() {
    let lines = [
        json!({"type": "session", "id": "pi-1", "version": 3, "cwd": "/"}),
        json!({"type": "message", "id": "1", "parentId": null, "message": {"role": "user", "content": "Hello"}}),
        json!({"type": "message", "id": "2", "parentId": "1", "message": {"role": "assistant", "content": "Kept."}}),
        // Unusable entries: empty id, missing parentId, and unsupported leaf directive.
        json!({"type": "message", "id": "", "parentId": "2", "message": {"role": "assistant", "content": "Bad id."}}),
        json!({"type": "message", "id": "3", "message": {"role": "assistant", "content": "No parent."}}),
        json!({"type": "leaf", "id": "4", "parentId": "2"}),
    ];
    let store = tempfile::tempdir().unwrap();
    let path = store.path().join("2026_pi-1.jsonl");
    let body: String = lines.iter().map(|it| format!("{it}\n")).collect();
    std::fs::write(&path, body).unwrap();
    let Kept::InFiles { read, .. } = conversations(HarnessKind::Pi).unwrap().kept else {
        unreachable!();
    };
    let mut said = Vec::new();
    let mut tell = |step| {
        if let Step::Item {
            turn,
            item,
            content: Content::Said { by, text },
        } = step
        {
            said.push(format!("{turn}.{item} {by:?} {text}"));
        }
    };
    let mut builder = Builder::new(&mut tell);
    read(std::fs::File::open(&path).unwrap(), &mut builder).unwrap();
    let summary = builder.finish();
    assert_eq!(summary.id.as_deref(), Some("pi-1"));
    assert!(summary.incomplete);
    assert_eq!(said, ["1.1 User Hello", "2.1 Assistant Kept."]);
}
