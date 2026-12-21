//! Local OpenAI-compatible open-weight model driver (Ollama, llama.cpp, mlx-lm, vLLM, etc.).
//!
//! Discovers models via `GET <endpoint>/models`, streams `POST <endpoint>/chat/completions`
//! over SSE, and executes Flow MCP tools in-process through `McpRouter::forward_from_local`
//! over the exact same `/api/runner/ws` `mcp.request`/`mcp.response` channel as CLI harnesses.

use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{
    mcp_proxy::{McpIpcRequest, McpRouter},
    protocol::{
        JsonRpcId, JsonRpcRequest, JsonRpcResponse, JsonRpcVersion, RunnerPhase,
        RunnerRuntimeEvent, RunnerStreamEvent, RunnerUsage,
    },
};

pub const DEFAULT_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(500);
pub const MAX_TOOL_STEPS: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveredLocalModels {
    /// Ordered unique list of discovered model IDs.
    pub models: Vec<String>,
    /// Maps `model_id -> endpoint_base_url` (first endpoint advertising a model wins).
    pub model_endpoints: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
}

/// Normalizes an OpenAI-compatible base URL by trimming whitespace and trailing slashes.
pub fn normalize_endpoint(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Queries `GET <endpoint>/models` across `endpoints` concurrently with a short timeout so
/// startup never stalls when no local server is running.
pub async fn discover_local_models(
    endpoints: &[String],
    timeout: Duration,
) -> DiscoveredLocalModels {
    let normalized: Vec<String> = endpoints
        .iter()
        .filter_map(|e| normalize_endpoint(e))
        .collect();
    if normalized.is_empty() {
        return DiscoveredLocalModels::default();
    }

    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(timeout)
        .timeout(timeout)
        .build()
    else {
        return DiscoveredLocalModels::default();
    };

    let probes = normalized.iter().map(|base| {
        let client = client.clone();
        let base = base.clone();
        async move {
            let url = format!("{base}/models");
            let Ok(resp) = client.get(&url).send().await else {
                return (base, Vec::new());
            };
            if !resp.status().is_success() {
                return (base, Vec::new());
            }
            let Ok(parsed) = resp.json::<ModelsResponse>().await else {
                return (base, Vec::new());
            };
            let ids = parsed
                .data
                .into_iter()
                .map(|m| m.id.trim().to_owned())
                .filter(|id| !id.is_empty())
                .collect();
            (base, ids)
        }
    });

    let results = join_all(probes).await;
    let mut out = DiscoveredLocalModels::default();
    let mut seen = HashSet::new();
    for (base, ids) in results {
        for id in ids {
            if seen.insert(id.clone()) {
                out.models.push(id.clone());
                out.model_endpoints.insert(id, base.clone());
            }
        }
    }
    out
}

impl McpRouter {
    /// Forwards an in-process MCP JSON-RPC request from the `local` model driver over
    /// the exact same `/api/runner/ws` `mcp.request`/`mcp.response` path as `mcp-proxy`.
    pub async fn forward_from_local(
        &self,
        thread_id: &str,
        method: &str,
        params: Option<Map<String, Value>>,
    ) -> JsonRpcResponse {
        let req = McpIpcRequest {
            thread_id: thread_id.to_owned(),
            payload: JsonRpcRequest {
                jsonrpc: JsonRpcVersion,
                id: Some(JsonRpcId::String(format!("local_{}", Uuid::new_v4()))),
                method: method.to_owned(),
                params,
            },
        };
        self.handle_ipc_request(req).await.payload
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ChatToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn assistant(content: Option<String>, tool_calls: Option<Vec<ChatToolCall>>) -> Self {
        Self {
            role: "assistant".into(),
            content,
            tool_calls,
            tool_call_id: None,
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: ChatToolFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatToolFunction {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalTurnOutcome {
    Completed,
    Cancelled,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct LocalTurnResult {
    pub outcome: LocalTurnOutcome,
    pub messages: Vec<ChatMessage>,
    pub accumulated_text: String,
    pub usage: RunnerUsage,
    pub model: String,
}

#[derive(Debug, Deserialize)]
struct SseChunk {
    #[serde(default)]
    choices: Vec<SseChoice>,
    #[serde(default)]
    usage: Option<SseUsage>,
}

#[derive(Debug, Deserialize)]
struct SseChoice {
    #[serde(default)]
    delta: SseDelta,
}

#[derive(Debug, Default, Deserialize)]
struct SseDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<SseToolCallDelta>>,
}

#[derive(Debug, Deserialize)]
struct SseToolCallDelta {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<SseToolFunctionDelta>,
}

#[derive(Debug, Deserialize)]
struct SseToolFunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SseUsage {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens_details: Option<SseCompletionDetails>,
}

#[derive(Debug, Deserialize)]
struct SseCompletionDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

#[derive(Debug, Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

fn mcp_tools_to_openai(resp: &JsonRpcResponse) -> Vec<Value> {
    let Some(result) = &resp.result else {
        return Vec::new();
    };
    let Some(tools) = result.get("tools").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(tools.len());
    for tool in tools {
        let Some(name) = tool.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let description = tool
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let parameters = tool
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        out.push(json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": parameters,
            }
        }));
    }
    out
}

fn format_mcp_tool_result(resp: &JsonRpcResponse) -> (String, bool) {
    if let Some(err) = &resp.error {
        return (format!("MCP error ({}): {}", err.code, err.message), true);
    }
    let Some(result) = &resp.result else {
        return (String::new(), false);
    };
    let is_error = result
        .get("isError")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if let Some(content) = result.get("content").and_then(|v| v.as_array()) {
        let mut texts = Vec::new();
        for item in content {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                texts.push(text.to_owned());
            } else {
                texts.push(item.to_string());
            }
        }
        return (texts.join("\n"), is_error);
    }
    (result.to_string(), is_error)
}

async fn await_or_cancel<F, T>(fut: F, cancel_rx: &mut watch::Receiver<bool>) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    if *cancel_rx.borrow() {
        return None;
    }
    tokio::pin!(fut);
    tokio::select! {
        res = &mut fut => Some(res),
        _ = wait_for_cancel(cancel_rx) => None,
    }
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    loop {
        if *cancel_rx.borrow() {
            return;
        }
        if cancel_rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Runs one local OpenAI-compatible turn: fetches MCP tools over `McpRouter`, streams
/// `/chat/completions` SSE deltas through `emit`, executes tool calls up to `MAX_TOOL_STEPS`,
/// and returns the updated conversation history and outcome.
#[allow(clippy::too_many_arguments)]
pub async fn run_local_turn<F, Fut>(
    endpoint: &str,
    model: &str,
    thread_id: &str,
    mut messages: Vec<ChatMessage>,
    mcp_router: McpRouter,
    mut cancel_rx: watch::Receiver<bool>,
    mut emit: F,
) -> LocalTurnResult
where
    F: FnMut(RunnerRuntimeEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let base = endpoint.trim_end_matches('/');
    let client = match reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            return LocalTurnResult {
                outcome: LocalTurnOutcome::Error(format!("failed building HTTP client: {err}")),
                messages,
                accumulated_text: String::new(),
                usage: RunnerUsage::default(),
                model: model.to_owned(),
            };
        }
    };

    // Fetch Flow MCP tools over the same WSS channel as CLI harnesses.
    let tools_resp = match await_or_cancel(
        mcp_router.forward_from_local(thread_id, "tools/list", Some(Map::new())),
        &mut cancel_rx,
    )
    .await
    {
        Some(resp) => resp,
        None => {
            return LocalTurnResult {
                outcome: LocalTurnOutcome::Cancelled,
                messages,
                accumulated_text: String::new(),
                usage: RunnerUsage::default(),
                model: model.to_owned(),
            };
        }
    };
    if let Some(err) = &tools_resp.error {
        return LocalTurnResult {
            outcome: LocalTurnOutcome::Error(format!(
                "MCP tools/list failed ({}): {}",
                err.code, err.message
            )),
            messages,
            accumulated_text: String::new(),
            usage: RunnerUsage::default(),
            model: model.to_owned(),
        };
    }
    let openai_tools = mcp_tools_to_openai(&tools_resp);

    let mut total_usage = RunnerUsage::default();
    let mut accumulated_text = String::new();

    for step in 0..=MAX_TOOL_STEPS {
        if *cancel_rx.borrow() {
            return LocalTurnResult {
                outcome: LocalTurnOutcome::Cancelled,
                messages,
                accumulated_text,
                usage: total_usage,
                model: model.to_owned(),
            };
        }

        emit(RunnerRuntimeEvent::Phase {
            phase: RunnerPhase::Generating,
        })
        .await;

        let mut body = json!({
            "model": model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        if !openai_tools.is_empty() {
            body["tools"] = Value::Array(openai_tools.clone());
        }

        let url = format!("{base}/chat/completions");
        let send_fut = client.post(&url).json(&body).send();
        let response = match await_or_cancel(send_fut, &mut cancel_rx).await {
            None => {
                return LocalTurnResult {
                    outcome: LocalTurnOutcome::Cancelled,
                    messages,
                    accumulated_text,
                    usage: total_usage,
                    model: model.to_owned(),
                };
            }
            Some(Ok(resp)) => resp,
            Some(Err(err)) => {
                return LocalTurnResult {
                    outcome: LocalTurnOutcome::Error(format!(
                        "local model request to {url} failed: {err}"
                    )),
                    messages,
                    accumulated_text,
                    usage: total_usage,
                    model: model.to_owned(),
                };
            }
        };

        if !response.status().is_success() {
            let status = response.status();
            let err_body = response.text().await.unwrap_or_default();
            return LocalTurnResult {
                outcome: LocalTurnOutcome::Error(format!(
                    "local model returned HTTP {status}: {err_body}"
                )),
                messages,
                accumulated_text,
                usage: total_usage,
                model: model.to_owned(),
            };
        }

        let step_result = stream_sse_response(
            response,
            &mut cancel_rx,
            &mut emit,
            &mut accumulated_text,
            &mut total_usage,
        )
        .await;

        let (step_text, tool_calls) = match step_result {
            Ok(Some(res)) => res,
            Ok(None) => {
                return LocalTurnResult {
                    outcome: LocalTurnOutcome::Cancelled,
                    messages,
                    accumulated_text,
                    usage: total_usage,
                    model: model.to_owned(),
                };
            }
            Err(err) => {
                return LocalTurnResult {
                    outcome: LocalTurnOutcome::Error(format!("{err:#}")),
                    messages,
                    accumulated_text,
                    usage: total_usage,
                    model: model.to_owned(),
                };
            }
        };

        if tool_calls.is_empty() {
            messages.push(ChatMessage::assistant(
                if step_text.is_empty() {
                    None
                } else {
                    Some(step_text)
                },
                None,
            ));
            return LocalTurnResult {
                outcome: LocalTurnOutcome::Completed,
                messages,
                accumulated_text,
                usage: total_usage,
                model: model.to_owned(),
            };
        }

        if step == MAX_TOOL_STEPS {
            return LocalTurnResult {
                outcome: LocalTurnOutcome::Error(format!(
                    "local model exceeded max tool steps ({MAX_TOOL_STEPS})"
                )),
                messages,
                accumulated_text,
                usage: total_usage,
                model: model.to_owned(),
            };
        }

        let normalized_calls: Vec<ChatToolCall> = tool_calls
            .into_iter()
            .enumerate()
            .map(|(idx, tc)| ChatToolCall {
                id: if tc.id.is_empty() {
                    format!("call_{step}_{idx}")
                } else {
                    tc.id
                },
                kind: "function".into(),
                function: ChatToolFunction {
                    name: tc.name,
                    arguments: tc.arguments,
                },
            })
            .collect();

        messages.push(ChatMessage::assistant(
            if step_text.is_empty() {
                None
            } else {
                Some(step_text)
            },
            Some(normalized_calls.clone()),
        ));

        for call in normalized_calls {
            let parsed_args: Result<Map<String, Value>, String> =
                if call.function.arguments.trim().is_empty() {
                    Ok(Map::new())
                } else {
                    match serde_json::from_str::<Value>(&call.function.arguments) {
                        Ok(Value::Object(map)) => Ok(map),
                        Ok(_) => Err("expected JSON object".to_owned()),
                        Err(err) => Err(err.to_string()),
                    }
                };

            let args = match parsed_args {
                Ok(map) => map,
                Err(err) => {
                    emit(RunnerRuntimeEvent::ToolStart {
                        call_id: call.id.clone(),
                        name: call.function.name.clone(),
                        input: Value::String(call.function.arguments.clone()),
                    })
                    .await;
                    emit(RunnerRuntimeEvent::ToolEnd {
                        call_id: call.id.clone(),
                        name: call.function.name.clone(),
                        is_error: true,
                        summary: None,
                        meta: None,
                    })
                    .await;
                    messages.push(ChatMessage::tool(
                        call.id,
                        format!("Invalid JSON arguments: {err}"),
                    ));
                    continue;
                }
            };

            emit(RunnerRuntimeEvent::ToolStart {
                call_id: call.id.clone(),
                name: call.function.name.clone(),
                input: Value::Object(args.clone()),
            })
            .await;

            let mut params = Map::new();
            params.insert("name".into(), Value::String(call.function.name.clone()));
            params.insert("arguments".into(), Value::Object(args));

            let mcp_resp = match await_or_cancel(
                mcp_router.forward_from_local(thread_id, "tools/call", Some(params)),
                &mut cancel_rx,
            )
            .await
            {
                Some(resp) => resp,
                None => {
                    return LocalTurnResult {
                        outcome: LocalTurnOutcome::Cancelled,
                        messages,
                        accumulated_text,
                        usage: total_usage,
                        model: model.to_owned(),
                    };
                }
            };

            let (output_text, is_error) = format_mcp_tool_result(&mcp_resp);
            emit(RunnerRuntimeEvent::ToolEnd {
                call_id: call.id.clone(),
                name: call.function.name.clone(),
                is_error,
                summary: None,
                meta: None,
            })
            .await;

            messages.push(ChatMessage::tool(call.id, output_text));
        }
    }

    LocalTurnResult {
        outcome: LocalTurnOutcome::Completed,
        messages,
        accumulated_text,
        usage: total_usage,
        model: model.to_owned(),
    }
}

async fn stream_sse_response<F, Fut>(
    mut response: reqwest::Response,
    cancel_rx: &mut watch::Receiver<bool>,
    emit: &mut F,
    accumulated_text: &mut String,
    total_usage: &mut RunnerUsage,
) -> Result<Option<(String, Vec<PendingToolCall>)>>
where
    F: FnMut(RunnerRuntimeEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut line_buf = Vec::<u8>::new();
    let mut step_text = String::new();
    let mut pending_tools: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
    let mut saw_done = false;

    while !saw_done {
        let next_chunk = await_or_cancel(response.chunk(), cancel_rx).await;
        let Some(chunk_res) = next_chunk else {
            return Ok(None);
        };
        let chunk = chunk_res.context("reading local model SSE stream")?;
        let Some(bytes) = chunk else {
            break;
        };

        line_buf.extend_from_slice(&bytes);
        while let Some(pos) = line_buf.iter().position(|&b| b == b'\n') {
            let raw_line: Vec<u8> = line_buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&raw_line);
            if process_sse_line(
                line.trim(),
                emit,
                &mut step_text,
                accumulated_text,
                &mut pending_tools,
                total_usage,
            )
            .await?
            {
                saw_done = true;
                break;
            }
        }
    }

    if !saw_done && !line_buf.is_empty() {
        let trailing = String::from_utf8_lossy(&line_buf);
        let _ = process_sse_line(
            trailing.trim(),
            emit,
            &mut step_text,
            accumulated_text,
            &mut pending_tools,
            total_usage,
        )
        .await?;
    }

    Ok(Some((step_text, pending_tools.into_values().collect())))
}

/// Processes one trimmed SSE line. Returns `Ok(true)` if `[DONE]` was seen.
async fn process_sse_line<F, Fut>(
    line: &str,
    emit: &mut F,
    step_text: &mut String,
    accumulated_text: &mut String,
    pending_tools: &mut BTreeMap<usize, PendingToolCall>,
    total_usage: &mut RunnerUsage,
) -> Result<bool>
where
    F: FnMut(RunnerRuntimeEvent) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let Some(data) = line.strip_prefix("data:") else {
        return Ok(false);
    };
    let payload = data.trim();
    if payload.is_empty() {
        return Ok(false);
    }
    if payload == "[DONE]" {
        return Ok(true);
    }

    let chunk: SseChunk = match serde_json::from_str(payload) {
        Ok(c) => c,
        Err(err) => {
            bail!("malformed SSE JSON chunk: {err}");
        }
    };

    if let Some(usage) = chunk.usage {
        if let Some(p) = usage.prompt_tokens {
            total_usage.input_tokens = total_usage.input_tokens.saturating_add(p);
        }
        if let Some(c) = usage.completion_tokens {
            total_usage.output_tokens = total_usage.output_tokens.saturating_add(c);
        }
        if let Some(r) = usage
            .completion_tokens_details
            .and_then(|d| d.reasoning_tokens)
        {
            total_usage.reasoning_tokens =
                Some(total_usage.reasoning_tokens.unwrap_or(0).saturating_add(r));
        }
    }

    for choice in chunk.choices {
        if let Some(reasoning) = choice.delta.reasoning_content.or(choice.delta.reasoning)
            && !reasoning.is_empty()
        {
            emit(RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::ReasoningDelta {
                    text: reasoning,
                    part_index: None,
                },
            })
            .await;
        }
        if let Some(content) = choice.delta.content
            && !content.is_empty()
        {
            step_text.push_str(&content);
            accumulated_text.push_str(&content);
            emit(RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::TextDelta {
                    text: content,
                    part_index: None,
                },
            })
            .await;
        }
        if let Some(tool_deltas) = choice.delta.tool_calls {
            for td in tool_deltas {
                let entry = pending_tools.entry(td.index).or_default();
                if let Some(id) = td.id
                    && !id.is_empty()
                {
                    entry.id = id;
                }
                if let Some(func) = td.function {
                    if let Some(name) = func.name {
                        entry.name.push_str(&name);
                    }
                    if let Some(args) = func.arguments {
                        entry.arguments.push_str(&args);
                    }
                }
            }
        }
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn discover_local_models_probes_endpoints_and_ignores_dead_ports() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("GET /v1/models "));
            let body = r#"{"object":"list","data":[{"id":"qwen3:32b"},{"id":"llama3.3:70b"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        // Grab an unused closed port to verify dead endpoints do not fail discovery.
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed.local_addr().unwrap();
        drop(closed);

        let endpoints = vec![
            format!("http://{closed_addr}/v1"),
            format!("http://{addr}/v1/"),
        ];
        let discovered = discover_local_models(&endpoints, Duration::from_millis(500)).await;
        server.await.unwrap();

        assert_eq!(discovered.models, vec!["qwen3:32b", "llama3.3:70b"]);
        assert_eq!(
            discovered
                .model_endpoints
                .get("qwen3:32b")
                .map(String::as_str),
            Some(format!("http://{addr}/v1").as_str())
        );
    }

    async fn read_http_body(sock: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut header_end = None;
        let mut content_len = 0usize;
        loop {
            let n = sock.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if header_end.is_none()
                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                header_end = Some(pos + 4);
                let headers = String::from_utf8_lossy(&buf[..pos]);
                for line in headers.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if let Some(end) = header_end
                && buf.len() >= end + content_len
            {
                break;
            }
        }
        let start = header_end.unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[start..]).into_owned()
    }

    #[tokio::test]
    async fn run_local_turn_rejects_malformed_tool_arguments_without_calling_mcp() {
        use crate::protocol::RunnerClientFrame;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tokio::sync::{Mutex, mpsc};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = format!("http://{addr}/v1");

        let second_req_body = Arc::new(Mutex::new(String::new()));
        let second_req_body_srv = Arc::clone(&second_req_body);
        let server = tokio::spawn(async move {
            // Step 1: return two tool calls — one with malformed JSON, one with a JSON array (non-object).
            let (mut sock1, _) = listener.accept().await.unwrap();
            let _ = read_http_body(&mut sock1).await;
            let sse1 = concat!(
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[",
                "{\"index\":0,\"id\":\"call_bad_json\",\"function\":{\"name\":\"search\",\"arguments\":\"{not json\"}},",
                "{\"index\":1,\"id\":\"call_non_obj\",\"function\":{\"name\":\"search\",\"arguments\":\"[1,2]\"}}",
                "]}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse1.len(),
                sse1
            );
            sock1.write_all(resp1.as_bytes()).await.unwrap();

            // Step 2: capture follow-up request and finish cleanly.
            let (mut sock2, _) = listener.accept().await.unwrap();
            *second_req_body_srv.lock().await = read_http_body(&mut sock2).await;
            let sse2 =
                "data: {\"choices\":[{\"delta\":{\"content\":\"Fixed!\"}}]}\n\ndata: [DONE]\n\n";
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse2.len(),
                sse2
            );
            sock2.write_all(resp2.as_bytes()).await.unwrap();
        });

        let mcp_router = McpRouter::new();
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
        mcp_router.attach_ws(ws_tx).await;
        mcp_router.set_active_turn("thr_malformed", "turn_1").await;

        let tool_call_count = Arc::new(AtomicUsize::new(0));
        let tool_call_count_srv = Arc::clone(&tool_call_count);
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
                    if payload.method == "tools/call" {
                        tool_call_count_srv.fetch_add(1, Ordering::SeqCst);
                    }
                    router_srv
                        .deliver_response(
                            &req_id,
                            &turn_id,
                            JsonRpcResponse {
                                jsonrpc: JsonRpcVersion,
                                id: payload.id,
                                result: Some(json!({
                                    "tools": [{
                                        "name": "search",
                                        "description": "Search docs",
                                        "inputSchema": { "type": "object", "properties": {} }
                                    }]
                                })),
                                error: None,
                            },
                        )
                        .await;
                }
            }
        });

        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let events = Arc::new(Mutex::new(Vec::<RunnerRuntimeEvent>::new()));
        let events_cb = Arc::clone(&events);
        let res = run_local_turn(
            &endpoint,
            "qwen3:32b",
            "thr_malformed",
            vec![ChatMessage::user("search")],
            mcp_router,
            cancel_rx,
            move |ev| {
                let events_cb = Arc::clone(&events_cb);
                async move {
                    events_cb.lock().await.push(ev);
                }
            },
        )
        .await;

        server.await.unwrap();
        mcp_responder.abort();

        assert_eq!(res.outcome, LocalTurnOutcome::Completed);
        assert_eq!(res.accumulated_text, "Fixed!");
        assert_eq!(
            tool_call_count.load(Ordering::SeqCst),
            0,
            "malformed tool calls must never be forwarded to MCP"
        );

        let recorded = events.lock().await;
        assert!(recorded.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::ToolEnd { call_id, is_error: true, .. } if call_id == "call_bad_json"
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::ToolEnd { call_id, is_error: true, .. } if call_id == "call_non_obj"
        )));

        let req2: Value = serde_json::from_str(&second_req_body.lock().await).unwrap();
        let tool_msgs: Vec<&Value> = req2["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .collect();
        assert_eq!(tool_msgs.len(), 2);
        assert!(
            tool_msgs[0]["content"]
                .as_str()
                .unwrap()
                .starts_with("Invalid JSON arguments:")
        );
        assert!(
            tool_msgs[1]["content"]
                .as_str()
                .unwrap()
                .contains("Invalid JSON arguments: expected JSON object")
        );
    }

    #[tokio::test]
    async fn run_local_turn_surfaces_tools_list_error() {
        use crate::protocol::RunnerClientFrame;
        use tokio::sync::mpsc;

        let mcp_router = McpRouter::new();
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
        mcp_router.attach_ws(ws_tx).await;
        mcp_router.set_active_turn("thr_err", "turn_1").await;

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
                            JsonRpcResponse::error(payload.id, -32000, "mcp unavailable"),
                        )
                        .await;
                }
            }
        });

        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let res = run_local_turn(
            "http://127.0.0.1:1/v1",
            "qwen3:32b",
            "thr_err",
            vec![ChatMessage::user("hi")],
            mcp_router,
            cancel_rx,
            |_| async {},
        )
        .await;
        mcp_responder.abort();

        match res.outcome {
            LocalTurnOutcome::Error(msg) => {
                assert!(msg.contains("tools/list"), "unexpected error: {msg}");
                assert!(msg.contains("mcp unavailable"), "unexpected error: {msg}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }
}
