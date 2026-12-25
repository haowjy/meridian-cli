use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use meridian_harness::acp::{
    self, AcpEnvVar, AcpLaunchRequest, AcpMcpServer, AcpSessionConfig, Machine, PermissionToolCall,
    is_mcp_tool_allowed,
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

fn load_agy_golden() -> Vec<GoldenEntry> {
    let path = format!(
        "{}/tests/fixtures/acp/agy-1.6.1/golden.jsonl",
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

#[test]
fn replays_agy_1_6_1_golden_transcript_end_to_end() {
    let entries = load_agy_golden();
    assert_eq!(entries.len(), 40);

    // Extract the 4 prompt texts from the golden transcript so Turn 1..4 match identically.
    let prompts: Vec<String> = entries
        .iter()
        .filter(|e| {
            e.dir == "out" && e.msg.get("method").and_then(Value::as_str) == Some("session/prompt")
        })
        .map(|e| {
            e.msg["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(prompts.len(), 4);

    let mut machine = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/probe-agy-p5174/ws"),
        mcp_servers: Vec::new(),
        allowed_mcp_servers: vec!["flow".into()],
        model: None,
        effort: Some("low".into()),
        resume_session_id: None,
        session_meta: None,
        initial_system_prompt: None,
        client_name: "meridian-probe-p5174".into(),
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

    let mut turn_idx = 1usize; // Turn 1 already submitted.
    for entry in &entries {
        if entry.dir == "in" {
            step_machine(
                &mut machine,
                Input::Log(LogRecord::Stdout(entry.msg.to_string())),
                &mut written,
                &mut events,
            );
        } else {
            let method = entry.msg.get("method").and_then(Value::as_str);
            match method {
                // Handshake & permission replies are emitted automatically by the machine.
                Some(
                    "initialize" | "initialized" | "session/new" | "session/set_config_option",
                )
                | None => {}
                Some("session/prompt") => {
                    // Turn 1 was sent before `initialize`; Turns 2..4 are sent when the golden log sends them.
                    let rpc_id = entry.msg["id"].as_u64().unwrap();
                    if rpc_id > 4 {
                        let text = prompts[turn_idx].clone();
                        turn_idx += 1;
                        step_machine(
                            &mut machine,
                            Input::Intent(Intent::SendTurn {
                                id: IntentId(format!("turn-{turn_idx}")),
                                text,
                            }),
                            &mut written,
                            &mut events,
                        );
                    }
                }
                Some("session/cancel") => {
                    step_machine(
                        &mut machine,
                        Input::Intent(Intent::Interrupt {
                            id: IntentId("cancel-3".into()),
                        }),
                        &mut written,
                        &mut events,
                    );
                }
                other => panic!("unexpected outgoing method in golden: {other:?}"),
            }
        }
    }

    assert_eq!(machine.ignored().malformed, 0);
    assert_eq!(machine.ignored().unknown, 0);
    assert_eq!(
        machine.native_id(),
        Some("63b9e823-0935-434f-92c1-4ce0cff0a8d3")
    );

    // Verify handshake sequence: initialize -> initialized -> session/new -> set_config_option -> prompt.
    let methods: Vec<Option<&str>> = written
        .iter()
        .map(|m| m.get("method").and_then(Value::as_str))
        .collect();
    assert_eq!(
        methods[0..5],
        [
            Some("initialize"),
            Some("initialized"),
            Some("session/new"),
            Some("session/set_config_option"),
            Some("session/prompt"),
        ]
    );

    // Verify permission replies preserve exact string JSON-RPC IDs ("1" -> allow, "2" -> deny).
    let perm_replies: Vec<&Value> = written
        .iter()
        .filter(|m| m.get("method").is_none() && m.get("result").is_some())
        .collect();
    assert_eq!(perm_replies.len(), 2);
    assert_eq!(perm_replies[0]["id"], json!("1"));
    assert_eq!(perm_replies[0]["result"]["outcome"]["optionId"], "allow");
    assert_eq!(perm_replies[1]["id"], json!("2"));
    assert_eq!(perm_replies[1]["result"]["outcome"]["optionId"], "deny");

    // Verify session/cancel notification was emitted.
    assert!(written.iter().any(|m| {
        m.get("method").and_then(Value::as_str) == Some("session/cancel")
            && m["params"]["sessionId"] == "63b9e823-0935-434f-92c1-4ce0cff0a8d3"
    }));

    // Verify NativeBound.
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::NativeBound { native_id } if native_id == "63b9e823-0935-434f-92c1-4ce0cff0a8d3"
    )));

    // Verify ModelsDiscovered prefers configOptions[category="model"] base IDs over availableModels.
    let discovered = events.iter().find_map(|e| match e {
        HarnessEvent::ModelsDiscovered {
            models,
            model_names,
        } => Some((models, model_names)),
        _ => None,
    });
    let (models, model_names) = discovered.expect("expected ModelsDiscovered from session/new");
    assert_eq!(models.first().map(String::as_str), Some("gemini-4-neon"));
    assert_eq!(
        model_names.get("gemini-4-neon").map(String::as_str),
        Some("Gemini Neon")
    );
    assert!(
        !models.iter().any(|m| m == "gemini-4-neon-high"),
        "must prefer configOptions base IDs over expanded availableModels"
    );

    // Verify streamed text chunks for Turn 1 ("NO_FLOW") and Turn 4 ("AFTER_CANCEL").
    let text_chunks: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::Stream {
                kind: StreamKind::Text,
                text,
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text_chunks, vec!["NO_FLOW", "AFTER_CANCEL"]);

    // Verify ToolStart / ToolEnd events for Turn 2.
    let tool_starts: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ToolStart { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        tool_starts,
        vec!["call_mcp_tool", "read_file", "run_command"]
    );

    let tool_ends: Vec<bool> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ToolEnd { is_error, .. } => Some(*is_error),
            _ => None,
        })
        .collect();
    assert_eq!(tool_ends, vec![false, false, true]);

    // Verify all 4 turns ended with expected outcomes and usage.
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
    assert_eq!(turn_ends.len(), 4);
    assert_eq!(turn_ends[0].0, TurnOutcome::Ok);
    assert_eq!(turn_ends[0].1.as_deref(), Some("NO_FLOW"));
    assert_eq!(turn_ends[0].2.input_tokens, 13805);
    assert_eq!(turn_ends[0].2.output_tokens, 118);

    assert_eq!(turn_ends[1].0, TurnOutcome::Ok);
    assert_eq!(turn_ends[2].0, TurnOutcome::Interrupted);
    assert_eq!(turn_ends[3].0, TurnOutcome::Ok);
    assert_eq!(turn_ends[3].1.as_deref(), Some("AFTER_CANCEL"));
    assert_eq!(turn_ends[3].2.cache_read_input_tokens, 12175);
}

#[test]
fn permission_policy_allows_only_configured_mcp_servers() {
    let make_call = |name: &str, args: Value, raw_input: Value| PermissionToolCall {
        tool_call_id: "call_1".into(),
        name: name.into(),
        args,
        raw_input,
    };
    let allowed = vec!["flow".to_string()];

    // Allowed: call_mcp_tool targeting "flow" or "flow_<8 lowercase hex>" (in args or rawInput),
    // and mcp__flow__*.
    assert!(is_mcp_tool_allowed(
        &make_call(
            "call_mcp_tool",
            json!({"ServerName": "flow", "ToolName": "ping"}),
            Value::Null,
        ),
        &allowed,
    ));
    assert!(is_mcp_tool_allowed(
        &make_call(
            "call_mcp_tool",
            Value::Null,
            json!({"ServerName": "flow_057f0ad9", "ToolName": "ping"}),
        ),
        &allowed,
    ));
    assert!(is_mcp_tool_allowed(
        &make_call("mcp__flow__write", json!({}), Value::Null),
        &allowed,
    ));

    // Empty allowlist denies everything.
    assert!(!is_mcp_tool_allowed(
        &make_call(
            "call_mcp_tool",
            json!({"ServerName": "flow", "ToolName": "ping"}),
            Value::Null,
        ),
        &[],
    ));
    assert!(!is_mcp_tool_allowed(
        &make_call("mcp__flow__write", json!({}), Value::Null),
        &[],
    ));

    // Denied: native tools, non-allowed MCP servers, missing ServerName, prefix/suffix spoofing.
    for denied in [
        make_call("run_command", json!({"CommandLine": "ls"}), Value::Null),
        make_call("write_file", json!({"Path": "/tmp/a"}), Value::Null),
        make_call(
            "call_mcp_tool",
            json!({"ServerName": "meridian", "ToolName": "spawn"}),
            Value::Null,
        ),
        make_call("call_mcp_tool", json!({"ToolName": "ping"}), Value::Null),
        make_call(
            "call_mcp_tool",
            json!({"ServerName": "flowchart", "ToolName": "ping"}),
            Value::Null,
        ),
        make_call(
            "call_mcp_tool",
            json!({"ServerName": "flow_prod", "ToolName": "ping"}),
            Value::Null,
        ),
        make_call(
            "call_mcp_tool",
            json!({"ServerName": "flow_admin", "ToolName": "ping"}),
            Value::Null,
        ),
        make_call(
            "call_mcp_tool",
            json!({"ServerName": "flow_1234567", "ToolName": "ping"}),
            Value::Null,
        ),
        make_call(
            "call_mcp_tool",
            json!({"ServerName": "flow_ABCDEF01", "ToolName": "ping"}),
            Value::Null,
        ),
        make_call(
            "call_mcp_tool",
            json!({"ServerName": "flow_057f0ad90", "ToolName": "ping"}),
            Value::Null,
        ),
    ] {
        assert!(
            !is_mcp_tool_allowed(&denied, &allowed),
            "must deny {denied:?}"
        );
    }
}

fn stdout(msg: Value) -> Input {
    Input::Log(LogRecord::Stdout(msg.to_string()))
}

/// Drives `machine` through `initialize` and `session/new` until turn `t1` is dispatched.
fn start_turn(machine: &mut Machine, written: &mut Vec<Value>, events: &mut Vec<HarnessEvent>) {
    step_machine(
        machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hello".into(),
        }),
        written,
        events,
    );
    step_machine(
        machine,
        stdout(json!({ "jsonrpc": "2.0", "id": 1, "result": { "protocolVersion": 1 } })),
        written,
        events,
    );
    step_machine(
        machine,
        stdout(json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "s1" } })),
        written,
        events,
    );
    assert_eq!(written.last().unwrap()["method"], "session/prompt");
    events.clear();
}

#[test]
fn agent_thought_chunk_maps_to_reasoning_stream() {
    let mut machine = Machine::default();
    let mut written = Vec::new();
    let mut events = Vec::new();
    start_turn(&mut machine, &mut written, &mut events);

    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "s1",
                    "update": {
                        "sessionUpdate": "agent_thought_chunk",
                        "content": { "type": "text", "text": "Thinking through options..." }
                    }
                }
            })
            .to_string(),
        )),
        &mut written,
        &mut events,
    );

    assert_eq!(
        events,
        vec![HarnessEvent::Stream {
            kind: StreamKind::Reasoning,
            text: "Thinking through options...".into(),
        }]
    );
}

#[test]
fn session_load_error_automatically_falls_back_to_session_new() {
    let mut machine = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        mcp_servers: vec![AcpMcpServer {
            name: "flow".into(),
            command: "meridian-flow".into(),
            args: vec!["mcp-proxy".into()],
            env: vec![AcpEnvVar {
                name: "FLOW_TEST".into(),
                value: "1".into(),
            }],
        }],
        allowed_mcp_servers: vec!["flow".into()],
        model: None,
        effort: None,
        resume_session_id: Some("stale-session-id".into()),
        session_meta: None,
        initial_system_prompt: None,
        client_name: "meridian-flow".into(),
        client_version: "0.1.0".into(),
    });

    let mut written = Vec::new();
    let mut events = Vec::new();

    // 1. SendTurn -> initialize (id: 1)
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hello".into(),
        }),
        &mut written,
        &mut events,
    );
    assert_eq!(written.len(), 1);
    assert_eq!(written[0]["method"], "initialize");

    // 2. initialize result advertising loadSession: true -> initialized + session/load (id: 2)
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": true }
                }
            })
            .to_string(),
        )),
        &mut written,
        &mut events,
    );
    assert_eq!(written.len(), 3);
    assert_eq!(written[1]["method"], "initialized");
    assert_eq!(written[2]["method"], "session/load");
    assert_eq!(written[2]["params"]["sessionId"], "stale-session-id");

    // 3. session/load returns error -> automatically falls back to session/new (id: 3)
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "error": { "code": -32000, "message": "session not found" }
            })
            .to_string(),
        )),
        &mut written,
        &mut events,
    );
    assert_eq!(written.len(), 4);
    assert_eq!(written[3]["method"], "session/new");
    assert_eq!(written[3]["id"], 3);

    // 4. session/new succeeds -> NativeBound + dispatches queued session/prompt (id: 4)
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "result": { "sessionId": "fresh-session-id" }
            })
            .to_string(),
        )),
        &mut written,
        &mut events,
    );
    assert_eq!(written.len(), 5);
    assert_eq!(written[4]["method"], "session/prompt");
    assert_eq!(written[4]["params"]["sessionId"], "fresh-session-id");
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::NativeBound { native_id } if native_id == "fresh-session-id"
    )));
}

#[test]
fn plan_launch_never_emits_dangerously_skip_permissions() {
    let req = AcpLaunchRequest {
        program: OsString::from("agy"),
        args: vec![
            OsString::from("acp"),
            OsString::from("--stdio"),
            OsString::from("--dangerously-skip-permissions"),
        ],
        cwd: PathBuf::from("/tmp/ws"),
        env: BTreeMap::new(),
        env_remove: Vec::new(),
    };
    let recipe = acp::plan_launch(&req);
    assert_eq!(recipe.connection, Connection::Stdio);
    assert_eq!(recipe.cwd, PathBuf::from("/tmp/ws"));
    assert_eq!(
        recipe.argv,
        vec![
            OsString::from("agy"),
            OsString::from("acp"),
            OsString::from("--stdio"),
        ]
    );
    assert!(
        !recipe
            .argv
            .iter()
            .any(|a| a.to_string_lossy().contains("dangerously-skip-permissions"))
    );
    assert!(recipe.files.is_empty());

    let caps = acp::describe();
    assert!(caps.resume);
    assert!(caps.interrupt);
    assert!(!caps.asks);
    assert!(!caps.sandbox);
    assert!(!caps.account);
}

#[test]
fn exit_and_end_settle_inflight_turn_cleanly() {
    let mut machine = Machine::default();
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hi".into(),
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
fn interrupt_during_handshake_settles_immediately_and_never_sends_prompt() {
    // Case A: Interrupt during Initializing.
    {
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

        // Completing initialize + session/new must NOT dispatch session/prompt.
        let mut written = Vec::new();
        let mut events = Vec::new();
        step_machine(
            &mut machine,
            Input::Log(LogRecord::Stdout(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}).to_string(),
            )),
            &mut written,
            &mut events,
        );
        step_machine(
            &mut machine,
            Input::Log(LogRecord::Stdout(
                json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}).to_string(),
            )),
            &mut written,
            &mut events,
        );
        assert!(
            !written
                .iter()
                .any(|m| m.get("method").and_then(Value::as_str) == Some("session/prompt")),
            "cancelled turn must never send session/prompt: {written:?}"
        );
    }

    // Case B: Interrupt during Configuring (waiting on session/set_config_option).
    {
        let mut machine = Machine::new(AcpSessionConfig {
            effort: Some("low".into()),
            ..Default::default()
        });
        let mut written = Vec::new();
        let mut events = Vec::new();
        step_machine(
            &mut machine,
            Input::Intent(Intent::SendTurn {
                id: IntentId("t1".into()),
                text: "do not run".into(),
            }),
            &mut written,
            &mut events,
        );
        step_machine(
            &mut machine,
            Input::Log(LogRecord::Stdout(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}).to_string(),
            )),
            &mut written,
            &mut events,
        );
        step_machine(
            &mut machine,
            Input::Log(LogRecord::Stdout(
                json!({
                    "jsonrpc":"2.0",
                    "id":2,
                    "result":{
                        "sessionId":"s1",
                        "configOptions":[{"id":"thought_level","category":"thought_level","options":[{"value":"low"}]}]
                    }
                })
                .to_string(),
            )),
            &mut written,
            &mut events,
        );
        // Now in Configuring; interrupt before set_config_option returns.
        let (next, out) = machine.step(Input::Intent(Intent::Interrupt {
            id: IntentId("c2".into()),
        }));
        machine = next;
        assert!(out.contains(&Output::Intent {
            intent: IntentRef::Interrupt(IntentId("c2".into())),
            state: IntentState::Accepted,
        }));
        assert!(out.iter().any(|o| matches!(
            o,
            Output::Event(HarnessEvent::TurnEnded {
                outcome: TurnOutcome::Interrupted,
                intents,
                ..
            }) if intents == &[IntentId("t1".into())]
        )));

        // Config RPC response finishes -> Ready, still no session/prompt!
        step_machine(
            &mut machine,
            Input::Log(LogRecord::Stdout(
                json!({"jsonrpc":"2.0","id":3,"result":{}}).to_string(),
            )),
            &mut written,
            &mut events,
        );
        assert!(
            !written
                .iter()
                .any(|m| m.get("method").and_then(Value::as_str) == Some("session/prompt")),
            "cancelled turn must never send session/prompt after config RPC: {written:?}"
        );
    }
}

#[test]
fn session_prompt_waits_for_set_config_option_response_before_dispatching() {
    let mut machine = Machine::new(AcpSessionConfig {
        model: Some("gemini-4-neon".into()),
        effort: Some("low".into()),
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
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}).to_string(),
        )),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({
                "jsonrpc":"2.0",
                "id":2,
                "result":{
                    "sessionId":"s1",
                    "configOptions":[
                        {"id":"model","category":"model","options":[{"value":"gemini-4-neon"}]},
                        {"id":"thought_level","category":"thought_level","options":[{"value":"low"}]}
                    ]
                }
            })
            .to_string(),
        )),
        &mut written,
        &mut events,
    );

    // Both config RPCs sent (id 3 and 4), but session/prompt MUST NOT be sent yet!
    assert_eq!(machine.native_id(), Some("s1"));
    assert_eq!(
        written
            .iter()
            .filter(|m| m.get("method").and_then(Value::as_str) == Some("session/set_config_option"))
            .count(),
        2
    );
    assert!(
        !written
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("session/prompt"))
    );

    // First config RPC completes -> still waiting for second.
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":3,"result":{}}).to_string(),
        )),
        &mut written,
        &mut events,
    );
    assert!(
        !written
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("session/prompt"))
    );

    // Second config RPC completes -> now session/prompt dispatches!
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":4,"result":{}}).to_string(),
        )),
        &mut written,
        &mut events,
    );
    assert!(
        written
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("session/prompt"))
    );
}

#[test]
fn other_request_and_malformed_permission_request_receive_jsonrpc_replies() {
    let mut machine = Machine::default();
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({
                "jsonrpc": "2.0",
                "id": "srv-7",
                "method": "fs/read_text_file",
                "params": { "path": "/etc/passwd" }
            })
            .to_string(),
        )),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "session/request_permission"
            })
            .to_string(),
        )),
        &mut written,
        &mut events,
    );

    assert_eq!(written.len(), 2);
    assert_eq!(written[0]["id"], json!("srv-7"));
    assert_eq!(written[0]["error"]["code"], json!(-32601));
    assert_eq!(written[1]["id"], json!(99));
    assert_eq!(written[1]["result"]["outcome"]["outcome"], "cancelled");
}

#[test]
fn overlapping_send_turn_emits_not_sent_without_clobbering_inflight_turn() {
    let mut machine = Machine::default();

    // First turn starts handshake.
    let (next, _) = machine.step(Input::Intent(Intent::SendTurn {
        id: IntentId("t1".into()),
        text: "first".into(),
    }));
    machine = next;

    // Overlapping turn during handshake is rejected as NotSent.
    let (next, out_dup1) = machine.step(Input::Intent(Intent::SendTurn {
        id: IntentId("t2".into()),
        text: "second".into(),
    }));
    machine = next;
    assert!(out_dup1.contains(&Output::Intent {
        intent: IntentRef::Turn(IntentId("t2".into())),
        state: IntentState::NotSent,
    }));

    // Finish handshake -> t1 (not t2) is dispatched.
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}).to_string(),
        )),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}).to_string(),
        )),
        &mut written,
        &mut events,
    );
    let prompt = written
        .iter()
        .find(|m| m.get("method").and_then(Value::as_str) == Some("session/prompt"))
        .expect("t1 prompt dispatched");
    assert_eq!(prompt["params"]["prompt"][0]["text"], "first");

    // Overlapping turn while t1 is active is also rejected as NotSent.
    let (_next, out_dup2) = machine.step(Input::Intent(Intent::SendTurn {
        id: IntentId("t3".into()),
        text: "third".into(),
    }));
    assert!(out_dup2.contains(&Output::Intent {
        intent: IntentRef::Turn(IntentId("t3".into())),
        state: IntentState::NotSent,
    }));
}

#[test]
fn session_new_error_retries_session_new_and_prompt_error_skips_response_completed() {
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
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}).to_string(),
        )),
        &mut written,
        &mut events,
    );
    // session/new fails -> drops to Initialized, ends t1 with Error.
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"transient"}})
                .to_string(),
        )),
        &mut written,
        &mut events,
    );

    // Next turn retries session/new directly (NO second initialize!).
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t2".into()),
            text: "second".into(),
        }),
        &mut written,
        &mut events,
    );
    assert_eq!(
        written
            .iter()
            .filter(|m| m.get("method").and_then(Value::as_str) == Some("initialize"))
            .count(),
        1
    );
    assert_eq!(
        written
            .iter()
            .filter(|m| m.get("method").and_then(Value::as_str) == Some("session/new"))
            .count(),
        2
    );

    // Second session/new succeeds -> dispatches session/prompt (id: 4).
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":3,"result":{"sessionId":"s1"}}).to_string(),
        )),
        &mut written,
        &mut events,
    );
    events.clear();

    // session/prompt returns RPC error -> TurnEnded(Error), NO ResponseCompleted!
    step_machine(
        &mut machine,
        Input::Log(LogRecord::Stdout(
            json!({"jsonrpc":"2.0","id":4,"error":{"code":-32603,"message":"internal"}})
                .to_string(),
        )),
        &mut written,
        &mut events,
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ResponseCompleted { .. })),
        "ResponseCompleted must not be emitted on RPC error: {events:?}"
    );
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::TurnEnded {
            outcome: TurnOutcome::Error,
            ..
        }
    )));
}

#[test]
fn session_load_history_replay_never_reaches_the_new_turn() {
    let mut machine = Machine::new(AcpSessionConfig {
        resume_session_id: Some("old-session".into()),
        ..AcpSessionConfig::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "next".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "agentCapabilities": { "loadSession": true } }
        })),
        &mut written,
        &mut events,
    );
    assert_eq!(written.last().unwrap()["method"], "session/load");

    // ACP v1: the agent replays the earlier conversation before answering `session/load`.
    for update in [
        json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "old ask" } }),
        json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "OLD REPLY" } }),
        json!({ "sessionUpdate": "tool_call", "toolCallId": "old-tool", "title": "old tool" }),
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "old-tool", "status": "completed" }),
    ] {
        step_machine(
            &mut machine,
            stdout(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": "old-session", "update": update }
            })),
            &mut written,
            &mut events,
        );
    }
    assert!(events.is_empty(), "replayed history leaked: {events:?}");

    step_machine(
        &mut machine,
        stdout(json!({ "jsonrpc": "2.0", "id": 2, "result": {} })),
        &mut written,
        &mut events,
    );
    assert_eq!(written.last().unwrap()["method"], "session/prompt");
    step_machine(
        &mut machine,
        stdout(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "old-session",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "NEW" } }
            }
        })),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({ "jsonrpc": "2.0", "id": 3, "result": { "stopReason": "end_turn" } })),
        &mut written,
        &mut events,
    );
    let final_text = events.iter().find_map(|e| match e {
        HarnessEvent::TurnEnded { final_text, .. } => Some(final_text.clone()),
        _ => None,
    });
    assert_eq!(final_text, Some(Some("NEW".to_owned())));
}

#[test]
fn permission_reply_prefers_one_shot_options_over_persistent_ones() {
    let mut machine = Machine::new(AcpSessionConfig {
        allowed_mcp_servers: vec!["flow".into()],
        ..AcpSessionConfig::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    let options = json!([
        { "optionId": "always-allow", "kind": "allow_always" },
        { "optionId": "never", "kind": "reject_always" },
        { "optionId": "allow", "kind": "allow_once" },
        { "optionId": "deny", "kind": "reject_once" }
    ]);
    for (id, name) in [(1, "mcp__flow__ping"), (2, "run_command")] {
        step_machine(
            &mut machine,
            stdout(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "s1",
                    "toolCall": { "toolCallId": "c", "name": name },
                    "options": options
                }
            })),
            &mut written,
            &mut events,
        );
    }
    assert_eq!(written[0]["result"]["outcome"]["optionId"], "allow");
    assert_eq!(written[1]["result"]["outcome"]["optionId"], "deny");
}

#[test]
fn replays_opencode_2_6_4_golden_transcript_end_to_end() {
    let path = format!(
        "{}/tests/fixtures/acp/opencode-2.6.4/golden.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let entries: Vec<GoldenEntry> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let v: Value = serde_json::from_str(line).unwrap();
            GoldenEntry {
                dir: v["dir"].as_str().unwrap().to_owned(),
                msg: v["msg"].clone(),
            }
        })
        .collect();
    assert_eq!(entries.len(), 39);

    let prompts: Vec<String> = entries
        .iter()
        .filter(|e| {
            e.dir == "out" && e.msg.get("method").and_then(Value::as_str) == Some("session/prompt")
        })
        .map(|e| {
            e.msg["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(prompts.len(), 3);

    let mut machine = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/probe-slice3-p5283/opencode-ws"),
        mcp_servers: vec![AcpMcpServer {
            name: "flow".into(),
            command: "python3".into(),
            args: vec!["/tmp/probe-slice3-p5283/mcp_ping.py".into()],
            env: Vec::new(),
        }],
        allowed_mcp_servers: vec!["flow".into()],
        model: None,
        effort: None,
        resume_session_id: None,
        session_meta: None,
        initial_system_prompt: None,
        client_name: "meridian-probe-p5283".into(),
        client_version: "0.1.0".into(),
    });

    let mut written: Vec<Value> = Vec::new();
    let mut events: Vec<HarnessEvent> = Vec::new();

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

    let mut turn_idx = 1usize;
    for entry in &entries {
        if entry.dir == "in" {
            step_machine(
                &mut machine,
                Input::Log(LogRecord::Stdout(entry.msg.to_string())),
                &mut written,
                &mut events,
            );
        } else {
            let method = entry.msg.get("method").and_then(Value::as_str);
            match method {
                Some("initialize" | "initialized" | "session/new") | None => {}
                Some("session/prompt") => {
                    let rpc_id = entry.msg["id"].as_u64().unwrap();
                    if rpc_id > 3 {
                        let text = prompts[turn_idx].clone();
                        turn_idx += 1;
                        step_machine(
                            &mut machine,
                            Input::Intent(Intent::SendTurn {
                                id: IntentId(format!("turn-{turn_idx}")),
                                text,
                            }),
                            &mut written,
                            &mut events,
                        );
                    }
                }
                Some("session/cancel") => {
                    step_machine(
                        &mut machine,
                        Input::Intent(Intent::Interrupt {
                            id: IntentId("cancel-2".into()),
                        }),
                        &mut written,
                        &mut events,
                    );
                }
                other => panic!("unexpected outgoing method in opencode golden: {other:?}"),
            }
        }
    }

    assert_eq!(machine.ignored().malformed, 0);
    assert_eq!(machine.ignored().unknown, 0);
    assert_eq!(machine.native_id(), Some("ses_d66224e38ffeHdEvgQwNPhQELx"));

    // Verify handshake & inline mcpServers.
    assert_eq!(written[0]["method"], "initialize");
    assert_eq!(written[1]["method"], "initialized");
    assert_eq!(written[2]["method"], "session/new");
    assert_eq!(written[2]["params"]["mcpServers"][0]["name"], "flow");
    assert_eq!(written[3]["method"], "session/prompt");

    // Verify reasoning + text streaming and tool events.
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::Stream {
            kind: StreamKind::Reasoning,
            text,
        } if text.contains("lockout probe")
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::ToolStart { name, .. } if name == "execute"
    )));

    // Verify all 3 turns ended: Ok -> Interrupted -> Ok ("TURN2_OK").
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
            .is_some_and(|t| t.contains("PING_OK"))
    );
    assert_eq!(turn_ends[0].2.input_tokens, 6633);
    assert_eq!(turn_ends[0].2.output_tokens, 104);
    assert_eq!(turn_ends[0].2.cache_read_input_tokens, 32512);

    assert_eq!(turn_ends[1].0, TurnOutcome::Interrupted);

    assert_eq!(turn_ends[2].0, TurnOutcome::Ok);
    assert_eq!(turn_ends[2].1.as_deref(), Some("TURN2_OK"));
    assert_eq!(turn_ends[2].2.input_tokens, 50);
    assert_eq!(turn_ends[2].2.output_tokens, 4);
}

#[test]
fn initialize_declares_no_client_fs_or_terminal_capabilities() {
    let mut machine = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        mcp_servers: Vec::new(),
        allowed_mcp_servers: vec!["flow".into()],
        model: None,
        effort: None,
        resume_session_id: None,
        session_meta: None,
        initial_system_prompt: None,
        client_name: "meridian-flow".into(),
        client_version: "0.1.0".into(),
    });
    let mut written = Vec::new();
    let mut events = Vec::new();

    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hi".into(),
        }),
        &mut written,
        &mut events,
    );

    assert_eq!(written.len(), 1);
    assert_eq!(written[0]["method"], "initialize");
    let caps = &written[0]["params"]["clientCapabilities"];
    assert_eq!(caps["fs"]["readTextFile"], false);
    assert_eq!(caps["fs"]["writeTextFile"], false);
    assert_eq!(caps["terminal"], false);
}

#[test]
fn parse_session_created_result_prefers_config_options_and_falls_back_to_available_models() {
    // 1. Prefers configOptions[category="model"] over models.availableModels.
    let both = json!({
        "sessionId": "s1",
        "models": {
            "availableModels": [
                { "modelId": "expanded-high", "name": "Expanded (High)" }
            ]
        },
        "configOptions": [
            {
                "id": "thought_level",
                "category": "thought_level",
                "options": [{ "value": "low", "name": "Low" }]
            },
            {
                "id": "custom_model_cfg",
                "category": "model",
                "options": [
                    { "value": "  gemini-4-neon  ", "name": "  Gemini Neon  " },
                    { "value": "gemini-4-neon", "name": "Duplicate Ignored" },
                    { "value": "   ", "name": "Blank Ignored" },
                    { "value": "claude-opus-5-5", "name": "" }
                ]
            }
        ]
    });
    let parsed = acp::parse_session_created_result(&both);
    assert_eq!(parsed.models, vec!["gemini-4-neon", "claude-opus-5-5"]);
    assert_eq!(
        parsed.model_names,
        BTreeMap::from([("gemini-4-neon".into(), "Gemini Neon".into())])
    );

    // 2. Falls back to models.availableModels when configOptions has no model options.
    let fallback = json!({
        "sessionId": "s2",
        "configOptions": [
            { "id": "model", "category": "model", "options": [] }
        ],
        "models": {
            "availableModels": [
                { "modelId": "m-alpha", "name": "Alpha" },
                { "id": "m-beta", "name": "Beta" },
                { "modelId": "m-alpha", "name": "Alpha Dup" },
                { "modelId": "   ", "name": "Blank" }
            ]
        }
    });
    let parsed_fb = acp::parse_session_created_result(&fallback);
    assert_eq!(parsed_fb.models, vec!["m-alpha", "m-beta"]);
    assert_eq!(
        parsed_fb.model_names,
        BTreeMap::from([
            ("m-alpha".into(), "Alpha".into()),
            ("m-beta".into(), "Beta".into()),
        ])
    );
}

#[test]
fn session_new_and_load_include_meta_when_configured_and_omit_when_null_or_none() {
    let meta = json!({
        "antigravity": {
            "systemPrompt": {
                "append": "You are a literary editor."
            }
        }
    });
    let mut machine = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        session_meta: Some(meta.clone()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hi".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"jsonrpc": "2.0", "id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    let session_new = written
        .iter()
        .find(|m| m["method"] == "session/new")
        .expect("session/new");
    assert_eq!(session_new["params"]["_meta"], meta);

    // session/load carries it too: agy otherwise keeps the prompt the session started with.
    let mut resumed = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        resume_session_id: Some("ses_existing".into()),
        session_meta: Some(meta.clone()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut resumed,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hi".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut resumed,
        stdout(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "agentCapabilities": { "loadSession": true } }
        })),
        &mut written,
        &mut events,
    );
    let load = written
        .iter()
        .find(|m| m["method"] == "session/load")
        .expect("session/load");
    assert_eq!(load["params"]["sessionId"], "ses_existing");
    assert_eq!(load["params"]["_meta"], meta);

    // Value::Null is omitted.
    let mut null_meta = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        session_meta: Some(Value::Null),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut null_meta,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "hi".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut null_meta,
        stdout(json!({"jsonrpc": "2.0", "id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    let session_new = written
        .iter()
        .find(|m| m["method"] == "session/new")
        .expect("session/new");
    assert!(session_new["params"].get("_meta").is_none());
}

#[test]
fn initial_system_prompt_prepends_once_per_process_including_after_resume() {
    let expected_first = format!(
        "You are a literary editor.\n\n{}\n\nDraft chapter 1.",
        acp::INSTRUCTIONS_END
    );

    // 1. Brand-new session: Turn 1 prepends, Turn 2 does NOT.
    let mut machine = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        initial_system_prompt: Some("You are a literary editor.".into()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "Draft chapter 1.".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"jsonrpc": "2.0", "id": 1, "result": {}})),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        stdout(json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "ses_new"}})),
        &mut written,
        &mut events,
    );
    let prompts: Vec<&str> = written
        .iter()
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| m["params"]["prompt"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(prompts, vec![expected_first.as_str()]);

    // Complete Turn 1, then send Turn 2.
    step_machine(
        &mut machine,
        stdout(json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "end_turn"}})),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut machine,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t2".into()),
            text: "Now tighten the opening.".into(),
        }),
        &mut written,
        &mut events,
    );
    let prompts: Vec<&str> = written
        .iter()
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| m["params"]["prompt"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        prompts,
        vec![expected_first.as_str(), "Now tighten the opening."]
    );

    // 2. Resumed session via session/load: prepends on Turn 1, as the prompt may have changed.
    let mut resumed = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        resume_session_id: Some("ses_existing".into()),
        initial_system_prompt: Some("You are a literary editor.".into()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut resumed,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "Continue scene.".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut resumed,
        stdout(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "agentCapabilities": { "loadSession": true } }
        })),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut resumed,
        stdout(json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "ses_existing"}})),
        &mut written,
        &mut events,
    );
    let prompts: Vec<&str> = written
        .iter()
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| m["params"]["prompt"][0]["text"].as_str().unwrap())
        .collect();
    let expected_resumed = format!(
        "You are a literary editor.\n\n{}\n\nContinue scene.",
        acp::INSTRUCTIONS_END
    );
    assert_eq!(prompts, vec![expected_resumed.as_str()]);

    // 3. session/load fails and falls back to session/new: DOES prepend on Turn 1.
    let mut fallback = Machine::new(AcpSessionConfig {
        cwd: PathBuf::from("/tmp/ws"),
        resume_session_id: Some("ses_stale".into()),
        initial_system_prompt: Some("You are a literary editor.".into()),
        ..Default::default()
    });
    let mut written = Vec::new();
    let mut events = Vec::new();
    step_machine(
        &mut fallback,
        Input::Intent(Intent::SendTurn {
            id: IntentId("t1".into()),
            text: "Draft chapter 1.".into(),
        }),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut fallback,
        stdout(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "agentCapabilities": { "loadSession": true } }
        })),
        &mut written,
        &mut events,
    );
    // session/load fails -> machine falls back to session/new (id 3).
    step_machine(
        &mut fallback,
        stdout(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "error": { "code": -32000, "message": "session not found" }
        })),
        &mut written,
        &mut events,
    );
    step_machine(
        &mut fallback,
        stdout(json!({"jsonrpc": "2.0", "id": 3, "result": {"sessionId": "ses_fresh"}})),
        &mut written,
        &mut events,
    );
    let prompts: Vec<&str> = written
        .iter()
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| m["params"]["prompt"][0]["text"].as_str().unwrap())
        .collect();
    assert_eq!(prompts, vec![expected_first.as_str()]);
}
