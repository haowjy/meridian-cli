//! Outbound WSS client for `/api/runner/ws` v1.
//!
//! Connects with `Authorization: Bearer <token>` and `?machineId=<machineId>`,
//! sends `register`, processes `hello.ack` (outbox replay + `terminalTurnIds` cleanup),
//! runs heartbeats, and handles downstream session/MCP/ack frames. A `4401` close is
//! reported as `Revoked` (the daemon refreshes its token once before giving up); `4409`
//! and transient drops reconnect with jittered exponential backoff (1 s -> 30 s).

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};
use url::Url;
use uuid::Uuid;

use crate::{
    mcp_proxy::McpRouter,
    outbox::TurnOutbox,
    protocol::{
        InstallationInfo, ProtocolV1, RUNNER_WS_MACHINE_ID_PARAM, RUNNER_WS_PATH,
        RunnerClientFrame, RunnerServerFrame,
    },
    session::{OpenSessionSpec, PromptSpec, SessionManager},
};

pub const CLOSE_CODE_REVOKED: u16 = 4401;
pub const CLOSE_CODE_REPLACED: u16 = 4409;

#[derive(Debug, Clone)]
pub struct WsClientConfig {
    pub server_url: String,
    pub machine_id: String,
    pub machine_name: String,
    pub runner_version: String,
    pub os: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsSessionOutcome {
    Revoked,
    Disconnected,
    Shutdown,
}

pub fn build_ws_url(server_url: &str, machine_id: &str) -> Result<String> {
    let mut url =
        Url::parse(server_url).with_context(|| format!("invalid server URL: {server_url}"))?;
    match url.scheme() {
        "http" => url
            .set_scheme("ws")
            .map_err(|_| anyhow::anyhow!("failed setting ws scheme"))?,
        "https" => url
            .set_scheme("wss")
            .map_err(|_| anyhow::anyhow!("failed setting wss scheme"))?,
        "ws" | "wss" => {}
        other => anyhow::bail!("unsupported server URL scheme: {other}"),
    }
    url.set_path(RUNNER_WS_PATH);
    url.query_pairs_mut()
        .clear()
        .append_pair(RUNNER_WS_MACHINE_ID_PARAM, machine_id);
    Ok(url.into())
}

/// Computes jittered exponential backoff between 1 s and 30 s.
pub fn backoff_delay(attempt: u32) -> Duration {
    let base_ms: u64 = 1_000u64.saturating_mul(1u64 << attempt.min(5)).min(30_000);
    // Deterministic-free jitter in [0, 25%] using Uuid::new_v4 bytes.
    let jitter_byte = Uuid::new_v4().as_bytes()[0] as u64;
    let jitter_ms = (base_ms / 4) * jitter_byte / 255;
    Duration::from_millis((base_ms + jitter_ms).min(30_000))
}

async fn send_register<S>(
    sink: &mut S,
    cfg: &WsClientConfig,
    base_installations: &[InstallationInfo],
    sessions: &SessionManager,
) -> Result<()>
where
    S: SinkExt<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    let mut installations = base_installations.to_vec();
    let warm_by_harness = sessions.warm_sessions_by_harness().await;
    for inst in &mut installations {
        inst.warm_sessions = warm_by_harness
            .get(&inst.harness)
            .cloned()
            .unwrap_or_default();
    }
    let active_turns = sessions.active_turns().await;
    let register = RunnerClientFrame::Register {
        v: ProtocolV1,
        machine_id: cfg.machine_id.clone(),
        machine_name: cfg.machine_name.clone(),
        runner_version: cfg.runner_version.clone(),
        os: cfg.os.clone(),
        installations,
        active_turns,
    };
    sink.send(Message::Text(serde_json::to_string(&register)?.into()))
        .await
        .map_err(|err| anyhow::anyhow!("failed sending register frame: {err}"))
}

/// Runs a single WebSocket connection lifecycle until revoked, disconnected, or shutdown.
#[allow(clippy::too_many_arguments)]
pub async fn run_once(
    cfg: &WsClientConfig,
    token: &str,
    sessions: Arc<SessionManager>,
    outbox: Arc<Mutex<TurnOutbox>>,
    mcp_router: McpRouter,
    mut installations_rx: tokio::sync::watch::Receiver<Vec<InstallationInfo>>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<WsSessionOutcome> {
    let ws_url = build_ws_url(&cfg.server_url, &cfg.machine_id)?;
    let mut request = ws_url.into_client_request()?;
    request.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {token}"))
            .context("invalid Authorization header")?,
    );

    let (ws_stream, _) = connect_async(request)
        .await
        .context("connecting to runner websocket")?;
    let (mut sink, mut stream) = ws_stream.split();

    let (tx, mut rx) = mpsc::unbounded_channel::<RunnerClientFrame>();
    // Turn events stay on disk until `hello.ack` tells us where Flow's cursors are; see
    // `TurnOutbox::attach`.
    mcp_router.attach_ws(tx.clone()).await;

    // 1. Send `register` as the first frame.
    let initial_installations = installations_rx.borrow_and_update().clone();
    send_register(&mut sink, cfg, &initial_installations, &sessions).await?;

    let mut initial_hello_acked = false;
    let mut installations_watch_open = true;
    let mut heartbeat_ms: u64 = 15_000;
    let mut heartbeat_tick = tokio::time::interval(Duration::from_millis(heartbeat_ms));
    heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat_tick.tick().await; // consume immediate first tick

    let outcome = loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    let _ = sink.send(Message::Close(None)).await;
                    break WsSessionOutcome::Shutdown;
                }
            }
            res = installations_rx.changed(), if initial_hello_acked && installations_watch_open => {
                match res {
                    Ok(()) => {
                        let latest = installations_rx.borrow_and_update().clone();
                        if send_register(&mut sink, cfg, &latest, &sessions).await.is_err() {
                            break WsSessionOutcome::Disconnected;
                        }
                    }
                    Err(_) => {
                        installations_watch_open = false;
                    }
                }
            }
            Some(frame) = rx.recv() => {
                let text = serde_json::to_string(&frame)?;
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break WsSessionOutcome::Disconnected;
                }
            }
            _ = heartbeat_tick.tick() => {
                let hb = RunnerClientFrame::Heartbeat {
                    v: ProtocolV1,
                    active_turns: sessions.active_turns().await,
                    warm_sessions: sessions.warm_sessions().await,
                };
                if sink.send(Message::Text(serde_json::to_string(&hb)?.into())).await.is_err() {
                    break WsSessionOutcome::Disconnected;
                }
            }
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let parsed: RunnerServerFrame = match serde_json::from_str(text.as_str()) {
                            Ok(f) => f,
                            Err(err) => {
                                eprintln!("meridian-flow: ignoring malformed server frame: {err}");
                                continue;
                            }
                        };
                        match parsed {
                            RunnerServerFrame::HelloAck {
                                heartbeat_ms: server_hb,
                                active_turn_cursors,
                                terminal_turn_ids,
                                ..
                            } => {
                                if server_hb > 0 && server_hb != heartbeat_ms {
                                    heartbeat_ms = server_hb;
                                    heartbeat_tick = tokio::time::interval(Duration::from_millis(heartbeat_ms));
                                    heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                                    heartbeat_tick.tick().await;
                                }
                                if !initial_hello_acked {
                                    initial_hello_acked = true;
                                    let attached = outbox.lock().await.attach(
                                        tx.clone(),
                                        &active_turn_cursors,
                                        &terminal_turn_ids,
                                    );
                                    if let Err(err) = attached {
                                        eprintln!("meridian-flow: outbox replay failed: {err:#}");
                                        break WsSessionOutcome::Disconnected;
                                    }
                                    sessions.abandon_turns(&terminal_turn_ids).await;
                                }
                            }
                            RunnerServerFrame::SessionOpen {
                                req_id,
                                thread_id,
                                harness,
                                cwd_key,
                                agent_prompt,
                                resume_session_id,
                                ..
                            } => {
                                let res = sessions
                                    .open_session(OpenSessionSpec {
                                        thread_id,
                                        harness,
                                        cwd_key,
                                        agent_prompt,
                                        resume_session_id,
                                    })
                                    .await;
                                let ack = match res {
                                    Ok(()) => RunnerClientFrame::ack_ok(req_id),
                                    Err(err) => RunnerClientFrame::ack_err(req_id, "open_failed", err.to_string()),
                                };
                                let _ = tx.send(ack);
                            }
                            RunnerServerFrame::SessionPrompt {
                                req_id,
                                thread_id,
                                turn_id,
                                prompt,
                                prior_conversation,
                                model,
                                effort,
                                ..
                            } => {
                                let res = sessions
                                    .prompt(PromptSpec {
                                        thread_id,
                                        turn_id,
                                        prompt,
                                        prior_conversation,
                                        model,
                                        effort,
                                    })
                                    .await;
                                let ack = match res {
                                    Ok(()) => RunnerClientFrame::ack_ok(req_id),
                                    Err(err) => RunnerClientFrame::ack_err(req_id, "prompt_failed", err.to_string()),
                                };
                                let _ = tx.send(ack);
                            }
                            RunnerServerFrame::SessionCancel {
                                req_id,
                                thread_id,
                                turn_id,
                                ..
                            } => {
                                let res = sessions.cancel(&thread_id, &turn_id).await;
                                let ack = match res {
                                    Ok(()) => RunnerClientFrame::ack_ok(req_id),
                                    Err(err) => RunnerClientFrame::ack_err(req_id, "cancel_failed", err.to_string()),
                                };
                                let _ = tx.send(ack);
                            }
                            RunnerServerFrame::McpResponse {
                                req_id,
                                turn_id,
                                payload,
                                ..
                            } => {
                                mcp_router.deliver_response(&req_id, &turn_id, payload).await;
                            }
                            RunnerServerFrame::SeqAck {
                                turn_id,
                                acked_seq,
                                ..
                            } => {
                                let mut ob = outbox.lock().await;
                                let _ = ob.ack(&turn_id, acked_seq);
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = sink.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame.as_ref().map(|c| u16::from(c.code));
                        if code == Some(CLOSE_CODE_REVOKED) {
                            eprintln!("meridian-flow: runner credentials revoked by server (4401); stopping.");
                            break WsSessionOutcome::Revoked;
                        }
                        if code == Some(CLOSE_CODE_REPLACED) {
                            eprintln!("meridian-flow: runner connection replaced (4409); will reconnect.");
                        }
                        break WsSessionOutcome::Disconnected;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => {
                        break WsSessionOutcome::Disconnected;
                    }
                }
            }
        }
    };

    outbox.lock().await.detach();
    mcp_router.detach_ws().await;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        mcp_proxy::{McpIpcRequest, default_ipc_endpoint, run_proxy_io, spawn_ipc_server},
        protocol::{
            InstallationCapabilities, JsonRpcId, JsonRpcResponse, JsonRpcVersion,
            RunnerRuntimeEvent, RunnerStreamEvent,
        },
        session::{
            DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_IDLE_CAP, DEFAULT_WARM_TTL, ProcessHandle,
            ProcessSpawner, SessionConfig, SpawnSpec,
        },
    };
    use meridian_harness::{HolderAction, LogRecord};
    use serde_json::json;
    use std::collections::BTreeMap;
    use tokio::net::TcpListener;

    struct ScriptedSpawner {
        log_txs: Arc<std::sync::Mutex<Vec<mpsc::UnboundedSender<LogRecord>>>>,
    }

    impl ProcessSpawner for ScriptedSpawner {
        fn spawn(
            &self,
            _spec: SpawnSpec,
            log_tx: mpsc::UnboundedSender<LogRecord>,
        ) -> Result<ProcessHandle> {
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HolderAction>();
            tokio::spawn(async move { while cmd_rx.recv().await.is_some() {} });
            self.log_txs.lock().unwrap().push(log_tx);
            Ok(ProcessHandle { cmd_tx })
        }
    }

    #[tokio::test]
    async fn end_to_end_mock_wss_register_prompt_stream_ack_mcp_and_reconnect_replay() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://{addr}");

        let ipc_endpoint = default_ipc_endpoint(dir.path());
        let mcp_router = McpRouter::new();
        let ipc_server = spawn_ipc_server(ipc_endpoint.clone(), mcp_router.clone())
            .await
            .unwrap();

        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let log_txs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let spawner = Arc::new(ScriptedSpawner {
            log_txs: Arc::clone(&log_txs),
        });
        let sessions = SessionManager::new(
            SessionConfig {
                home: dir.path().to_path_buf(),
                machine_id: "mach_e2e".into(),
                proxy_exe: std::path::PathBuf::from("meridian-flow"),
                daemon_ipc: ipc_endpoint.clone(),
                unwind_timeout: DEFAULT_UNWIND_TIMEOUT,
                warm_ttl: DEFAULT_WARM_TTL,
                warm_idle_cap: DEFAULT_WARM_IDLE_CAP,
                local_endpoints_override: None,
            },
            spawner,
            Arc::clone(&outbox),
            mcp_router.clone(),
        );

        let cfg = WsClientConfig {
            server_url: server_url.clone(),
            machine_id: "mach_e2e".into(),
            machine_name: "TestMac".into(),
            runner_version: "0.1.0".into(),
            os: "macos".into(),
        };
        let (_inst_tx, inst_rx) = tokio::sync::watch::channel(vec![InstallationInfo {
            machine_id: "mach_e2e".into(),
            installation_id: "inst_e2e".into(),
            harness: "claude".into(),
            binary_version: Some("2.1.353".into()),
            capabilities: InstallationCapabilities {
                streaming: Some(true),
                resume: Some(true),
                mcp: Some(true),
                ..Default::default()
            },
            verified_isolation: true,
            warm_sessions: vec![],
        }]);

        // Server task handling Connection #1 (full flow) and Connection #2 (reconnect replay).
        let log_txs_srv = Arc::clone(&log_txs);
        let ipc_for_proxy = ipc_endpoint.clone();
        let server_task = tokio::spawn(async move {
            // --- Connection 1 ---
            let (tcp, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_hdr_async(
                tcp,
                |req: &tokio_tungstenite::tungstenite::handshake::server::Request,
                 resp: tokio_tungstenite::tungstenite::handshake::server::Response| {
                    assert!(req.uri().to_string().contains("machineId=mach_e2e"));
                    assert_eq!(
                        req.headers().get("authorization").unwrap(),
                        "Bearer dev:user_1"
                    );
                    Ok(resp)
                },
            )
            .await
            .unwrap();
            let (mut s_tx, mut s_rx) = ws.split();

            // Expect register
            let reg_msg = s_rx.next().await.unwrap().unwrap();
            let reg: RunnerClientFrame = serde_json::from_str(reg_msg.to_text().unwrap()).unwrap();
            assert!(matches!(reg, RunnerClientFrame::Register { .. }));

            // Send hello.ack
            let hello = RunnerServerFrame::HelloAck {
                v: ProtocolV1,
                server_time: "2026-12-21T00:00:00Z".into(),
                heartbeat_ms: 15_000,
                active_turn_cursors: BTreeMap::new(),
                terminal_turn_ids: vec![],
            };
            s_tx.send(Message::Text(serde_json::to_string(&hello).unwrap().into()))
                .await
                .unwrap();

            // Send session.open
            let open = RunnerServerFrame::SessionOpen {
                v: ProtocolV1,
                req_id: "req_open".into(),
                thread_id: "thr_e2e".into(),
                space_slug: "novel".into(),
                harness: "claude".into(),
                cwd_key: "novel/thr_e2e".into(),
                agent_prompt: "Edit carefully.".into(),
                skills: vec![],
                resume_session_id: None,
            };
            s_tx.send(Message::Text(serde_json::to_string(&open).unwrap().into()))
                .await
                .unwrap();
            let ack1: RunnerClientFrame =
                serde_json::from_str(s_rx.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert!(
                matches!(ack1, RunnerClientFrame::Ack { req_id, ok: true, .. } if req_id == "req_open")
            );

            // Send session.prompt
            let prompt = RunnerServerFrame::SessionPrompt {
                v: ProtocolV1,
                req_id: "req_prompt".into(),
                thread_id: "thr_e2e".into(),
                turn_id: "turn_e2e".into(),
                execution_id: "exec_e2e".into(),
                prompt: "Hello!".into(),
                prior_conversation: None,
                model: Some("claude-sonnet-4-5".into()),
                effort: None,
            };
            s_tx.send(Message::Text(
                serde_json::to_string(&prompt).unwrap().into(),
            ))
            .await
            .unwrap();
            let ack2: RunnerClientFrame =
                serde_json::from_str(s_rx.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert!(
                matches!(ack2, RunnerClientFrame::Ack { req_id, ok: true, .. } if req_id == "req_prompt")
            );

            // Trigger an MCP call from mcp-proxy while turn is active!
            let proxy_task = tokio::spawn(async move {
                let input =
                    b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"tools/list\",\"params\":{}}\n";
                let mut out = Vec::new();
                run_proxy_io("thr_e2e", &ipc_for_proxy, &input[..], &mut out)
                    .await
                    .unwrap();
                let resp: JsonRpcResponse = serde_json::from_slice(&out).unwrap();
                assert_eq!(resp.id, Some(JsonRpcId::Number(42.into())));
                assert_eq!(resp.result, Some(json!({ "tools": ["read_draft"] })));
            });

            // Server receives mcp.request and replies mcp.response
            let mcp_frame: RunnerClientFrame =
                serde_json::from_str(s_rx.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            let mcp_req_id = match mcp_frame {
                RunnerClientFrame::McpRequest {
                    req_id,
                    thread_id,
                    turn_id,
                    call_id,
                    ..
                } => {
                    assert_eq!(thread_id, "thr_e2e");
                    assert_eq!(turn_id, "turn_e2e");
                    assert_eq!(call_id, "turn_e2e:1");
                    req_id
                }
                other => panic!("expected mcp.request, got {other:?}"),
            };
            let mcp_resp = RunnerServerFrame::McpResponse {
                v: ProtocolV1,
                req_id: mcp_req_id,
                thread_id: "thr_e2e".into(),
                turn_id: "turn_e2e".into(),
                payload: JsonRpcResponse {
                    jsonrpc: JsonRpcVersion,
                    id: Some(JsonRpcId::Number(42.into())),
                    result: Some(json!({ "tools": ["read_draft"] })),
                    error: None,
                },
            };
            s_tx.send(Message::Text(
                serde_json::to_string(&mcp_resp).unwrap().into(),
            ))
            .await
            .unwrap();
            proxy_task.await.unwrap();

            // Inject synthetic Claude streaming output + assistant text.
            {
                let txs = log_txs_srv.lock().unwrap();
                let tx0 = &txs[0];
                tx0.send(LogRecord::Stdout(
                    json!({
                        "type": "assistant",
                        "message": {
                            "content": [{ "type": "text", "text": "Part one." }],
                            "usage": { "input_tokens": 10, "output_tokens": 3 }
                        }
                    })
                    .to_string(),
                ))
                .unwrap();
            }

            // Wait for at least one event frame and ack seq 1 only, then drop WS!
            let mut got_seq1 = false;
            while let Some(Ok(msg)) = s_rx.next().await {
                if let Ok(RunnerClientFrame::Event { seq, .. }) =
                    serde_json::from_str::<RunnerClientFrame>(msg.to_text().unwrap_or(""))
                    && seq == 1
                {
                    got_seq1 = true;
                    let ack = RunnerServerFrame::SeqAck {
                        v: ProtocolV1,
                        turn_id: "turn_e2e".into(),
                        acked_seq: 1,
                    };
                    s_tx.send(Message::Text(serde_json::to_string(&ack).unwrap().into()))
                        .await
                        .unwrap();
                    break;
                }
            }
            assert!(got_seq1);
            // Allow seq.ack to be processed, then emit another event while disconnecting.
            tokio::time::sleep(Duration::from_millis(40)).await;
            let _ = s_tx.send(Message::Close(None)).await;
            drop(s_tx);
            drop(s_rx);

            // Emit turn result while disconnected so it buffers in outbox!
            {
                let txs = log_txs_srv.lock().unwrap();
                txs[0]
                    .send(LogRecord::Stdout(
                        json!({
                            "type": "result",
                            "subtype": "success",
                            "is_error": false,
                            "result": "Part one.",
                            "session_id": "sess_e2e"
                        })
                        .to_string(),
                    ))
                    .unwrap();
            }
            tokio::time::sleep(Duration::from_millis(40)).await;

            // --- Connection 2 (Reconnect Replay) ---
            let (tcp2, _) = listener.accept().await.unwrap();
            let ws2 = tokio_tungstenite::accept_async(tcp2).await.unwrap();
            let (mut s2_tx, mut s2_rx) = ws2.split();

            let reg2: RunnerClientFrame =
                serde_json::from_str(s2_rx.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            match &reg2 {
                RunnerClientFrame::Register { active_turns, .. } => assert!(
                    active_turns
                        .iter()
                        .any(|t| t.turn_id == "turn_e2e" && t.thread_id == "thr_e2e"),
                    "register must report the turn with unacked outbox entries: {active_turns:?}"
                ),
                other => panic!("expected register, got {other:?}"),
            }

            // Server reports ackedSeq = 1 for turn_e2e -> runner must replay seq > 1!
            let hello2 = RunnerServerFrame::HelloAck {
                v: ProtocolV1,
                server_time: "2026-12-21T00:00:05Z".into(),
                heartbeat_ms: 15_000,
                active_turn_cursors: BTreeMap::from([("turn_e2e".into(), 1)]),
                terminal_turn_ids: vec![],
            };
            s2_tx
                .send(Message::Text(
                    serde_json::to_string(&hello2).unwrap().into(),
                ))
                .await
                .unwrap();

            let mut replayed_seqs = Vec::new();
            let mut saw_run_ended = false;
            while let Some(Ok(msg)) = s2_rx.next().await {
                if let Ok(RunnerClientFrame::Event {
                    seq,
                    event,
                    thread_id,
                    ..
                }) = serde_json::from_str::<RunnerClientFrame>(msg.to_text().unwrap_or(""))
                {
                    assert_eq!(
                        thread_id, "thr_e2e",
                        "replayed frame must carry its threadId"
                    );
                    assert!(seq > 1, "must replay strictly after ackedSeq=1, got {seq}");
                    replayed_seqs.push(seq);
                    if matches!(*event, RunnerRuntimeEvent::RunEnded { .. }) {
                        saw_run_ended = true;
                        break;
                    }
                }
            }
            assert!(!replayed_seqs.is_empty());
            assert!(saw_run_ended);

            // Send 4401 Revoked to verify clean stop.
            let _ = s2_tx
                .send(Message::Close(Some(
                    tokio_tungstenite::tungstenite::protocol::CloseFrame {
                        code: tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Library(
                            CLOSE_CODE_REVOKED,
                        ),
                        reason: "Revoked".into(),
                    },
                )))
                .await;
        });

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let housekeeping = sessions.spawn_housekeeping(shutdown_rx.clone());

        // Run connection 1 -> disconnects cleanly.
        let o1 = run_once(
            &cfg,
            "dev:user_1",
            Arc::clone(&sessions),
            Arc::clone(&outbox),
            mcp_router.clone(),
            inst_rx.clone(),
            shutdown_rx.clone(),
        )
        .await
        .unwrap();
        assert_eq!(o1, WsSessionOutcome::Disconnected);

        // Run connection 2 -> replays outbox entries > 1, then receives 4401 Revoked.
        let o2 = run_once(
            &cfg,
            "dev:user_1",
            Arc::clone(&sessions),
            Arc::clone(&outbox),
            mcp_router.clone(),
            inst_rx,
            shutdown_rx,
        )
        .await
        .unwrap();
        assert_eq!(o2, WsSessionOutcome::Revoked);

        let _ = shutdown_tx.send(true);
        let _ = housekeeping.await;
        server_task.await.unwrap();
        ipc_server.abort();
        // Silence unused import warning for McpIpcRequest / RunnerStreamEvent if any.
        let _ = std::any::type_name::<(McpIpcRequest, RunnerStreamEvent)>();
    }

    #[tokio::test]
    async fn mid_connection_reregister_updates_models_without_replaying_outbox() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_url = format!("http://{addr}");

        let ipc_endpoint = default_ipc_endpoint(dir.path());
        let mcp_router = McpRouter::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        // Seed one unacked outbox event so initial hello.ack replays it once;
        // the second hello.ack after mid-connection register MUST NOT replay it again.
        {
            let mut ob = outbox.lock().await;
            ob.append(
                "thr_rereg",
                "turn_rereg",
                RunnerRuntimeEvent::Phase {
                    phase: crate::protocol::RunnerPhase::Generating,
                },
            )
            .unwrap();
        }

        let log_txs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let spawner = Arc::new(ScriptedSpawner {
            log_txs: Arc::clone(&log_txs),
        });
        let sessions = SessionManager::new(
            SessionConfig {
                home: dir.path().to_path_buf(),
                machine_id: "mach_rereg".into(),
                proxy_exe: std::path::PathBuf::from("meridian-flow"),
                daemon_ipc: ipc_endpoint,
                unwind_timeout: DEFAULT_UNWIND_TIMEOUT,
                warm_ttl: DEFAULT_WARM_TTL,
                warm_idle_cap: DEFAULT_WARM_IDLE_CAP,
                local_endpoints_override: None,
            },
            spawner,
            Arc::clone(&outbox),
            mcp_router.clone(),
        );

        let initial_insts = vec![InstallationInfo {
            machine_id: "mach_rereg".into(),
            installation_id: "inst_codex".into(),
            harness: "codex".into(),
            binary_version: Some("0.179".into()),
            capabilities: InstallationCapabilities {
                streaming: Some(true),
                resume: Some(true),
                mcp: Some(true),
                models: None,
                model_names: BTreeMap::new(),
                ..Default::default()
            },
            verified_isolation: false,
            warm_sessions: vec![],
        }];
        let updated_insts = vec![InstallationInfo {
            machine_id: "mach_rereg".into(),
            installation_id: "inst_codex".into(),
            harness: "codex".into(),
            binary_version: Some("0.179".into()),
            capabilities: InstallationCapabilities {
                streaming: Some(true),
                resume: Some(true),
                mcp: Some(true),
                models: Some(vec!["gpt-5.4".into()]),
                model_names: BTreeMap::from([("gpt-5.4".into(), "GPT-5.4".into())]),
                ..Default::default()
            },
            verified_isolation: false,
            warm_sessions: vec![],
        }];

        let (inst_tx, inst_rx) = tokio::sync::watch::channel(initial_insts);
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let cfg = WsClientConfig {
            server_url,
            machine_id: "mach_rereg".into(),
            machine_name: "TestMac".into(),
            runner_version: "0.1.0".into(),
            os: "macos".into(),
        };

        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let (mut s_tx, mut s_rx) = ws.split();

            // 1. Receive initial register (models = None).
            let reg1: RunnerClientFrame =
                serde_json::from_str(s_rx.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            match reg1 {
                RunnerClientFrame::Register { installations, .. } => {
                    assert_eq!(installations[0].capabilities.models, None);
                }
                other => panic!("expected initial register, got {other:?}"),
            }

            // Send initial hello.ack (does not ack seq 1, so outbox replays seq 1 once).
            let hello1 = RunnerServerFrame::HelloAck {
                v: ProtocolV1,
                server_time: "2026-12-21T00:00:00Z".into(),
                heartbeat_ms: 15_000,
                active_turn_cursors: BTreeMap::new(),
                terminal_turn_ids: vec![],
            };
            s_tx.send(Message::Text(
                serde_json::to_string(&hello1).unwrap().into(),
            ))
            .await
            .unwrap();

            // Receive the single replayed event (seq 1).
            let ev1: RunnerClientFrame =
                serde_json::from_str(s_rx.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert!(
                matches!(ev1, RunnerClientFrame::Event { seq: 1, ref turn_id, .. } if turn_id == "turn_rereg"),
                "expected replayed event seq 1, got {ev1:?}"
            );

            // Trigger mid-connection installation update.
            inst_tx.send(updated_insts).unwrap();

            // Receive second register with discovered models + active_turns preserved.
            let reg2: RunnerClientFrame =
                serde_json::from_str(s_rx.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            match reg2 {
                RunnerClientFrame::Register {
                    installations,
                    active_turns,
                    ..
                } => {
                    assert_eq!(
                        installations[0].capabilities.models,
                        Some(vec!["gpt-5.4".into()])
                    );
                    assert_eq!(
                        installations[0].capabilities.model_names,
                        BTreeMap::from([("gpt-5.4".into(), "GPT-5.4".into())])
                    );
                    assert!(
                        active_turns.iter().any(|t| t.turn_id == "turn_rereg"),
                        "re-sent register must preserve activeTurns: {active_turns:?}"
                    );
                }
                other => panic!("expected second register, got {other:?}"),
            }

            // Send second hello.ack (reply to re-sent register) with updated heartbeat_ms.
            let hello2 = RunnerServerFrame::HelloAck {
                v: ProtocolV1,
                server_time: "2026-12-21T00:00:02Z".into(),
                heartbeat_ms: 20_000,
                active_turn_cursors: BTreeMap::new(),
                terminal_turn_ids: vec![],
            };
            s_tx.send(Message::Text(
                serde_json::to_string(&hello2).unwrap().into(),
            ))
            .await
            .unwrap();

            // Verify NO duplicate outbox event is replayed after the second hello.ack!
            let extra = tokio::time::timeout(Duration::from_millis(120), s_rx.next()).await;
            assert!(
                extra.is_err(),
                "second hello.ack must not replay outbox events, got {extra:?}"
            );

            let _ = shutdown_tx.send(true);
            // Keep the server half open until the client closes cleanly on shutdown.
            let _ = s_rx.next().await;
        });

        let outcome = run_once(
            &cfg,
            "dev:user_1",
            Arc::clone(&sessions),
            Arc::clone(&outbox),
            mcp_router,
            inst_rx,
            shutdown_rx,
        )
        .await
        .unwrap();
        assert_eq!(outcome, WsSessionOutcome::Shutdown);
        server_task.await.unwrap();
    }
}
