//! Thin stdio MCP forwarder (`meridian-flow mcp-proxy`) and daemon-side MCP router.
//!
//! Zero `_meta` cache, zero `fmcp1` token rotation: every MCP request is tagged
//! with `(turnId, callId)` by the daemon and tunneled over the authenticated
//! `/api/runner/ws` connection directly to Flow's execution owner.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{Mutex, mpsc, oneshot},
};
use uuid::Uuid;

use crate::protocol::{JsonRpcRequest, JsonRpcResponse, ProtocolV1, RunnerClientFrame};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpIpcRequest {
    pub thread_id: String,
    pub payload: JsonRpcRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpIpcResponse {
    pub payload: JsonRpcResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StdioFraming {
    NewlineJson,
    ContentLength,
}

/// Reads one JSON-RPC request from stdin, supporting both newline-delimited JSON
/// (Claude Code) and `Content-Length` framing (`agy` / LSP-style MCP).
pub async fn read_stdio_message<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<(StdioFraming, Vec<u8>)>> {
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('{') {
            return Ok(Some((
                StdioFraming::NewlineJson,
                trimmed.as_bytes().to_vec(),
            )));
        }
        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            let content_len: usize = rest
                .trim()
                .parse()
                .context("invalid Content-Length header")?;
            ensure!(content_len <= 16 * 1024 * 1024, "MCP message too large");
            // Consume remaining headers until empty line.
            loop {
                let mut hdr = String::new();
                let hn = reader.read_line(&mut hdr).await?;
                if hn == 0 {
                    bail!("unexpected EOF reading MCP headers");
                }
                if hdr.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0u8; content_len];
            reader.read_exact(&mut body).await?;
            return Ok(Some((StdioFraming::ContentLength, body)));
        }
        bail!("unexpected MCP stdio line: {trimmed}");
    }
}

pub async fn write_stdio_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    framing: StdioFraming,
    response: &JsonRpcResponse,
) -> Result<()> {
    let bytes = serde_json::to_vec(response)?;
    match framing {
        StdioFraming::NewlineJson => {
            writer.write_all(&bytes).await?;
            writer.write_all(b"\n").await?;
        }
        StdioFraming::ContentLength => {
            let header = format!("Content-Length: {}\r\n\r\n", bytes.len());
            writer.write_all(header.as_bytes()).await?;
            writer.write_all(&bytes).await?;
        }
    }
    writer.flush().await?;
    Ok(())
}

/// Entrypoint for `meridian-flow mcp-proxy --thread <threadId> --socket <ipc-path>`.
pub async fn run_proxy(thread_id: String, socket: String) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    run_proxy_io(&thread_id, &socket, stdin, stdout).await
}

pub async fn run_proxy_io<R, W>(
    thread_id: &str,
    socket: &str,
    mut reader: R,
    mut writer: W,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    while let Some((framing, raw)) = read_stdio_message(&mut reader).await? {
        let req: JsonRpcRequest = match serde_json::from_slice(&raw) {
            Ok(req) => req,
            Err(err) => {
                let resp = JsonRpcResponse::error(None, -32700, format!("parse error: {err}"));
                write_stdio_message(&mut writer, framing, &resp).await?;
                continue;
            }
        };

        // Notifications have no `id` and expect no reply.
        let Some(id) = req.id.clone() else {
            continue;
        };

        // Claude 2.1.353 sends `server/discover` before `initialize` and accepts -32601.
        if req.method == "server/discover" {
            let resp = JsonRpcResponse::error(Some(id), -32601, "Method not found");
            write_stdio_message(&mut writer, framing, &resp).await?;
            continue;
        }

        let ipc_req = McpIpcRequest {
            thread_id: thread_id.to_owned(),
            payload: req,
        };
        let resp = match forward_ipc_request(socket, &ipc_req).await {
            Ok(ipc_resp) => ipc_resp.payload,
            Err(err) => JsonRpcResponse::error(Some(id), -32000, err.to_string()),
        };
        write_stdio_message(&mut writer, framing, &resp).await?;
    }
    Ok(())
}

async fn forward_ipc_request(socket: &str, req: &McpIpcRequest) -> Result<McpIpcResponse> {
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');

    #[cfg(unix)]
    {
        let mut stream = tokio::net::UnixStream::connect(socket)
            .await
            .with_context(|| format!("connecting to daemon MCP socket {socket}"))?;
        stream.write_all(&line).await?;
        stream.shutdown().await?;
        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        reader.read_line(&mut reply).await?;
        ensure!(!reply.is_empty(), "daemon closed MCP socket without reply");
        Ok(serde_json::from_str(&reply)?)
    }
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ClientOptions;
        let mut pipe = ClientOptions::new()
            .open(socket)
            .with_context(|| format!("connecting to daemon MCP pipe {socket}"))?;
        pipe.write_all(&line).await?;
        pipe.flush().await?;
        let mut reader = BufReader::new(pipe);
        let mut reply = String::new();
        reader.read_line(&mut reply).await?;
        ensure!(!reply.is_empty(), "daemon closed MCP pipe without reply");
        Ok(serde_json::from_str(&reply)?)
    }
}

struct ActiveTurnMcp {
    turn_id: String,
    call_counter: AtomicU64,
}

struct PendingCall {
    turn_id: String,
    tx: oneshot::Sender<JsonRpcResponse>,
}

/// Daemon-side MCP router: validates active turn, tags `(turnId, callId)`,
/// forwards `mcp.request` over WSS, and routes `mcp.response` back to `mcp-proxy`.
#[derive(Clone)]
pub struct McpRouter {
    inner: Arc<McpRouterInner>,
}

struct McpRouterInner {
    ws_tx: Mutex<Option<mpsc::UnboundedSender<RunnerClientFrame>>>,
    active_turns: Mutex<HashMap<String, Arc<ActiveTurnMcp>>>,
    pending: Mutex<HashMap<String, PendingCall>>,
}

impl Default for McpRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl McpRouter {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(McpRouterInner {
                ws_tx: Mutex::new(None),
                active_turns: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub async fn attach_ws(&self, tx: mpsc::UnboundedSender<RunnerClientFrame>) {
        *self.inner.ws_tx.lock().await = Some(tx);
    }

    /// Drops the connection and fails every call waiting on it: Flow answers an
    /// `mcp.request` only on the socket that carried it, so after a drop the CLI's tool
    /// call would otherwise wait forever.
    pub async fn detach_ws(&self) {
        *self.inner.ws_tx.lock().await = None;
        let pending: Vec<PendingCall> = self
            .inner
            .pending
            .lock()
            .await
            .drain()
            .map(|(_, call)| call)
            .collect();
        for call in pending {
            let _ = call.tx.send(JsonRpcResponse::error(
                None,
                -32000,
                "runner websocket disconnected while MCP request was in flight",
            ));
        }
    }

    pub async fn set_active_turn(&self, thread_id: &str, turn_id: &str) {
        self.inner.active_turns.lock().await.insert(
            thread_id.to_owned(),
            Arc::new(ActiveTurnMcp {
                turn_id: turn_id.to_owned(),
                call_counter: AtomicU64::new(0),
            }),
        );
    }

    /// Clears the active turn for `thread_id` and fails any in-flight MCP calls for that turn.
    pub async fn clear_active_turn(&self, thread_id: &str, turn_id: Option<&str>) {
        let removed_turn_id = {
            let mut active = self.inner.active_turns.lock().await;
            let matches = match (active.get(thread_id), turn_id) {
                (Some(cur), Some(tid)) => cur.turn_id == tid,
                (Some(_), None) => true,
                (None, _) => false,
            };
            if matches {
                active.remove(thread_id).map(|t| t.turn_id.clone())
            } else {
                None
            }
        };
        if let Some(tid) = removed_turn_id {
            let mut pending = self.inner.pending.lock().await;
            let keys: Vec<String> = pending
                .iter()
                .filter(|(_, p)| p.turn_id == tid)
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                if let Some(call) = pending.remove(&key) {
                    let _ = call.tx.send(JsonRpcResponse::error(
                        None,
                        -32000,
                        "turn ended while MCP request was in flight",
                    ));
                }
            }
        }
    }

    /// Handles one request arriving from `mcp-proxy` over local IPC.
    pub async fn handle_ipc_request(&self, req: McpIpcRequest) -> McpIpcResponse {
        let req_json_id = req.payload.id.clone();

        // Validate thread has an active turn (reject turn-mismatch locally).
        let active = {
            let guard = self.inner.active_turns.lock().await;
            guard.get(&req.thread_id).cloned()
        };
        let Some(active) = active else {
            return McpIpcResponse {
                payload: JsonRpcResponse::error(
                    req_json_id,
                    -32000,
                    format!("no active turn for thread {}", req.thread_id),
                ),
            };
        };

        let n = active.call_counter.fetch_add(1, Ordering::Relaxed) + 1;
        let turn_id = active.turn_id.clone();
        let call_id = format!("{turn_id}:{n}");
        let req_id = format!("mcp_{}", Uuid::new_v4());

        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().await.insert(
            req_id.clone(),
            PendingCall {
                turn_id: turn_id.clone(),
                tx,
            },
        );

        let frame = RunnerClientFrame::McpRequest {
            v: ProtocolV1,
            req_id: req_id.clone(),
            thread_id: req.thread_id,
            turn_id,
            call_id,
            payload: req.payload,
        };

        let sent = {
            let guard = self.inner.ws_tx.lock().await;
            guard.as_ref().is_some_and(|ws| ws.send(frame).is_ok())
        };
        if !sent {
            self.inner.pending.lock().await.remove(&req_id);
            return McpIpcResponse {
                payload: JsonRpcResponse::error(
                    req_json_id,
                    -32000,
                    "runner websocket is not connected",
                ),
            };
        }

        match rx.await {
            Ok(mut payload) => {
                if payload.id.is_none() {
                    payload.id = req_json_id;
                }
                McpIpcResponse { payload }
            }
            Err(_) => McpIpcResponse {
                payload: JsonRpcResponse::error(req_json_id, -32000, "MCP response channel closed"),
            },
        }
    }

    /// Delivers a `RunnerServerFrame::McpResponse` to the waiting `mcp-proxy` call.
    pub async fn deliver_response(&self, req_id: &str, turn_id: &str, payload: JsonRpcResponse) {
        let pending = self.inner.pending.lock().await.remove(req_id);
        if let Some(call) = pending {
            if call.turn_id == turn_id {
                let _ = call.tx.send(payload);
            } else {
                let _ = call.tx.send(JsonRpcResponse::error(
                    payload.id,
                    -32000,
                    "MCP response turnId mismatch",
                ));
            }
        }
    }
}

/// Deterministic IPC endpoint string for the daemon's MCP server.
pub fn default_ipc_endpoint(home: &std::path::Path) -> String {
    #[cfg(unix)]
    {
        home.join("run")
            .join("mcp.sock")
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(windows)]
    {
        let hash = meridian_hold_client::hash_path(home);
        format!(r"\\.\pipe\meridian-flow-mcp-{}", &hash[..24])
    }
}

/// Spawns the local IPC listener that accepts `mcp-proxy` connections and routes them via `McpRouter`.
pub async fn spawn_ipc_server(
    endpoint: String,
    router: McpRouter,
) -> Result<tokio::task::JoinHandle<()>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = std::path::PathBuf::from(&endpoint);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path)
            .with_context(|| format!("binding MCP IPC socket {}", path.display()))?;
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let router = router.clone();
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.is_ok() && !line.trim().is_empty() {
                        let resp = match serde_json::from_str::<McpIpcRequest>(&line) {
                            Ok(req) => router.handle_ipc_request(req).await,
                            Err(err) => McpIpcResponse {
                                payload: JsonRpcResponse::error(
                                    None,
                                    -32700,
                                    format!("invalid IPC request: {err}"),
                                ),
                            },
                        };
                        if let Ok(mut out) = serde_json::to_vec(&resp) {
                            out.push(b'\n');
                            let _ = write_half.write_all(&out).await;
                            let _ = write_half.flush().await;
                        }
                    }
                });
            }
        });
        Ok(handle)
    }
    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ServerOptions;
        // Retry briefly when the previous daemon instance is still winding down after
        // an auto-update respawn or crash-restart and still holds the first pipe instance.
        let mut server = {
            let mut attempt = 0u32;
            loop {
                match ServerOptions::new()
                    .first_pipe_instance(true)
                    .reject_remote_clients(true)
                    .create(&endpoint)
                {
                    Ok(s) => break s,
                    Err(err)
                        if attempt < 50 && matches!(err.raw_os_error(), Some(5) | Some(231)) =>
                    {
                        attempt += 1;
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                    Err(err) => {
                        return Err(err)
                            .with_context(|| format!("creating MCP named pipe {endpoint}"));
                    }
                }
            }
        };
        let handle = tokio::spawn(async move {
            loop {
                if server.connect().await.is_err() {
                    break;
                }
                let connected = server;
                match ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(&endpoint)
                {
                    Ok(next) => server = next,
                    Err(_) => break,
                }
                let router = router.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(connected);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.is_ok() && !line.trim().is_empty() {
                        let resp = match serde_json::from_str::<McpIpcRequest>(&line) {
                            Ok(req) => router.handle_ipc_request(req).await,
                            Err(err) => McpIpcResponse {
                                payload: JsonRpcResponse::error(
                                    None,
                                    -32700,
                                    format!("invalid IPC request: {err}"),
                                ),
                            },
                        };
                        if let Ok(mut out) = serde_json::to_vec(&resp) {
                            out.push(b'\n');
                            let mut pipe = reader.into_inner();
                            let _ = pipe.write_all(&out).await;
                            let _ = pipe.flush().await;
                        }
                    }
                });
            }
        });
        Ok(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{JsonRpcId, JsonRpcVersion};
    use serde_json::json;

    #[tokio::test]
    async fn proxy_handles_server_discover_and_turn_mismatch_and_forwards() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = default_ipc_endpoint(dir.path());
        let router = McpRouter::new();
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
        router.attach_ws(ws_tx).await;
        let server_handle = spawn_ipc_server(endpoint.clone(), router.clone())
            .await
            .unwrap();

        // 1. `server/discover` is answered locally with -32601 without touching WS.
        let discover_in =
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server/discover\",\"params\":{}}\n";
        let mut out = Vec::new();
        run_proxy_io("thr_1", &endpoint, &discover_in[..], &mut out)
            .await
            .unwrap();
        let resp: JsonRpcResponse = serde_json::from_slice(&out).unwrap();
        assert_eq!(resp.id, Some(JsonRpcId::Number(1.into())));
        assert_eq!(resp.error.as_ref().unwrap().code, -32601);
        assert!(ws_rx.try_recv().is_err());

        // 2. Request with no active turn is rejected locally by daemon.
        let list_in = b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n";
        let mut out2 = Vec::new();
        run_proxy_io("thr_1", &endpoint, &list_in[..], &mut out2)
            .await
            .unwrap();
        let resp2: JsonRpcResponse = serde_json::from_slice(&out2).unwrap();
        assert_eq!(resp2.id, Some(JsonRpcId::Number(2.into())));
        assert_eq!(resp2.error.as_ref().unwrap().code, -32000);
        assert!(ws_rx.try_recv().is_err());

        // 3. With an active turn, request is forwarded over WS with `(turnId, callId)` and response returns.
        // Also test Content-Length framing!
        router.set_active_turn("thr_1", "turn_9").await;
        let body =
            r#"{"jsonrpc":"2.0","id":"c1","method":"tools/call","params":{"name":"read_draft"}}"#;
        let cl_in = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);

        let router_reply = router.clone();
        let responder = tokio::spawn(async move {
            let frame = ws_rx.recv().await.unwrap();
            match frame {
                RunnerClientFrame::McpRequest {
                    req_id,
                    thread_id,
                    turn_id,
                    call_id,
                    payload,
                    ..
                } => {
                    assert_eq!(thread_id, "thr_1");
                    assert_eq!(turn_id, "turn_9");
                    assert_eq!(call_id, "turn_9:1");
                    assert_eq!(payload.method, "tools/call");
                    router_reply
                        .deliver_response(
                            &req_id,
                            &turn_id,
                            JsonRpcResponse {
                                jsonrpc: JsonRpcVersion,
                                id: payload.id,
                                result: Some(json!({ "ok": true })),
                                error: None,
                            },
                        )
                        .await;
                }
                other => panic!("unexpected frame: {other:?}"),
            }
        });

        let mut out3 = Vec::new();
        run_proxy_io("thr_1", &endpoint, cl_in.as_bytes(), &mut out3)
            .await
            .unwrap();
        responder.await.unwrap();

        let out3_str = String::from_utf8(out3).unwrap();
        assert!(out3_str.starts_with("Content-Length: "));
        let (_, json_part) = out3_str.split_once("\r\n\r\n").unwrap();
        let resp3: JsonRpcResponse = serde_json::from_str(json_part).unwrap();
        assert_eq!(resp3.id, Some(JsonRpcId::String("c1".into())));
        assert_eq!(resp3.result, Some(json!({ "ok": true })));

        server_handle.abort();
    }
}
