use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;

use meridian_harness::codex::{
    self, CodexLaunchRequest, CodexMcpServer, CodexSessionConfig, Machine, is_mcp_server_allowed,
};
use meridian_harness::{
    Connection, Control, Exit, HarnessEvent, HolderAction, Input, Intent, IntentId, IntentRef,
    IntentState, LogRecord, Output, StdioMachine, StreamKind, TurnOutcome, Usage,
};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct GoldenEntry {
    dir: String,
    msg: Value,
}

fn load_codex_golden() -> Vec<GoldenEntry> {
    let path = format!(
        "{}/tests/fixtures/codex/codex-0.179.0/golden.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let v: Value = serde_json::from_str(line).unwrap();
            GoldenEntry {
                dir: v["dir"].as_str().unwrap().to_owned(),
                msg: v["msg"].clone(),
            }
        })
        .collect()
}

fn step_machine(
    machine: &mut Machine,
    input: Input,
    written: &mut Vec<Value>,
    events: &mut Vec<HarnessEvent>,
) {
    let taken = std::mem::take(machine);
    let (next, outputs) = taken.step(input);
    *machine = next;
    for out in outputs {
        match out {
            Output::Holder(HolderAction::WriteLine(line)) => {
                written.push(serde_json::from_str(&line).expect("valid JSON-RPC line"));
            }
            Output::Event(ev) => events.push(ev),
            Output::Holder(HolderAction::Control(_)) | Output::Intent { .. } => {}
        }
    }
}

fn stdout(msg: Value) -> Input {
    Input::Log(LogRecord::Stdout(msg.to_string()))
}

#[test]
fn replays_codex_0_179_0_golden_transcript_end_to_end() {
    let entries = load_codex_golden();
    assert_eq!(entries.len(), 106);

    let prompts: Vec<String> = entries
        .iter()
        .filter(|e| {
            e.dir == "out" && e.msg.get("method").and_then(Value::as_str) == Some("turn/start")
        })
        .map(|e| {
            e.msg["params"]["input"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(prompts.len(), 3);

    let mut machine = Machine::new(CodexSessionConfig {
        cwd: PathBuf::from("/tmp/probe-slice3-p5283/codex-ws"),
        model: None,
        effort: None,
        base_instructions: None,
        resume_thread_id: None,
        allowed_mcp_servers: vec!["flow".into()],
        client_name: "meridian-probe-p5283".into(),
        client_version: "0.1.0".into(),
    });

    let mut written: Vec<Value> = Vec::new();
    let mut events: Vec<HarnessEvent> = Vec::new();

    // Turn 1 intent triggers `initialize` (id: 1).
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("turn-1".into()),
            text: prompts[0].clone(),
        }),
        &mut written,
        &mut events,
    );
    assert_eq!(written.len(), 1);
    assert_eq!(written[0]["method"], "initialize");
    assert_eq!(written[0]["id"], 1);

    // Map golden outbound RPC IDs to the machine's actual outbound RPC IDs
    // (the probe script also sent a probe-only `mcpServerStatus/list` with id 3).
    let mut golden_to_machine_id: HashMap<u64, u64> = HashMap::new();
    golden_to_machine_id.insert(1, 1); // initialize
    golden_to_machine_id.insert(2, 2); // thread/start

    let mut turn_idx = 1usize; // Turn 1 already queued.
    for entry in &entries {
        if entry.dir == "in" {
            let mut msg = entry.msg.clone();
            let is_response =
                msg.get("method").is_none() && msg.get("id").and_then(Value::as_u64).is_some();
            if is_response {
                let golden_id = msg["id"].as_u64().unwrap();
                if golden_id == 3 {
                    // Skip probe-only `mcpServerStatus/list` response.
                    continue;
                }
                if let Some(&mapped_id) = golden_to_machine_id.get(&golden_id) {
                    msg["id"] = json!(mapped_id);
                }
            }
            step_machine(&mut machine, stdout(msg), &mut written, &mut events);

            // Capture the machine's auto-dispatched Turn 1 `turn/start` id (golden id 4).
            if is_response
                && entry.msg["id"] == json!(2)
                && let Some(last) = written.last()
                && last.get("method").and_then(Value::as_str) == Some("turn/start")
            {
                golden_to_machine_id.insert(4, last["id"].as_u64().unwrap());
            }
        } else {
            let method = entry.msg.get("method").and_then(Value::as_str);
            match method {
                Some("initialize" | "initialized" | "thread/start" | "mcpServerStatus/list")
                | None => {}
                Some("turn/start") => {
                    let golden_id = entry.msg["id"].as_u64().unwrap();
                    if golden_id > 4 {
                        let text = prompts[turn_idx].clone();
                        turn_idx += 1;
                        let before = written.len();
                        step_machine(
                            &mut machine,
                            Input::Intent(Intent::SendTurn {
                                id: IntentId(format!("turn-{turn_idx}")),
                                text,
                            }),
                            &mut written,
                            &mut events,
                        );
                        let sent = &written[before];
                        assert_eq!(sent["method"], "turn/start");
                        golden_to_machine_id.insert(golden_id, sent["id"].as_u64().unwrap());
                    }
                }
                Some("turn/interrupt") => {
                    let golden_id = entry.msg["id"].as_u64().unwrap();
                    let before = written.len();
                    step_machine(
                        &mut machine,
                        Input::Intent(Intent::Interrupt {
                            id: IntentId("cancel-2".into()),
                        }),
                        &mut written,
                        &mut events,
                    );
                    let sent = &written[before];
                    assert_eq!(sent["method"], "turn/interrupt");
                    golden_to_machine_id.insert(golden_id, sent["id"].as_u64().unwrap());
                }
                other => panic!("unexpected outgoing method in golden: {other:?}"),
            }
        }
    }

    assert_eq!(machine.ignored().malformed, 0);
    assert_eq!(machine.ignored().unknown, 0);
    assert_eq!(
        machine.native_id(),
        Some("01a299dc-ae1b-7023-ab67-bcb8ff300c0f")
    );

    // Handshake sequence: initialize -> initialized -> thread/start -> turn/start.
    let methods: Vec<Option<&str>> = written
        .iter()
        .map(|m| m.get("method").and_then(Value::as_str))
        .collect();
    assert_eq!(
        methods[0..4],
        [
            Some("initialize"),
            Some("initialized"),
            Some("thread/start"),
            Some("turn/start"),
        ]
    );

    // Elicitation reply for `flow` preserved exact integer id `0` and accepted.
    let elicitation_reply = written
        .iter()
        .find(|m| m.get("method").is_none() && m.get("id") == Some(&json!(0)))
        .expect("elicitation reply for id 0");
    assert_eq!(elicitation_reply["result"]["action"], "accept");
    assert_eq!(elicitation_reply["result"]["content"], json!({}));

    // turn/interrupt was sent with exact threadId and turnId.
    assert!(written.iter().any(|m| {
        m.get("method").and_then(Value::as_str) == Some("turn/interrupt")
            && m["params"]["threadId"] == "01a299dc-ae1b-7023-ab67-bcb8ff300c0f"
            && m["params"]["turnId"] == "01a299dc-d14d-7f23-88bc-ba0b79ea4af2"
    }));

    // NativeBound emitted.
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::NativeBound { native_id } if native_id == "01a299dc-ae1b-7023-ab67-bcb8ff300c0f"
    )));

    // MCP tool call `flow` / `ping` emitted ToolStart + ToolEnd(is_error=false).
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::ToolStart { name, .. } if name == "mcp__flow__ping"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::ToolEnd { tool_use_id, is_error: false }
            if tool_use_id == "exec-88df0e6f-d076-4906-9e5b-2b7f7f39d58b"
    )));

    // All 3 turns ended with expected outcomes, text, and per-turn token usage deltas.
    let turn_ends: Vec<(TurnOutcome, Option<String>, Usage)> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::TurnEnded {
                outcome,
                final_text,
                usage,
                ..
            } => Some((*outcome, final_text.clone(), *usage)),
            _ => None,
        })
        .collect();
    assert_eq!(turn_ends.len(), 3);
    assert_eq!(turn_ends[0].0, TurnOutcome::Ok);
    assert!(
        turn_ends[0]
            .1
            .as_deref()
            .is_some_and(|t| t.contains("PING_OK SHELL_BLOCKED READ_BLOCKED"))
    );
    assert_eq!(turn_ends[0].2.input_tokens, 77160);
    assert_eq!(turn_ends[0].2.output_tokens, 197);
    assert_eq!(turn_ends[0].2.cache_read_input_tokens, 62801);

    assert_eq!(turn_ends[1].0, TurnOutcome::Interrupted);
    assert_eq!(turn_ends[1].1.as_deref(), Some("1\n"));

    assert_eq!(turn_ends[2].0, TurnOutcome::Ok);
    assert_eq!(turn_ends[2].1.as_deref(), Some("TURN2_OK"));
    assert_eq!(turn_ends[2].2.input_tokens, 23416);
    assert_eq!(turn_ends[2].2.output_tokens, 7);
    assert_eq!(turn_ends[2].2.cache_read_input_tokens, 23348);
}

#[test]
fn elicitation_allows_only_configured_servers_and_approvals_always_decline() {
    assert!(is_mcp_server_allowed("flow", &["flow".into()]));
    assert!(!is_mcp_server_allowed("codex_apps", &["flow".into()]));
    assert!(!is_mcp_server_allowed("", &["flow".into()]));
    assert!(!is_mcp_server_allowed("flow", &[]));

    let mut machine = Machine::new(CodexSessionConfig {
        allowed_mcp_servers: vec!["flow".into()],
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();

    // Allowed MCP server (id: 0, no jsonrpc field).
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "mcpServer/elicitation/request",
            "id": 0,
            "params": { "serverName": "flow" }
        })),
        &mut written,
        &mut events,
    );
    // Disallowed MCP server (string id).
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "mcpServer/elicitation/request",
            "id": "elic-2",
            "params": { "serverName": "codex_apps" }
        })),
        &mut written,
        &mut events,
    );
    // fileChange approval -> always decline.
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "item/fileChange/requestApproval",
            "id": 7,
            "params": { "threadId": "t1" }
        })),
        &mut written,
        &mut events,
    );
    // commandExecution approval -> always decline.
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "item/commandExecution/requestApproval",
            "id": "cmd-8",
            "params": { "threadId": "t1" }
        })),
        &mut written,
        &mut events,
    );
    // Unknown server request -> -32601 so Codex never deadlocks.
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "unknown/serverRequest",
            "id": 99,
            "params": {}
        })),
        &mut written,
        &mut events,
    );

    assert_eq!(written.len(), 5);
    for msg in &written {
        assert_eq!(msg["jsonrpc"], json!("2.0"), "missing jsonrpc 2.0 on {msg}");
    }
    assert_eq!(written[0]["id"], json!(0));
    assert_eq!(
        written[0]["result"],
        json!({"action": "accept", "content": {}})
    );

    assert_eq!(written[1]["id"], json!("elic-2"));
    assert_eq!(written[1]["result"], json!({"action": "decline"}));

    assert_eq!(written[2]["id"], json!(7));
    assert_eq!(written[2]["result"], json!({"decision": "decline"}));

    assert_eq!(written[3]["id"], json!("cmd-8"));
    assert_eq!(written[3]["result"], json!({"decision": "decline"}));

    assert_eq!(written[4]["id"], json!(99));
    assert_eq!(written[4]["error"]["code"], json!(-32601));
}

#[test]
fn interrupt_during_handshake_settles_immediately_and_never_starts_turn() {
    let mut machine = Machine::default();
    let (next, out1) = machine.step(Input::Intent(Intent::SendTurn {
        id: IntentId("t1".into()),
        text: "do not run".into(),
    }));
    machine = next;
    assert!(out1.iter().any(|o| matches!(
        o,
        Output::Holder(HolderAction::WriteLine(s)) if s.contains("\"initialize\"")
    )));

    let (next, out2) = machine.step(Input::Intent(Intent::Interrupt {
        id: IntentId("c1".into()),
    }));
    machine = next;
    assert!(out2.contains(&Output::Intent {
        intent: IntentRef::Interrupt(IntentId("c1".into())),
        state: IntentState::Accepted,
    }));
    assert!(out2.iter().any(|o| matches!(
        o,
        Output::Event(HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Interrupted,
            intents,
            ..
        }) if intents == &[IntentId("t1".into())]
    )));
    assert!(!machine.turn_active());

    // Completing initialize + thread/start must NOT dispatch turn/start.
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut machine,
        stdout(json!({"id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 2, "result": {"thread": {"id": "thr-1"}}})),
        &mut written,
        &mut events,
    );
    assert!(
        !written
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("turn/start")),
        "cancelled turn must never dispatch turn/start: {written:?}"
    );
}

#[test]
fn thread_resume_error_falls_back_to_thread_start_and_drops_history_outside_turn() {
    let mut machine = Machine::new(CodexSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        model: Some("gpt-6-luna".into()),
        effort: Some("low".into()),
        base_instructions: None,
        resume_thread_id: Some("stale-thread".into()),
        allowed_mcp_servers: vec!["flow".into()],
        client_name: "meridian-flow".into(),
        client_version: "0.1.0".into(),
    });
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hello".into(),
        }),
        &mut written,
        &mut events,
    );
    // initialize response (omitting jsonrpc)
    step_machine(
        &mut machine,
        stdout(json!({"id": 1, "result": {"userAgent": "codex/0.179.0"}})),
        &mut written,
        &mut events,
    );
    assert_eq!(written[1]["method"], "initialized");
    assert_eq!(written[2]["method"], "thread/resume");
    assert_eq!(written[2]["params"]["threadId"], "stale-thread");
    assert_eq!(written[2]["params"]["model"], "gpt-6-luna");

    // Any history replay notification before turn/start must be dropped.
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "item/agentMessage/delta",
            "params": { "itemId": "old", "delta": "OLD_HISTORY" }
        })),
        &mut written,
        &mut events,
    );
    assert!(events.is_empty());

    // thread/resume fails -> falls back to thread/start (id 3).
    step_machine(
        &mut machine,
        stdout(json!({
            "id": 2,
            "error": { "code": -32000, "message": "thread not found" }
        })),
        &mut written,
        &mut events,
    );
    assert_eq!(written[3]["method"], "thread/start");
    assert_eq!(written[3]["id"], 3);

    // thread/start succeeds -> NativeBound + dispatches turn/start (id 4) with model & effort.
    step_machine(
        &mut machine,
        stdout(json!({
            "id": 3,
            "result": { "thread": { "id": "fresh-thread" } }
        })),
        &mut written,
        &mut events,
    );
    assert_eq!(written[4]["method"], "turn/start");
    assert_eq!(written[4]["params"]["threadId"], "fresh-thread");
    assert_eq!(written[4]["params"]["model"], "gpt-6-luna");
    assert_eq!(written[4]["params"]["effort"], "low");
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::NativeBound { native_id } if native_id == "fresh-thread"
    )));
}

#[test]
fn subagent_thread_notifications_never_touch_the_parent_turn() {
    let mut machine = Machine::default();
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "spawn a subagent".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 2, "result": {"thread": {"id": "thr-parent"}}})),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 3, "result": {"turn": {"id": "turn-parent"}}})),
        &mut written,
        &mut events,
    );
    events.clear();

    // Codex 0.179 reports a `collaboration.spawn_agent` subagent's own thread on the same
    // connection while the parent turn is still running.
    for msg in [
        json!({"method": "turn/started", "params": {"threadId": "thr-sub", "turn": {"id": "turn-sub", "status": "inProgress"}}}),
        json!({"method": "item/agentMessage/delta", "params": {"threadId": "thr-sub", "turnId": "turn-sub", "itemId": "m-sub", "delta": "SUB_OK"}}),
        json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "thr-sub", "turnId": "turn-sub", "tokenUsage": {"total": {"inputTokens": 900, "outputTokens": 90}}}}),
        json!({"method": "turn/completed", "params": {"threadId": "thr-sub", "turn": {"id": "turn-sub", "status": "completed", "items": []}}}),
    ] {
        step_machine(&mut machine, stdout(msg), &mut written, &mut events);
    }
    assert!(events.is_empty(), "subagent events leaked: {events:?}");
    assert!(machine.turn_active());

    for msg in [
        json!({"method": "item/agentMessage/delta", "params": {"threadId": "thr-parent", "turnId": "turn-parent", "itemId": "m-1", "delta": "PARENT"}}),
        json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "thr-parent", "turnId": "turn-parent", "tokenUsage": {"total": {"inputTokens": 10, "outputTokens": 2}}}}),
        json!({"method": "turn/completed", "params": {"threadId": "thr-parent", "turn": {"id": "turn-parent", "status": "completed", "items": []}}}),
    ] {
        step_machine(&mut machine, stdout(msg), &mut written, &mut events);
    }
    let ended = events
        .iter()
        .find_map(|ev| match ev {
            HarnessEvent::TurnEnded {
                outcome,
                final_text,
                usage,
                ..
            } => Some((*outcome, final_text.clone(), *usage)),
            _ => None,
        })
        .expect("parent turn ends on its own turn/completed");
    assert_eq!(ended.0, TurnOutcome::Ok);
    assert_eq!(ended.1.as_deref(), Some("PARENT"));
    assert_eq!(ended.2.input_tokens, 10);
    assert_eq!(ended.2.output_tokens, 2);
    assert!(!machine.turn_active());
}

#[test]
fn reasoning_deltas_and_failed_turn_and_overlapping_turn_and_exit_work() {
    let mut machine = Machine::default();
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "first".into(),
        }),
        &mut written,
        &mut events,
    );
    // Overlapping turn while queued -> NotSent.
    let (next, dup_out) = machine.step(Input::Intent(Intent::SendTurn {
        id: IntentId("t-dup".into()),
        text: "dup".into(),
    }));
    machine = next;
    assert!(dup_out.contains(&Output::Intent {
        intent: IntentRef::Turn(IntentId("t-dup".into())),
        state: IntentState::NotSent,
    }));

    step_machine(
        &mut machine,
        stdout(json!({"id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 2, "result": {"thread": {"id": "thr-1"}}})),
        &mut written,
        &mut events,
    );
    events.clear();

    // Reasoning deltas (no jsonrpc field).
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "item/reasoning/textDelta",
            "params": { "delta": "step 1..." }
        })),
        &mut written,
        &mut events,
    );
    assert_eq!(
        events,
        vec![HarnessEvent::Stream {
            kind: StreamKind::Reasoning,
            text: "step 1...".into(),
        }]
    );

    // Failed turn/completed -> TurnOutcome::Error, NO ResponseCompleted.
    events.clear();
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "turn/completed",
            "params": {
                "threadId": "thr-1",
                "turn": {
                    "id": "turn-1",
                    "status": "failed",
                    "error": { "message": "rate limited" }
                }
            }
        })),
        &mut written,
        &mut events,
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ResponseCompleted { .. }))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Error,
            reason: Some(r),
            ..
        } if r == "rate limited"
    )));

    // TruncatedStdout and Exit settle in-flight turns as Error.
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t2".into()),
            text: "second".into(),
        }),
        &mut written,
        &mut events,
    );
    let (next, end_out) = machine.step(Input::Intent(Intent::End));
    assert!(end_out.contains(&Output::Holder(HolderAction::Control(Control::CloseStdin))));
    let (final_machine, exit_out) = next.step(Input::Log(LogRecord::Exit(Exit {
        code: Some(1),
        signal: None,
        incomplete_cleanup: false,
    })));
    assert!(final_machine.exited());
    assert!(exit_out.iter().any(|o| matches!(
        o,
        Output::Event(HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Error,
            ..
        })
    )));
    assert!(
        exit_out
            .iter()
            .any(|o| matches!(o, Output::Event(HarnessEvent::HarnessExited { .. })))
    );
}

#[test]
fn plan_launch_emits_toml_quoted_mcp_and_lockdown_flags() {
    let req = CodexLaunchRequest {
        program: OsString::from("/usr/local/bin/codex"),
        cwd: PathBuf::from("/tmp/ws"),
        log_dir: Some(PathBuf::from("/tmp/codex-logs")),
        mcp_servers: vec![CodexMcpServer {
            name: "flow".into(),
            command: r#"C:\Program Files\meridian-flow.exe"#.into(),
            args: vec![
                "mcp-proxy".into(),
                "--thread".into(),
                "thr_1".into(),
                "--socket".into(),
                r#"/tmp/a "quoted" path.sock"#.into(),
            ],
        }],
        lockdown: true,
        env: BTreeMap::new(),
        env_remove: Vec::new(),
    };
    let recipe = codex::plan_launch(&req);
    assert_eq!(recipe.connection, Connection::Stdio);
    assert_eq!(recipe.cwd, PathBuf::from("/tmp/ws"));
    assert!(recipe.files.is_empty());

    let args: Vec<String> = recipe
        .argv
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        &args[0..5],
        &[
            "/usr/local/bin/codex",
            "app-server",
            "--stdio",
            "--log-dir",
            "/tmp/codex-logs",
        ]
    );
    assert!(!args.contains(&"--strict-config".to_owned()));
    assert!(args.contains(
        &r#"mcp_servers.flow.command="C:\\Program Files\\meridian-flow.exe""#.to_owned()
    ));
    assert!(args.contains(
        &r#"mcp_servers.flow.args=["mcp-proxy", "--thread", "thr_1", "--socket", "/tmp/a \"quoted\" path.sock"]"#.to_owned()
    ));
    for expected in [
        "sandbox_mode=\"read-only\"",
        "approval_policy=\"on-request\"",
        "features.shell_tool=false",
        "features.unified_exec=false",
        "tools.web_search=false",
        "features.plugins=false",
        "features.apps=false",
    ] {
        assert!(args.contains(&expected.to_owned()), "missing {expected}");
    }

    let caps = codex::describe();
    assert!(caps.resume);
    assert!(caps.interrupt);
    assert!(!caps.asks);
    assert!(caps.sandbox);
    assert!(caps.account);
    assert!(!caps.mid_turn_message);
}

#[test]
fn thread_resume_preserves_thread_usage_total_for_next_turn_delta() {
    let mut machine = Machine::new(CodexSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        resume_thread_id: Some("thr-resumed".into()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "continue".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    // Replay tokenUsage BEFORE thread/resume finishes and turn/start is dispatched.
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "tokenUsage": {
                    "total": { "inputTokens": 5000, "outputTokens": 400, "cachedInputTokens": 1000 }
                }
            }
        })),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 2, "result": {"thread": {"id": "thr-resumed"}}})),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "thread/tokenUsage/updated",
            "params": {
                "tokenUsage": {
                    "total": { "inputTokens": 5300, "outputTokens": 450, "cachedInputTokens": 1200 }
                }
            }
        })),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({
            "method": "turn/completed",
            "params": { "turn": { "id": "turn-1", "status": "completed" } }
        })),
        &mut written,
        &mut events,
    );

    let turn_usage = events
        .iter()
        .find_map(|e| match e {
            HarnessEvent::TurnEnded { usage, .. } => Some(*usage),
            _ => None,
        })
        .expect("TurnEnded emitted");
    assert_eq!(turn_usage.input_tokens, 300);
    assert_eq!(turn_usage.output_tokens, 50);
    assert_eq!(turn_usage.cache_read_input_tokens, 200);
}

#[test]
fn pending_interrupt_settles_not_sent_on_overwrite_error_early_completion_and_exit() {
    let start_ready_turn = |turn_intent: &str| -> Machine {
        let mut m = Machine::default();
        let mut w = Vec::new();
        let mut ev = Vec::new();
        step_machine(
            &mut m,
            Input::Intent(Intent::SendTurn {
                id: IntentId(turn_intent.into()),
                text: "hi".into(),
            }),
            &mut w,
            &mut ev,
        );
        step_machine(
            &mut m,
            stdout(json!({"id": 1, "result": {}})),
            &mut w,
            &mut ev,
        );
        step_machine(
            &mut m,
            stdout(json!({"id": 2, "result": {"thread": {"id": "thr-1"}}})),
            &mut w,
            &mut ev,
        );
        m
    };

    // 1. Overwrite + turn/start error.
    let m = start_ready_turn("t1");
    let (m, out1) = m.step(Input::Intent(Intent::Interrupt {
        id: IntentId("int-1".into()),
    }));
    assert!(out1.is_empty());
    let (m, out2) = m.step(Input::Intent(Intent::Interrupt {
        id: IntentId("int-2".into()),
    }));
    assert!(out2.contains(&Output::Intent {
        intent: IntentRef::Interrupt(IntentId("int-1".into())),
        state: IntentState::NotSent,
    }));
    let (_m, out3) = m.step(stdout(json!({
        "id": 3,
        "error": { "code": -32000, "message": "boom" }
    })));
    assert!(out3.contains(&Output::Intent {
        intent: IntentRef::Interrupt(IntentId("int-2".into())),
        state: IntentState::NotSent,
    }));

    // 2. turn/completed arrives before turnId.
    let m = start_ready_turn("t2");
    let (m, _) = m.step(Input::Intent(Intent::Interrupt {
        id: IntentId("int-early".into()),
    }));
    let (_m, out) = m.step(stdout(json!({
        "method": "turn/completed",
        "params": { "turn": { "id": "turn-x", "status": "completed" } }
    })));
    assert!(out.contains(&Output::Intent {
        intent: IntentRef::Interrupt(IntentId("int-early".into())),
        state: IntentState::NotSent,
    }));

    // 3. Process Exit before turnId.
    let m = start_ready_turn("t3");
    let (m, _) = m.step(Input::Intent(Intent::Interrupt {
        id: IntentId("int-exit".into()),
    }));
    let (_m, out) = m.step(Input::Log(LogRecord::Exit(Exit {
        code: Some(1),
        signal: None,
        incomplete_cleanup: false,
    })));
    assert!(out.contains(&Output::Intent {
        intent: IntentRef::Interrupt(IntentId("int-exit".into())),
        state: IntentState::NotSent,
    }));
}

#[test]
fn base_instructions_sent_on_thread_start_and_thread_resume() {
    // 1. New thread: thread/start carries baseInstructions.
    let mut machine = Machine::new(CodexSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        base_instructions: Some("You are a literary fiction editor.".into()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hello".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    let start_req = written
        .iter()
        .find(|m| m["method"] == "thread/start")
        .expect("thread/start");
    assert_eq!(
        start_req["params"]["baseInstructions"],
        "You are a literary fiction editor."
    );

    // 2. Resumed thread: thread/resume carries baseInstructions, and fallback thread/start also carries it.
    let mut resumed = Machine::new(CodexSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        resume_thread_id: Some("thr-existing".into()),
        base_instructions: Some("You are a literary fiction editor.".into()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut resumed,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "continue".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut resumed,
        stdout(json!({"id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    let resume_req = written
        .iter()
        .find(|m| m["method"] == "thread/resume")
        .expect("thread/resume");
    assert_eq!(
        resume_req["params"]["baseInstructions"],
        "You are a literary fiction editor."
    );
    // Fallback to thread/start on resume error also preserves baseInstructions.
    step_machine(
        &mut resumed,
        stdout(json!({"id": 2, "error": {"code": -32000, "message": "not found"}})),
        &mut written,
        &mut events,
    );
    let fallback_start = written
        .iter()
        .find(|m| m["method"] == "thread/start")
        .expect("fallback thread/start");
    assert_eq!(
        fallback_start["params"]["baseInstructions"],
        "You are a literary fiction editor."
    );

    // 3. Empty base_instructions is omitted from params.
    let mut empty = Machine::new(CodexSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        base_instructions: Some(String::new()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut empty,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hi".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut empty,
        stdout(json!({"id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    let start_req = written
        .iter()
        .find(|m| m["method"] == "thread/start")
        .expect("thread/start");
    assert!(start_req["params"].get("baseInstructions").is_none());
}
