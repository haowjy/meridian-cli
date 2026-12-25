use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use meridian_flow::{
    mcp_proxy::McpRouter,
    outbox::TurnOutbox,
    protocol::{RunEndedStatus, RunnerRuntimeEvent, RunnerStreamEvent, WarmSessionState},
    session::{
        DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, HarnessKind, HolderProcessSpawner, LogSender,
        OpenSessionSpec, ProcessHandle, ProcessSpawner, PromptSpec, SessionConfig, SessionManager,
        SpawnSpec, sweep_orphaned_holders,
    },
};
use meridian_harness::{Control, HolderAction, LogRecord};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Mutex, mpsc};

struct MockProcess {
    harness: HarnessKind,
    resume_session_id: Option<String>,
    commands: Arc<std::sync::Mutex<Vec<HolderAction>>>,
    log_tx: LogSender,
}

struct MockSpawner {
    spawned: Arc<std::sync::Mutex<Vec<MockProcess>>>,
    count: Arc<AtomicUsize>,
}

impl MockSpawner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            spawned: Arc::new(std::sync::Mutex::new(Vec::new())),
            count: Arc::new(AtomicUsize::new(0)),
        })
    }
}

impl ProcessSpawner for MockSpawner {
    fn spawn(&self, spec: SpawnSpec, log_tx: LogSender) -> Result<ProcessHandle> {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let commands = Arc::new(std::sync::Mutex::new(Vec::new()));
        let commands_bg = Arc::clone(&commands);
        tokio::spawn(async move {
            while let Some(c) = cmd_rx.recv().await {
                commands_bg.lock().unwrap().push(c);
            }
        });
        self.count.fetch_add(1, Ordering::SeqCst);
        self.spawned.lock().unwrap().push(MockProcess {
            harness: spec.harness,
            resume_session_id: spec.resume_session_id,
            commands,
            log_tx,
        });
        Ok(ProcessHandle { cmd_tx })
    }
}

fn test_config(
    dir: &Path,
    unwind_timeout: Duration,
    warm_ttl: Duration,
    cap: usize,
) -> SessionConfig {
    SessionConfig {
        home: dir.to_path_buf(),
        machine_id: "mach_1".into(),
        proxy_exe: PathBuf::from("meridian-flow"),
        daemon_ipc: "/tmp/test.sock".into(),
        unwind_timeout,
        warm_ttl,
        warm_idle_cap: cap,
    }
}

fn claude_result_line(is_error: bool) -> LogRecord {
    LogRecord::Stdout(
        serde_json::json!({
            "type": "result",
            "subtype": if is_error { "error_during_execution" } else { "success" },
            "is_error": is_error,
            "result": "done",
            "session_id": "sess_claude_1"
        })
        .to_string(),
    )
}

#[tokio::test]
async fn open_session_rejects_unknown_harness() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        MockSpawner::new(),
        Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        )),
        McpRouter::new(),
    );
    let err = mgr
        .open_session(OpenSessionSpec {
            thread_id: "thr_unknown".into(),
            harness: "unknown-cli".into(),
            cwd_key: "novel/thr_unknown".into(),
            agent_prompt: "prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unsupported harness"));
}

#[tokio::test]
async fn acp_session_streams_denies_native_tools_cancels_and_reuses_warm_process() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );

    // Open with "acp" -> attributed to "acp" installation with clean workspace (no agy plugin).
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_acp".into(),
        harness: "acp".into(),
        cwd_key: "novel/thr_acp".into(),
        agent_prompt: "Write crisply.".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();
    let acp_ws = dir.path().join("workspaces/novel/thr_acp");
    assert!(!acp_ws.join(".agy").exists());
    assert!(!acp_ws.join(".agents").exists());

    // Turn 1: triggers ACP initialize handshake.
    mgr.prompt(PromptSpec {
        thread_id: "thr_acp".into(),
        turn_id: "t1".into(),
        prompt: "Hello ACP".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

    let send_stdout = |idx: usize, val: serde_json::Value| {
        let procs = spawner.spawned.lock().unwrap();
        procs[idx]
            .log_tx
            .send(Ok(LogRecord::Stdout(val.to_string())))
            .unwrap();
    };
    let written_json = |idx: usize| -> Vec<serde_json::Value> {
        let procs = spawner.spawned.lock().unwrap();
        let cmds = procs[idx].commands.lock().unwrap();
        cmds.iter()
            .filter_map(|c| match c {
                HolderAction::WriteLine(s) => serde_json::from_str(s).ok(),
                _ => None,
            })
            .collect()
    };

    // 1. initialize -> initialized + session/new (with inline flow MCP server).
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": { "loadSession": true }
            }
        }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    let cmds = written_json(0);
    assert!(cmds.iter().any(|m| m["method"] == "initialized"));
    let session_new = cmds
        .iter()
        .find(|m| m["method"] == "session/new")
        .expect("session/new must be sent");
    assert_eq!(session_new["params"]["mcpServers"][0]["name"], "flow");
    assert!(
        session_new["params"].get("_meta").is_none(),
        "generic ACP must not send antigravity _meta"
    );

    // 2. session/new -> dispatches session/prompt (id: 3) with prepended system prompt.
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": { "sessionId": "acp-sess-1" }
        }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    let prompt_req = written_json(0)
        .into_iter()
        .find(|m| m["method"] == "session/prompt" && m["params"]["sessionId"] == "acp-sess-1")
        .expect("session/prompt must be sent");
    let prompt_text = prompt_req["params"]["prompt"][0]["text"]
        .as_str()
        .expect("prompt text");
    assert!(prompt_text.contains("Write crisply."));
    assert!(prompt_text.contains("<!-- meridian:instructions-end -->"));
    assert!(prompt_text.contains("Hello ACP"));

    // 3. Stream text delta + native tool permission ask (must be denied!).
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Hello from ACP" }
                }
            }
        }),
    );
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": "perm-9",
            "method": "session/request_permission",
            "params": {
                "sessionId": "acp-sess-1",
                "toolCall": {
                    "toolCallId": "tc1",
                    "name": "run_command",
                    "args": { "CommandLine": "rm -rf /" }
                },
                "options": [
                    { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                    { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
                ]
            }
        }),
    );
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": {
                "stopReason": "end_turn",
                "usage": { "inputTokens": 42, "outputTokens": 7 }
            }
        }),
    );
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Verify permission denial reply preserved string id "perm-9".
    let cmds = written_json(0);
    assert!(
        cmds.iter()
            .any(|m| { m["id"] == "perm-9" && m["result"]["outcome"]["optionId"] == "deny" })
    );

    // Verify outbox received streamed text, TurnCompleted (harness = "acp"), and RunEnded(Ok).
    let entries = outbox.lock().await.replay_after("t1", 0).unwrap();
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::Stream {
            event: RunnerStreamEvent::TextDelta { text, .. }
        } if text == "Hello from ACP"
    )));
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::TurnCompleted {
            runner_kind,
            external_session_ref: Some(r),
            ..
        } if runner_kind == "acp"
            && r.harness == "acp"
            && r.session_id == "acp-sess-1"
            && r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_acp_"))
    )));
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::RunEnded {
            status: RunEndedStatus::Ok,
            ..
        }
    )));

    // Verify warm_sessions_by_harness attributes it to "acp", not "claude".
    let by_harness = mgr.warm_sessions_by_harness().await;
    assert!(!by_harness.contains_key("claude"));
    let acp_warm = by_harness.get("acp").expect("acp warm session");
    assert_eq!(acp_warm.len(), 1);
    assert_eq!(acp_warm[0].state, WarmSessionState::IdleWarm);
    assert_eq!(acp_warm[0].session_id, "acp-sess-1");

    // Turn 2: reuses the SAME warm ACP process (spawn count stays 1), then cancels.
    mgr.prompt(PromptSpec {
        thread_id: "thr_acp".into(),
        turn_id: "t2".into(),
        prompt: "Count to 200".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

    mgr.cancel("thr_acp", "t2").await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        written_json(0)
            .iter()
            .any(|m| m["method"] == "session/cancel" && m["params"]["sessionId"] == "acp-sess-1")
    );

    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "result": { "stopReason": "cancelled" }
        }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    let acp_warm = &mgr.warm_sessions_by_harness().await["acp"];
    assert_eq!(acp_warm[0].state, WarmSessionState::IdleWarm);
}

#[tokio::test]
async fn agy_session_delivers_prompt_via_meta_writes_plugin_and_attributes_to_agy() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let discovery = meridian_flow::model_discovery::ModelDiscoveryStore::with_detected(
        dir.path().to_path_buf(),
        "mach_test".into(),
        vec![
            meridian_flow::config::DetectedCli {
                harness: "agy",
                binary: "agy".into(),
                version: Some("1.6.1".into()),
                verified_isolation: false,
            },
            meridian_flow::config::DetectedCli {
                harness: "acp",
                binary: "/opt/custom-acp".into(),
                version: Some("custom".into()),
                verified_isolation: false,
            },
        ],
    )
    .unwrap();
    let mgr = SessionManager::new(
        test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );
    mgr.set_model_discovery(Arc::clone(&discovery));

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_agy".into(),
        harness: "agy".into(),
        cwd_key: "novel/thr_agy".into(),
        agent_prompt: "Write crisply.".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    // Workspace must carry the agy isolation plugin.
    let agy_ws = dir.path().join("workspaces/novel/thr_agy");
    assert!(agy_ws.join(".agents/plugins.json").is_file());
    assert!(agy_ws.join(".agy/plugin.json").is_file());
    assert!(agy_ws.join(".agy/hooks.json").is_file());

    mgr.prompt(PromptSpec {
        thread_id: "thr_agy".into(),
        turn_id: "t1".into(),
        prompt: "Hello Agy".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
    assert_eq!(spawner.spawned.lock().unwrap()[0].harness, HarnessKind::Agy);

    let send_stdout = |val: serde_json::Value| {
        let procs = spawner.spawned.lock().unwrap();
        procs[0]
            .log_tx
            .send(Ok(LogRecord::Stdout(val.to_string())))
            .unwrap();
    };
    let written_json = || -> Vec<serde_json::Value> {
        let procs = spawner.spawned.lock().unwrap();
        let cmds = procs[0].commands.lock().unwrap();
        cmds.iter()
            .filter_map(|c| match c {
                HolderAction::WriteLine(s) => serde_json::from_str(s).ok(),
                _ => None,
            })
            .collect()
    };

    send_stdout(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "protocolVersion": 1,
            "agentCapabilities": { "loadSession": true }
        }
    }));
    tokio::time::sleep(Duration::from_millis(30)).await;
    let session_new = written_json()
        .into_iter()
        .find(|m| m["method"] == "session/new")
        .expect("session/new must be sent");
    assert_eq!(
        session_new["params"]["_meta"]["antigravity"]["systemPrompt"]["append"],
        "Write crisply."
    );

    send_stdout(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "result": {
            "sessionId": "agy-sess-1",
            "configOptions": [{
                "id": "model",
                "category": "model",
                "options": [{ "value": "gemini-4-neon", "name": "Gemini Neon" }]
            }]
        }
    }));
    tokio::time::sleep(Duration::from_millis(30)).await;
    let prompt_req = written_json()
        .into_iter()
        .find(|m| m["method"] == "session/prompt" && m["params"]["sessionId"] == "agy-sess-1")
        .expect("session/prompt must be sent");
    assert_eq!(prompt_req["params"]["prompt"][0]["text"], "Hello Agy");

    send_stdout(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "result": { "stopReason": "end_turn" }
    }));
    tokio::time::sleep(Duration::from_millis(40)).await;

    let entries = outbox.lock().await.replay_after("t1", 0).unwrap();
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::TurnCompleted {
            runner_kind,
            external_session_ref: Some(r),
            ..
        } if runner_kind == "agy"
            && r.harness == "agy"
            && r.session_id == "agy-sess-1"
            && r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_agy_"))
    )));

    let by_harness = mgr.warm_sessions_by_harness().await;
    assert!(by_harness.contains_key("agy"));
    assert!(!by_harness.contains_key("acp"));

    // Live model discovery must update "agy" and leave "acp" untouched.
    let insts = discovery.current_installations();
    let agy_inst = insts.iter().find(|i| i.harness == "agy").unwrap();
    assert_eq!(
        agy_inst.capabilities.models,
        Some(vec!["gemini-4-neon".into()])
    );
    let acp_inst = insts.iter().find(|i| i.harness == "acp").unwrap();
    assert_eq!(acp_inst.capabilities.models, None);
}

#[tokio::test]
async fn stop_unwind_queues_prompt_and_dispatches_on_warm_process_when_clean() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        outbox,
        McpRouter::new(),
    );
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_1".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_1".into(),
        agent_prompt: "prompt".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_1".into(),
        turn_id: "t1".into(),
        prompt: "first".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

    // Cancel t1 -> Unwinding.
    mgr.cancel("thr_1", "t1").await.unwrap();

    // New prompt arrives during unwind -> queued (NOT refused!).
    mgr.prompt(PromptSpec {
        thread_id: "thr_1".into(),
        turn_id: "t2".into(),
        prompt: "second".into(),
        prior_conversation: Some("<prior>".into()),
        model: None,
        effort: None,
    })
    .await
    .unwrap();

    // Simulate CLI finishing t1 cleanly (interrupted) before 5 s timeout.
    {
        let procs = spawner.spawned.lock().unwrap();
        procs[0]
            .log_tx
            .send(Ok(LogRecord::Stdout(
                serde_json::json!({
                    "type": "result",
                    "subtype": "success",
                    "is_error": false,
                    "terminal_reason": "aborted_streaming",
                    "result": "",
                    "session_id": "sess_claude_1"
                })
                .to_string(),
            )))
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Dispatched on the SAME warm process (spawn count stays 1).
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
    let active = mgr.active_turns().await;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].turn_id, "t2");
}

#[tokio::test]
async fn stop_unwind_timeout_kills_holder_and_fresh_seeds_with_prior_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), Duration::from_millis(60), DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        outbox,
        McpRouter::new(),
    );

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_1".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_1".into(),
        agent_prompt: "prompt".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_1".into(),
        turn_id: "t1".into(),
        prompt: "first".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    mgr.cancel("thr_1", "t1").await.unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_1".into(),
        turn_id: "t2".into(),
        prompt: "second".into(),
        prior_conversation: Some("<prior_ctx>".into()),
        model: None,
        effort: None,
    })
    .await
    .unwrap();

    // Wait past unwind timeout (60 ms) without CLI finishing.
    tokio::time::sleep(Duration::from_millis(120)).await;

    // Old holder got Control::Stop and a fresh process (count == 2) was spawned with priorConversation!
    assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
    let procs = spawner.spawned.lock().unwrap();
    let first_cmds = procs[0].commands.lock().unwrap();
    assert!(first_cmds.contains(&HolderAction::Control(Control::Stop)));
    let second_cmds = procs[1].commands.lock().unwrap();
    assert!(second_cmds.iter().any(|c| match c {
        HolderAction::WriteLine(s) => s.contains("<prior_ctx>") && s.contains("second"),
        _ => false,
    }));
}

#[tokio::test]
async fn holder_log_closing_without_exit_settles_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_1".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_1".into(),
        agent_prompt: "p".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();
    let prompt = |turn: &str| PromptSpec {
        thread_id: "thr_1".into(),
        turn_id: turn.into(),
        prompt: "hi".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    };
    mgr.prompt(prompt("t1")).await.unwrap();

    // The holder never admitted us: its log stream ends with no exit record.
    spawner.spawned.lock().unwrap().clear();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let entries = outbox.lock().await.replay_after("t1", 0).unwrap();
    assert!(
        matches!(
            entries.last().map(|e| &e.event),
            Some(RunnerRuntimeEvent::RunEnded {
                status: RunEndedStatus::Error,
                ..
            })
        ),
        "turn must settle: {entries:?}"
    );
    // The thread takes its next prompt instead of refusing it as still in flight.
    mgr.prompt(prompt("t2")).await.unwrap();
}

#[tokio::test]
async fn warm_idle_cap_evicts_oldest_idle_process() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 2),
        spawner.clone(),
        outbox,
        McpRouter::new(),
    );

    for i in 1..=3 {
        let tid = format!("thr_{i}");
        mgr.open_session(OpenSessionSpec {
            thread_id: tid.clone(),
            harness: "claude".into(),
            cwd_key: format!("novel/cwd_{i}"),
            agent_prompt: "p".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();
        mgr.prompt(PromptSpec {
            thread_id: tid.clone(),
            turn_id: format!("t_{i}"),
            prompt: "hi".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        // Finish turn so it becomes IdleWarm.
        {
            let procs = spawner.spawned.lock().unwrap();
            procs[i - 1]
                .log_tx
                .send(Ok(claude_result_line(false)))
                .unwrap();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let warm = mgr.warm_sessions().await;
    let cold_count = warm
        .iter()
        .filter(|w| w.state == WarmSessionState::IdleCold)
        .count();
    let warm_count = warm
        .iter()
        .filter(|w| w.state == WarmSessionState::IdleWarm)
        .count();
    assert_eq!(warm_count, 2);
    assert_eq!(cold_count, 1);

    // Process 0 (oldest) received CloseStdin on eviction.
    {
        let procs = spawner.spawned.lock().unwrap();
        let p0_cmds = procs[0].commands.lock().unwrap();
        assert!(p0_cmds.contains(&HolderAction::Control(Control::CloseStdin)));
    }

    // Graceful shutdown closes remaining warm processes.
    mgr.shutdown_all().await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let procs = spawner.spawned.lock().unwrap();
    for idx in [1, 2] {
        let cmds = procs[idx].commands.lock().unwrap();
        assert!(cmds.contains(&HolderAction::Control(Control::CloseStdin)));
    }
}

#[tokio::test]
async fn next_prompt_reaches_a_fresh_process_after_the_previous_one_exited() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        )),
        McpRouter::new(),
    );
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_1".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_1".into(),
        agent_prompt: "p".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();
    let prompt = |turn: &str| PromptSpec {
        thread_id: "thr_1".into(),
        turn_id: turn.into(),
        prompt: "hi".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    };
    let exit = || {
        LogRecord::Exit(meridian_harness::Exit {
            code: Some(0),
            signal: None,
            incomplete_cleanup: false,
        })
    };
    let wrote_turn = |idx: usize| {
        let procs = spawner.spawned.lock().unwrap();
        let cmds = procs[idx].commands.lock().unwrap();
        cmds.iter().any(|c| matches!(c, HolderAction::WriteLine(_)))
    };

    // The CLI crashes mid-turn.
    mgr.prompt(prompt("t1")).await.unwrap();
    spawner.spawned.lock().unwrap()[0]
        .log_tx
        .send(Ok(exit()))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    mgr.prompt(prompt("t2")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(wrote_turn(1), "t2 must be written to the respawned CLI");

    // Idle eviction closes stdin of an idle CLI, which then exits.
    {
        let procs = spawner.spawned.lock().unwrap();
        procs[1].log_tx.send(Ok(claude_result_line(false))).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    {
        let procs = spawner.spawned.lock().unwrap();
        procs[1]
            .log_tx
            .send(Ok(LogRecord::Control(Control::CloseStdin)))
            .unwrap();
        procs[1].log_tx.send(Ok(exit())).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    mgr.prompt(prompt("t3")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(spawner.count.load(Ordering::SeqCst), 3);
    assert!(wrote_turn(2), "t3 must be written to the respawned CLI");
}

#[tokio::test]
async fn sweep_orphaned_holders_removes_dead_logs_stderr_and_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let runs_dir = home.join("runs");
    std::fs::create_dir_all(&runs_dir).unwrap();

    let dead_log = runs_dir.join("dead-run.log");
    let dead_stderr = dead_log.with_extension("holder.stderr");
    let unrelated = runs_dir.join("keep.txt");
    std::fs::write(&dead_log, b"old log").unwrap();
    std::fs::write(&dead_stderr, b"stderr output").unwrap();
    std::fs::write(&unrelated, b"keep me").unwrap();

    #[cfg(unix)]
    let sock_path = {
        let path =
            meridian_hold_client::socket_path_for_log(&home.join("run").join("hold"), &dead_log);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"stale socket").unwrap();
        path
    };

    sweep_orphaned_holders(home).await;

    assert!(!dead_log.exists(), "dead .log must be removed");
    assert!(!dead_stderr.exists(), "dead .holder.stderr must be removed");
    #[cfg(unix)]
    assert!(!sock_path.exists(), "stale holder socket must be removed");
    assert!(unrelated.exists(), "unrelated files must be left alone");
}

#[tokio::test]
async fn open_session_switching_harness_evicts_idle_warm_and_spawns_new_harness() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );

    // Start on Claude and finish a turn so the process sits in IdleWarm.
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_switch".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_switch".into(),
        agent_prompt: "prompt".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();
    mgr.prompt(PromptSpec {
        thread_id: "thr_switch".into(),
        turn_id: "t1".into(),
        prompt: "hi claude".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    spawner.spawned.lock().unwrap()[0]
        .log_tx
        .send(Ok(claude_result_line(false)))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    let t1_entries = outbox.lock().await.replay_after("t1", 0).unwrap();
    assert!(t1_entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::TurnCompleted {
            external_session_ref: Some(r),
            ..
        } if r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_claude_"))
    )));
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleWarm
    );

    // Switch the same thread to ACP -> must evict the IdleWarm Claude process!
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_switch".into(),
        harness: "acp".into(),
        cwd_key: "novel/thr_switch".into(),
        agent_prompt: "prompt".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    {
        let procs = spawner.spawned.lock().unwrap();
        assert_eq!(procs[0].harness, HarnessKind::Claude);
        assert!(
            procs[0]
                .commands
                .lock()
                .unwrap()
                .contains(&HolderAction::Control(Control::CloseStdin)),
            "old Claude warm process must receive CloseStdin on harness switch"
        );
    }
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleCold
    );

    // Next prompt must spawn a fresh ACP process!
    mgr.prompt(PromptSpec {
        thread_id: "thr_switch".into(),
        turn_id: "t2".into(),
        prompt: "hi acp".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
    assert_eq!(spawner.spawned.lock().unwrap()[1].harness, HarnessKind::Acp);
}

#[tokio::test]
async fn turn_ended_error_drops_process_to_idle_cold_instead_of_idle_warm() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_err".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_err".into(),
        agent_prompt: "prompt".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();
    mgr.prompt(PromptSpec {
        thread_id: "thr_err".into(),
        turn_id: "t1".into(),
        prompt: "boom".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();

    // Turn ends with TurnOutcome::Error.
    spawner.spawned.lock().unwrap()[0]
        .log_tx
        .send(Ok(claude_result_line(true)))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleCold
    );
    {
        let procs = spawner.spawned.lock().unwrap();
        assert!(
            procs[0]
                .commands
                .lock()
                .unwrap()
                .contains(&HolderAction::Control(Control::CloseStdin)),
            "errored process must receive CloseStdin"
        );
    }

    // Next prompt spawns a fresh process instead of reusing the errored one.
    mgr.prompt(PromptSpec {
        thread_id: "thr_err".into(),
        turn_id: "t2".into(),
        prompt: "retry".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
}

async fn read_http_request(sock: &mut tokio::net::TcpStream) -> (String, String) {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = sock.read(&mut tmp).await.unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP headers");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let first_line = headers_str.lines().next().unwrap_or("").to_owned();
    let content_len: usize = headers_str
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = sock.read(&mut tmp).await.unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP body");
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..header_end + content_len]).into_owned();
    (first_line, body)
}

#[tokio::test]
async fn local_harness_multi_turn_sse_streaming_with_mcp_tool_loop() {
    use meridian_flow::protocol::{JsonRpcResponse, JsonRpcVersion, RunnerClientFrame};
    use serde_json::json;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}/v1");

    // Mock OpenAI-compatible server:
    // 1) GET /v1/models
    // 2) POST /v1/chat/completions (Turn 1 step 1 -> reasoning + text + streamed tool_call)
    // 3) POST /v1/chat/completions (Turn 1 step 2 -> final text + usage)
    // 4) POST /v1/chat/completions (Turn 2 warm -> checks prior assistant message is in history)
    let server = tokio::spawn(async move {
        // 1. /v1/models
        let (mut sock, _) = listener.accept().await.unwrap();
        let (req_line, _) = read_http_request(&mut sock).await;
        assert!(req_line.starts_with("GET /v1/models "));
        let models_body = r#"{"data":[{"id":"qwen3:32b"}]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            models_body.len(),
            models_body
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        drop(sock);

        // 2. Turn 1 step 1
        let (mut sock, _) = listener.accept().await.unwrap();
        let (req_line, body) = read_http_request(&mut sock).await;
        assert!(req_line.starts_with("POST /v1/chat/completions "));
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["model"], "qwen3:32b");
        assert_eq!(parsed["stream"], true);
        assert_eq!(parsed["messages"][0]["role"], "system");
        assert_eq!(parsed["messages"][0]["content"], "You are an editor.");
        assert_eq!(parsed["messages"][1]["role"], "user");
        assert!(
            parsed["messages"][1]["content"]
                .as_str()
                .unwrap()
                .contains("Earlier context")
        );
        assert_eq!(parsed["tools"][0]["function"]["name"], "read_draft");

        let sse1 = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Let me check the draft.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Checking... \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_draft\",\"arguments\":\"{\\\"ch\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"apter\\\":1}\"}}]}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\n",
            "data: [DONE]\n\n"
        );
        let resp1 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse1.len(),
            sse1
        );
        sock.write_all(resp1.as_bytes()).await.unwrap();
        drop(sock);

        // 3. Turn 1 step 2 (after MCP tools/call result)
        let (mut sock, _) = listener.accept().await.unwrap();
        let (_, body) = read_http_request(&mut sock).await;
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let msgs = parsed["messages"].as_array().unwrap();
        assert!(
            msgs.iter().any(|m| m["role"] == "tool"
                && m["tool_call_id"] == "call_1"
                && m["content"] == "Chapter 1 text"),
            "expected tool result message in follow-up request: {msgs:?}"
        );
        let sse2 = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Done editing.\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        );
        let resp2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse2.len(),
            sse2
        );
        sock.write_all(resp2.as_bytes()).await.unwrap();
        drop(sock);

        // 4. Turn 2 (warm multi-turn)
        let (mut sock, _) = listener.accept().await.unwrap();
        let (_, body) = read_http_request(&mut sock).await;
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let msgs = parsed["messages"].as_array().unwrap();
        assert!(
            msgs.iter()
                .any(|m| m["role"] == "assistant" && m["content"] == "Done editing."),
            "warm turn 2 must retain prior assistant history: {msgs:?}"
        );
        assert_eq!(msgs.last().unwrap()["role"], "user");
        assert_eq!(msgs.last().unwrap()["content"], "Follow up");
        let sse3 =
            "data: {\"choices\":[{\"delta\":{\"content\":\"Turn 2 ok.\"}}]}\n\ndata: [DONE]\n\n";
        let resp3 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse3.len(),
            sse3
        );
        sock.write_all(resp3.as_bytes()).await.unwrap();
    });

    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mcp_router = McpRouter::new();
    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
    mcp_router.attach_ws(ws_tx).await;

    let router_srv = mcp_router.clone();
    let mcp_responder = tokio::spawn(async move {
        while let Some(frame) = ws_rx.recv().await {
            if let RunnerClientFrame::McpRequest {
                req_id,
                turn_id,
                payload,
                ..
            } = frame
            {
                let result = match payload.method.as_str() {
                    "tools/list" => json!({
                        "tools": [{
                            "name": "read_draft",
                            "description": "Reads a chapter draft",
                            "inputSchema": {
                                "type": "object",
                                "properties": { "chapter": { "type": "number" } }
                            }
                        }]
                    }),
                    "tools/call" => {
                        let params = payload.params.unwrap_or_default();
                        assert_eq!(
                            params.get("name").and_then(|v| v.as_str()),
                            Some("read_draft")
                        );
                        assert_eq!(params["arguments"]["chapter"], 1);
                        json!({
                            "content": [{ "type": "text", "text": "Chapter 1 text" }],
                            "isError": false
                        })
                    }
                    other => panic!("unexpected MCP method: {other}"),
                };
                router_srv
                    .deliver_response(
                        &req_id,
                        &turn_id,
                        JsonRpcResponse {
                            jsonrpc: JsonRpcVersion,
                            id: payload.id,
                            result: Some(result),
                            error: None,
                        },
                    )
                    .await;
            }
        }
    });

    std::fs::write(
        dir.path().join("config.toml"),
        format!("local_endpoints = [{endpoint:?}]\n"),
    )
    .unwrap();
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        mcp_router.clone(),
    );

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_local".into(),
        harness: "local".into(),
        cwd_key: "novel/thr_local".into(),
        agent_prompt: "You are an editor.".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_local".into(),
        turn_id: "turn_l1".into(),
        prompt: "Edit chapter 1".into(),
        prior_conversation: Some("Earlier context".into()),
        model: Some("qwen3:32b".into()),
        effort: None,
    })
    .await
    .unwrap();

    // Wait for Turn 1 to finish and enter IdleWarm.
    let mut completed = false;
    for _ in 0..100 {
        if mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm {
            completed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(completed, "Turn 1 should complete and enter IdleWarm");
    assert_eq!(
        spawner.count.load(Ordering::SeqCst),
        0,
        "local harness must never spawn a holder process"
    );

    let events1: Vec<RunnerRuntimeEvent> = outbox
        .lock()
        .await
        .replay_after("turn_l1", 0)
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect();
    assert!(events1.iter().any(|e| matches!(
        e,
        RunnerRuntimeEvent::Stream {
            event: RunnerStreamEvent::ReasoningDelta { text, .. }
        } if text.contains("Let me check")
    )));
    assert!(events1.iter().any(|e| matches!(
        e,
        RunnerRuntimeEvent::Stream {
            event: RunnerStreamEvent::TextDelta { text, .. }
        } if text.contains("Done editing.")
    )));
    assert!(events1.iter().any(|e| matches!(
        e,
        RunnerRuntimeEvent::ToolStart { name, .. } if name == "read_draft"
    )));
    assert!(events1.iter().any(|e| matches!(
        e,
        RunnerRuntimeEvent::ToolEnd { name, is_error: false, .. } if name == "read_draft"
    )));
    assert!(events1.iter().any(|e| matches!(
        e,
        RunnerRuntimeEvent::ResponseCompleted { response }
            if response.provider == "local"
                && response.model == "qwen3:32b"
                && response.usage.input_tokens == 50
                && response.usage.output_tokens == 13
    )));
    assert!(events1.iter().any(|e| matches!(
        e,
        RunnerRuntimeEvent::TurnCompleted {
            runner_kind,
            external_session_ref: Some(ext),
            ..
        } if runner_kind == "local"
            && ext.harness == "local"
            && ext
                .installation_id
                .as_deref()
                .is_some_and(|id| id.starts_with("inst_local_"))
    )));
    assert!(matches!(
        events1.last(),
        Some(RunnerRuntimeEvent::RunEnded {
            status: RunEndedStatus::Ok,
            ..
        })
    ));

    // Turn 2 (warm): reuses in-memory conversation history.
    mgr.prompt(PromptSpec {
        thread_id: "thr_local".into(),
        turn_id: "turn_l2".into(),
        prompt: "Follow up".into(),
        prior_conversation: None,
        model: Some("qwen3:32b".into()),
        effort: None,
    })
    .await
    .unwrap();

    let mut completed2 = false;
    for _ in 0..100 {
        if mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm {
            completed2 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(completed2, "Turn 2 should complete and enter IdleWarm");

    server.await.unwrap();
    mcp_responder.abort();
}

#[tokio::test]
async fn local_harness_cancel_aborts_in_flight_sse_stream_and_runs_queued_prompt() {
    use meridian_flow::protocol::{JsonRpcResponse, JsonRpcVersion, RunnerClientFrame};
    use serde_json::json;
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}/v1");

    let (stream_started_tx, stream_started_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        // Request 1: send headers + 1 SSE delta, then stall until client aborts.
        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = read_http_request(&mut sock).await;
        let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
        let chunk_data = "data: {\"choices\":[{\"delta\":{\"content\":\"Streaming...\"}}]}\n\n";
        let chunk = format!("{:x}\r\n{}\r\n", chunk_data.len(), chunk_data);
        sock.write_all(header.as_bytes()).await.unwrap();
        sock.write_all(chunk.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let _ = stream_started_tx.send(());

        // Hold sock open until request 2 arrives (or timeout).
        let (mut sock2, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .expect("queued prompt should hit server after cancel")
            .unwrap();
        drop(sock);
        let _ = read_http_request(&mut sock2).await;
        let sse2 =
            "data: {\"choices\":[{\"delta\":{\"content\":\"After cancel.\"}}]}\n\ndata: [DONE]\n\n";
        let resp2 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse2.len(),
            sse2
        );
        sock2.write_all(resp2.as_bytes()).await.unwrap();
    });

    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mcp_router = McpRouter::new();
    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
    mcp_router.attach_ws(ws_tx).await;
    let router_srv = mcp_router.clone();
    let mcp_responder = tokio::spawn(async move {
        while let Some(frame) = ws_rx.recv().await {
            if let RunnerClientFrame::McpRequest {
                req_id,
                turn_id,
                payload,
                ..
            } = frame
            {
                router_srv
                    .deliver_response(
                        &req_id,
                        &turn_id,
                        JsonRpcResponse {
                            jsonrpc: JsonRpcVersion,
                            id: payload.id,
                            result: Some(json!({ "tools": [] })),
                            error: None,
                        },
                    )
                    .await;
            }
        }
    });

    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        MockSpawner::new(),
        Arc::clone(&outbox),
        mcp_router.clone(),
    );
    mgr.update_local_model_endpoints(BTreeMap::from([("qwen3:32b".into(), endpoint)]))
        .await;

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_local_cancel".into(),
        harness: "local".into(),
        cwd_key: "novel/thr_local_cancel".into(),
        agent_prompt: "prompt".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_local_cancel".into(),
        turn_id: "turn_c1".into(),
        prompt: "hang please".into(),
        prior_conversation: None,
        model: Some("qwen3:32b".into()),
        effort: None,
    })
    .await
    .unwrap();

    // Wait until the SSE stream is actively open and stalled.
    stream_started_rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Cancel in-flight SSE stream and immediately send a follow-up prompt.
    mgr.cancel("thr_local_cancel", "turn_c1").await.unwrap();
    mgr.prompt(PromptSpec {
        thread_id: "thr_local_cancel".into(),
        turn_id: "turn_c2".into(),
        prompt: "next turn".into(),
        prior_conversation: None,
        model: Some("qwen3:32b".into()),
        effort: None,
    })
    .await
    .unwrap();

    // Verify turn_c2 completes quickly and settles to IdleWarm!
    let mut settled = false;
    for _ in 0..100 {
        let events = outbox
            .lock()
            .await
            .replay_after("turn_c2", 0)
            .unwrap_or_default();
        if events.iter().any(|e| {
            matches!(
                e.event,
                RunnerRuntimeEvent::RunEnded {
                    status: RunEndedStatus::Ok,
                    ..
                }
            )
        }) && mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm
        {
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        settled,
        "queued turn_c2 must complete cleanly after cancelling in-flight SSE stream"
    );

    server.await.unwrap();
    mcp_responder.abort();
}

#[tokio::test]
async fn local_harness_cancel_does_not_leave_orphaned_user_message_before_next_turn() {
    use meridian_flow::protocol::{JsonRpcResponse, JsonRpcVersion, RunnerClientFrame};
    use serde_json::{Value, json};
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}/v1");

    let (turn2_started_tx, turn2_started_rx) = tokio::sync::oneshot::channel();
    let turn3_body = Arc::new(Mutex::new(String::new()));
    let turn3_body_srv = Arc::clone(&turn3_body);

    let server = tokio::spawn(async move {
        // Turn 1: completes normally.
        let (mut sock1, _) = listener.accept().await.unwrap();
        let _ = read_http_request(&mut sock1).await;
        let sse1 =
            "data: {\"choices\":[{\"delta\":{\"content\":\"reply 1\"}}]}\n\ndata: [DONE]\n\n";
        let resp1 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse1.len(),
            sse1
        );
        sock1.write_all(resp1.as_bytes()).await.unwrap();

        // Turn 2: stalls after one chunk until cancelled.
        let (mut sock2, _) = listener.accept().await.unwrap();
        let _ = read_http_request(&mut sock2).await;
        let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
        let chunk_data = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
        let chunk = format!("{:x}\r\n{}\r\n", chunk_data.len(), chunk_data);
        sock2.write_all(header.as_bytes()).await.unwrap();
        sock2.write_all(chunk.as_bytes()).await.unwrap();
        sock2.flush().await.unwrap();
        let _ = turn2_started_tx.send(());

        // Turn 3: capture request payload to verify no orphaned user message from Turn 2.
        let (mut sock3, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .expect("turn 3 should hit server")
            .unwrap();
        drop(sock2);
        let (_, body3) = read_http_request(&mut sock3).await;
        *turn3_body_srv.lock().await = body3;
        let sse3 =
            "data: {\"choices\":[{\"delta\":{\"content\":\"reply 3\"}}]}\n\ndata: [DONE]\n\n";
        let resp3 = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            sse3.len(),
            sse3
        );
        sock3.write_all(resp3.as_bytes()).await.unwrap();
    });

    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mcp_router = McpRouter::new();
    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
    mcp_router.attach_ws(ws_tx).await;
    let router_srv = mcp_router.clone();
    let mcp_responder = tokio::spawn(async move {
        while let Some(frame) = ws_rx.recv().await {
            if let RunnerClientFrame::McpRequest {
                req_id,
                turn_id,
                payload,
                ..
            } = frame
            {
                router_srv
                    .deliver_response(
                        &req_id,
                        &turn_id,
                        JsonRpcResponse {
                            jsonrpc: JsonRpcVersion,
                            id: payload.id,
                            result: Some(json!({ "tools": [] })),
                            error: None,
                        },
                    )
                    .await;
            }
        }
    });

    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        MockSpawner::new(),
        Arc::clone(&outbox),
        mcp_router,
    );
    mgr.update_local_model_endpoints(BTreeMap::from([("qwen3:32b".into(), endpoint)]))
        .await;

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_local_hist".into(),
        harness: "local".into(),
        cwd_key: "novel/thr_local_hist".into(),
        agent_prompt: "system prompt".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    // Turn 1 completes.
    mgr.prompt(PromptSpec {
        thread_id: "thr_local_hist".into(),
        turn_id: "h1".into(),
        prompt: "turn 1".into(),
        prior_conversation: None,
        model: Some("qwen3:32b".into()),
        effort: None,
    })
    .await
    .unwrap();
    for _ in 0..100 {
        if mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleWarm
    );

    // Turn 2 starts and is cancelled mid-stream.
    mgr.prompt(PromptSpec {
        thread_id: "thr_local_hist".into(),
        turn_id: "h2".into(),
        prompt: "cancelled turn".into(),
        prior_conversation: None,
        model: Some("qwen3:32b".into()),
        effort: None,
    })
    .await
    .unwrap();
    turn2_started_rx.await.unwrap();
    mgr.cancel("thr_local_hist", "h2").await.unwrap();

    // Turn 3 runs after cancel.
    mgr.prompt(PromptSpec {
        thread_id: "thr_local_hist".into(),
        turn_id: "h3".into(),
        prompt: "turn 3".into(),
        prior_conversation: None,
        model: Some("qwen3:32b".into()),
        effort: None,
    })
    .await
    .unwrap();
    for _ in 0..100 {
        let events = outbox
            .lock()
            .await
            .replay_after("h3", 0)
            .unwrap_or_default();
        if events.iter().any(|e| {
            matches!(
                e.event,
                RunnerRuntimeEvent::RunEnded {
                    status: RunEndedStatus::Ok,
                    ..
                }
            )
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    server.await.unwrap();
    mcp_responder.abort();

    let req3: Value = serde_json::from_str(&turn3_body.lock().await).unwrap();
    let msgs = req3["messages"].as_array().unwrap();
    let summary: Vec<(&str, Option<&str>)> = msgs
        .iter()
        .map(|m| {
            (
                m["role"].as_str().unwrap(),
                m.get("content").and_then(Value::as_str),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("system", Some("system prompt")),
            ("user", Some("turn 1")),
            ("assistant", Some("reply 1")),
            ("user", Some("turn 3")),
        ],
        "cancelled turn 2 must not leave an orphaned user message in local_messages"
    );
}

#[tokio::test]
async fn codex_session_streams_handles_elicitation_cancels_and_stamps_installation_id() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_codex".into(),
        harness: "codex".into(),
        cwd_key: "novel/thr_codex".into(),
        agent_prompt: "Write crisply.".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_codex".into(),
        turn_id: "c1".into(),
        prompt: "Hello Codex".into(),
        prior_conversation: None,
        model: Some("gpt-6-luna".into()),
        effort: Some("low".into()),
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
    assert_eq!(
        spawner.spawned.lock().unwrap()[0].harness,
        HarnessKind::Codex
    );

    let send_stdout = |idx: usize, val: serde_json::Value| {
        let procs = spawner.spawned.lock().unwrap();
        procs[idx]
            .log_tx
            .send(Ok(LogRecord::Stdout(val.to_string())))
            .unwrap();
    };
    let written_json = |idx: usize| -> Vec<serde_json::Value> {
        let procs = spawner.spawned.lock().unwrap();
        let cmds = procs[idx].commands.lock().unwrap();
        cmds.iter()
            .filter_map(|c| match c {
                HolderAction::WriteLine(s) => serde_json::from_str(s).ok(),
                _ => None,
            })
            .collect()
    };

    // 1. initialize response (omitting jsonrpc) -> initialized + config/read -> thread/start
    send_stdout(0, serde_json::json!({ "id": 1, "result": {} }));
    send_stdout(
        0,
        serde_json::json!({ "id": 2, "result": { "config": {} } }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    let cmds = written_json(0);
    assert!(cmds.iter().any(|m| m["method"] == "initialized"));
    assert!(cmds.iter().any(|m| m["method"] == "thread/start"));

    // 2. thread/start response -> dispatches turn/start (id: 4)
    send_stdout(
        0,
        serde_json::json!({ "id": 3, "result": { "thread": { "id": "codex-thr-1" } } }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        written_json(0)
            .iter()
            .any(|m| { m["method"] == "turn/start" && m["params"]["threadId"] == "codex-thr-1" })
    );

    // 3. turn/start response + elicitation (flow allowed) + fileChange (declined) + delta + completed
    send_stdout(
        0,
        serde_json::json!({ "id": 4, "result": { "turn": { "id": "codex-turn-1" } } }),
    );
    send_stdout(
        0,
        serde_json::json!({
            "method": "mcpServer/elicitation/request",
            "id": 0,
            "params": { "serverName": "flow" }
        }),
    );
    send_stdout(
        0,
        serde_json::json!({
            "method": "item/fileChange/requestApproval",
            "id": 1,
            "params": { "threadId": "codex-thr-1" }
        }),
    );
    send_stdout(
        0,
        serde_json::json!({
            "method": "item/agentMessage/delta",
            "params": { "itemId": "msg-1", "delta": "Hello from Codex" }
        }),
    );
    send_stdout(
        0,
        serde_json::json!({
            "method": "turn/completed",
            "params": {
                "threadId": "codex-thr-1",
                "turn": { "id": "codex-turn-1", "status": "completed" }
            }
        }),
    );
    tokio::time::sleep(Duration::from_millis(40)).await;

    let cmds = written_json(0);
    assert!(cmds.iter().any(|m| {
        m.get("method").is_none() && m["id"] == 0 && m["result"]["action"] == "accept"
    }));
    assert!(cmds.iter().any(|m| {
        m.get("method").is_none() && m["id"] == 1 && m["result"]["decision"] == "decline"
    }));

    let entries = outbox.lock().await.replay_after("c1", 0).unwrap();
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::Stream {
            event: RunnerStreamEvent::TextDelta { text, .. }
        } if text == "Hello from Codex"
    )));
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::TurnCompleted {
            runner_kind,
            external_session_ref: Some(r),
            ..
        } if runner_kind == "codex"
            && r.harness == "codex"
            && r.session_id == "codex-thr-1"
            && r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_codex_"))
    )));

    // 4. Turn 2 reuses warm process and cancels cleanly via turn/interrupt.
    mgr.prompt(PromptSpec {
        thread_id: "thr_codex".into(),
        turn_id: "c2".into(),
        prompt: "Count to 500".into(),
        prior_conversation: None,
        model: Some("gpt-6-luna".into()),
        effort: Some("low".into()),
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
    send_stdout(
        0,
        serde_json::json!({ "id": 5, "result": { "turn": { "id": "codex-turn-2" } } }),
    );
    tokio::time::sleep(Duration::from_millis(20)).await;

    mgr.cancel("thr_codex", "c2").await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(written_json(0).iter().any(|m| {
        m["method"] == "turn/interrupt"
            && m["params"]["threadId"] == "codex-thr-1"
            && m["params"]["turnId"] == "codex-turn-2"
    }));
    send_stdout(
        0,
        serde_json::json!({
            "method": "turn/completed",
            "params": {
                "threadId": "codex-thr-1",
                "turn": { "id": "codex-turn-2", "status": "interrupted" }
            }
        }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleWarm
    );
}

#[tokio::test]
async fn opencode_session_reuses_acp_machine_streams_cancels_and_stamps_installation_id() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_oc".into(),
        harness: "opencode".into(),
        cwd_key: "novel/thr_oc".into(),
        agent_prompt: "Write crisply.".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_oc".into(),
        turn_id: "oc1".into(),
        prompt: "Hello OpenCode".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
    assert_eq!(
        spawner.spawned.lock().unwrap()[0].harness,
        HarnessKind::OpenCode
    );

    let send_stdout = |idx: usize, val: serde_json::Value| {
        let procs = spawner.spawned.lock().unwrap();
        procs[idx]
            .log_tx
            .send(Ok(LogRecord::Stdout(val.to_string())))
            .unwrap();
    };
    let written_json = |idx: usize| -> Vec<serde_json::Value> {
        let procs = spawner.spawned.lock().unwrap();
        let cmds = procs[idx].commands.lock().unwrap();
        cmds.iter()
            .filter_map(|c| match c {
                HolderAction::WriteLine(s) => serde_json::from_str(s).ok(),
                _ => None,
            })
            .collect()
    };

    // 1. ACP initialize -> initialized + session/new with inline flow MCP server.
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": { "loadSession": true }
            }
        }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    let cmds = written_json(0);
    let session_new = cmds
        .iter()
        .find(|m| m["method"] == "session/new")
        .expect("session/new sent");
    assert_eq!(session_new["params"]["mcpServers"][0]["name"], "flow");

    // 2. session/new -> dispatches session/prompt (id: 3).
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": { "sessionId": "ses_opencode_1" }
        }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;

    // 3. Stream text + end turn.
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "ses_opencode_1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Hello from OpenCode" }
                }
            }
        }),
    );
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "result": { "stopReason": "end_turn" }
        }),
    );
    tokio::time::sleep(Duration::from_millis(40)).await;

    let entries = outbox.lock().await.replay_after("oc1", 0).unwrap();
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::Stream {
            event: RunnerStreamEvent::TextDelta { text, .. }
        } if text == "Hello from OpenCode"
    )));
    assert!(entries.iter().any(|e| matches!(
        &e.event,
        RunnerRuntimeEvent::TurnCompleted {
            runner_kind,
            external_session_ref: Some(r),
            ..
        } if runner_kind == "opencode"
            && r.harness == "opencode"
            && r.session_id == "ses_opencode_1"
            && r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_opencode_"))
    )));

    // 4. Turn 2 reuses warm process and cancels cleanly via session/cancel.
    mgr.prompt(PromptSpec {
        thread_id: "thr_oc".into(),
        turn_id: "oc2".into(),
        prompt: "Long list".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

    mgr.cancel("thr_oc", "oc2").await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(written_json(0).iter().any(|m| {
        m["method"] == "session/cancel" && m["params"]["sessionId"] == "ses_opencode_1"
    }));
    send_stdout(
        0,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "result": { "stopReason": "cancelled" }
        }),
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleWarm
    );
}

#[tokio::test]
async fn open_session_evicts_idle_warm_when_agent_prompt_changes() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(TurnOutbox::open(dir.path()).unwrap()));
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        outbox,
        McpRouter::new(),
    );

    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_prompt".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_prompt".into(),
        agent_prompt: "Persona v1".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();

    mgr.prompt(PromptSpec {
        thread_id: "thr_prompt".into(),
        turn_id: "t1".into(),
        prompt: "hi".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();

    // Complete Turn 1 so the session enters IdleWarm (binds session_id to "sess_claude_1").
    let log_tx = spawner.spawned.lock().unwrap()[0].log_tx.clone();
    log_tx.send(Ok(claude_result_line(false))).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(mgr.warm_sessions().await.len(), 1);
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleWarm
    );

    // Re-opening with the SAME prompt must NOT evict IdleWarm.
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_prompt".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_prompt".into(),
        agent_prompt: "Persona v1".into(),
        resume_session_id: Some("sess_claude_1".into()),
    })
    .await
    .unwrap();
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleWarm
    );

    // Re-opening with a CHANGED prompt MUST evict IdleWarm -> IdleCold.
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_prompt".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_prompt".into(),
        agent_prompt: "Persona v2".into(),
        resume_session_id: Some("sess_claude_1".into()),
    })
    .await
    .unwrap();
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::IdleCold
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("sessions/thr_prompt/system-prompt.md")).unwrap(),
        "Persona v2"
    );
}

fn open(thread: &str, harness: &str, prompt: &str, resume: Option<&str>) -> OpenSessionSpec {
    OpenSessionSpec {
        thread_id: thread.into(),
        harness: harness.into(),
        cwd_key: format!("novel/{thread}"),
        agent_prompt: prompt.into(),
        resume_session_id: resume.map(Into::into),
    }
}

fn turn(thread: &str, turn_id: &str) -> PromptSpec {
    PromptSpec {
        thread_id: thread.into(),
        turn_id: turn_id.into(),
        prompt: format!("prompt {turn_id}"),
        prior_conversation: None,
        model: None,
        effort: None,
    }
}

fn mock_manager(dir: &Path, spawner: Arc<MockSpawner>) -> Arc<SessionManager> {
    SessionManager::new(
        test_config(dir, DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        spawner,
        Arc::new(Mutex::new(TurnOutbox::open(dir.join("outbox")).unwrap())),
        McpRouter::new(),
    )
}

#[tokio::test]
async fn prompt_queued_after_stop_never_runs_on_a_process_with_the_old_agent_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let mgr = mock_manager(dir.path(), spawner.clone());

    mgr.open_session(open("thr", "claude", "v1", None))
        .await
        .unwrap();
    mgr.prompt(turn("thr", "t1")).await.unwrap();
    mgr.cancel("thr", "t1").await.unwrap();
    mgr.open_session(open("thr", "claude", "v2", Some("sess_claude_1")))
        .await
        .unwrap();
    mgr.prompt(turn("thr", "t2")).await.unwrap();

    let log_tx = spawner.spawned.lock().unwrap()[0].log_tx.clone();
    log_tx.send(Ok(claude_result_line(false))).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let procs = spawner.spawned.lock().unwrap();
    assert_eq!(procs.len(), 2);
    assert!(
        procs[0]
            .commands
            .lock()
            .unwrap()
            .contains(&HolderAction::Control(Control::CloseStdin))
    );
    assert_eq!(
        procs[1].resume_session_id.as_deref(),
        Some("sess_claude_1"),
        "Flow omitted the history because it asked to resume"
    );
}

#[tokio::test]
async fn prompt_queued_after_stop_survives_the_cli_exiting() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let mgr = mock_manager(dir.path(), spawner.clone());

    mgr.open_session(open("thr", "acp", "v1", None))
        .await
        .unwrap();
    mgr.prompt(turn("thr", "t1")).await.unwrap();
    let log_tx = spawner.spawned.lock().unwrap()[0].log_tx.clone();
    for reply in [
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "s1"}}),
    ] {
        log_tx
            .send(Ok(LogRecord::Stdout(reply.to_string())))
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    mgr.cancel("thr", "t1").await.unwrap();
    mgr.prompt(turn("thr", "t2")).await.unwrap();
    log_tx
        .send(Ok(LogRecord::Exit(meridian_harness::Exit {
            code: Some(0),
            signal: None,
            incomplete_cleanup: false,
        })))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
    let active = mgr.active_turns().await;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].turn_id, "t2");
    assert_eq!(
        mgr.warm_sessions().await[0].state,
        WarmSessionState::Working
    );
}

#[tokio::test]
async fn warm_sessions_populates_installation_id_for_each_harness() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = mock_manager(dir.path(), MockSpawner::new());

    mgr.open_session(open("thr_claude", "claude", "p1", None))
        .await
        .unwrap();
    mgr.open_session(open("thr_codex", "codex", "p2", None))
        .await
        .unwrap();

    let warm = mgr.warm_sessions().await;
    assert_eq!(warm.len(), 2);

    let claude = warm
        .iter()
        .find(|w| w.thread_id == "thr_claude")
        .expect("claude warm session");
    let claude_inst = claude
        .installation_id
        .as_deref()
        .expect("claude installation_id must be populated");
    assert!(claude_inst.starts_with("inst_claude_"), "got {claude_inst}");

    let codex = warm
        .iter()
        .find(|w| w.thread_id == "thr_codex")
        .expect("codex warm session");
    let codex_inst = codex
        .installation_id
        .as_deref()
        .expect("codex installation_id must be populated");
    assert!(codex_inst.starts_with("inst_codex_"), "got {codex_inst}");
    assert_ne!(claude_inst, codex_inst);

    let serialized = serde_json::to_value(claude).unwrap();
    assert_eq!(serialized["installationId"], claude_inst);
}

#[tokio::test]
async fn errored_turn_during_unwinding_closes_errored_process_and_spawns_fresh_for_queued_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let spawner = MockSpawner::new();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
        spawner.clone(),
        Arc::clone(&outbox),
        McpRouter::new(),
    );

    mgr.open_session(open("thr_err_unwind", "claude", "prompt", None))
        .await
        .unwrap();
    mgr.prompt(turn("thr_err_unwind", "t1")).await.unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

    // Cancel t1 -> Unwinding, then queue t2 while unwinding.
    mgr.cancel("thr_err_unwind", "t1").await.unwrap();
    mgr.prompt(turn("thr_err_unwind", "t2")).await.unwrap();
    assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

    // t1 settles with TurnOutcome::Error while the CLI process is still alive.
    {
        let procs = spawner.spawned.lock().unwrap();
        procs[0].log_tx.send(Ok(claude_result_line(true))).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Must close the errored process and spawn a fresh process for queued t2.
    assert_eq!(
        spawner.count.load(Ordering::SeqCst),
        2,
        "queued prompt must never inherit an errored CLI process"
    );
    {
        let procs = spawner.spawned.lock().unwrap();
        let old_cmds = procs[0].commands.lock().unwrap();
        assert!(
            old_cmds
                .iter()
                .any(|c| matches!(c, HolderAction::Control(Control::CloseStdin))),
            "errored process must receive CloseStdin, got {old_cmds:?}"
        );
    }

    // Complete t2 cleanly on the fresh process.
    {
        let procs = spawner.spawned.lock().unwrap();
        procs[1].log_tx.send(Ok(claude_result_line(false))).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let entries = outbox.lock().await.replay_after("t2", 0).unwrap();
    assert!(entries.iter().any(|e| matches!(
        e.event,
        RunnerRuntimeEvent::RunEnded {
            status: RunEndedStatus::Ok,
            ..
        }
    )));
}

#[tokio::test]
async fn holder_launch_failure_ends_the_turn_with_its_cause_and_leaves_no_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let outbox = Arc::new(Mutex::new(
        TurnOutbox::open(dir.path().join("outbox")).unwrap(),
    ));
    let mgr = SessionManager::new(
        test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
        Arc::new(HolderProcessSpawner {
            home: dir.path().to_path_buf(),
            holder_bin: dir.path().join("nonexistent-meridian-hold"),
        }),
        Arc::clone(&outbox),
        McpRouter::new(),
    );
    mgr.open_session(OpenSessionSpec {
        thread_id: "thr_fail".into(),
        harness: "claude".into(),
        cwd_key: "novel/thr_fail".into(),
        agent_prompt: "p".into(),
        resume_session_id: None,
    })
    .await
    .unwrap();
    mgr.prompt(PromptSpec {
        thread_id: "thr_fail".into(),
        turn_id: "t1".into(),
        prompt: "hi".into(),
        prior_conversation: None,
        model: None,
        effort: None,
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let entries = outbox.lock().await.replay_after("t1", 0).unwrap();
    let Some(RunnerRuntimeEvent::RunEnded {
        status: RunEndedStatus::Error,
        error: Some(error),
        ..
    }) = entries.last().map(|e| &e.event)
    else {
        panic!("turn must end with an error: {entries:?}");
    };
    assert_eq!(error.code, "launch_failed");
    assert!(
        error.message.contains("nonexistent-meridian-hold"),
        "the user must see why the launch failed: {error:?}"
    );
    assert_eq!(
        std::fs::read_dir(dir.path().join("runs")).unwrap().count(),
        0,
        "runs/ must be cleaned up"
    );
}
