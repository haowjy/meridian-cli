use std::path::Path;

use serde_json::{Value, json};

use crate::Usage;

pub enum Parsed<T> {
    Line(T),
    /// Valid JSON of a shape not understood.
    Unknown,
    Malformed,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IncomingMessage {
    Response(RpcResponse),
    McpElicitationRequest {
        id: Value,
        server_name: String,
    },
    ApprovalRequest {
        id: Value,
        method: String,
    },
    OtherRequest {
        id: Value,
        method: String,
    },
    /// `thread_id` is the notification's `params.threadId`. One app-server connection
    /// carries every thread it loaded, including subagent threads the model spawns.
    Notification {
        thread_id: Option<String>,
        notif: Notification,
    },
    OtherNotification,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcResponse {
    pub id: Value,
    pub result: Option<Value>,
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Notification {
    TurnStarted {
        turn_id: Option<String>,
    },
    TurnCompleted {
        turn_id: Option<String>,
        status: String,
        error_message: Option<String>,
        usage: Option<Usage>,
    },
    AgentMessageDelta {
        item_id: Option<String>,
        delta: String,
    },
    ReasoningDelta {
        delta: String,
    },
    ItemStarted(ItemInfo),
    ItemCompleted(ItemInfo),
    TokenUsageUpdated {
        total: Option<Usage>,
        last: Option<Usage>,
    },
    Ignored,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ItemInfo {
    Tool {
        id: String,
        name: String,
        input: Value,
        is_error: bool,
    },
    AgentMessage {
        id: String,
        text: String,
    },
    Other,
}

/// Returns `true` iff `server_name` is non-empty and matches an entry in `allowed_servers`.
pub fn is_mcp_server_allowed(server_name: &str, allowed_servers: &[String]) -> bool {
    !server_name.is_empty() && allowed_servers.iter().any(|s| s == server_name)
}

/// Parses one NDJSON line from `codex app-server --stdio`.
///
/// Codex inbound JSON-RPC messages omit `"jsonrpc": "2.0"`, so classification
/// relies on the presence of `id`, `method`, `result`, and `error`.
pub fn parse_incoming(line: &str) -> Parsed<IncomingMessage> {
    let value: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Parsed::Malformed,
    };
    let Some(obj) = value.as_object() else {
        return Parsed::Unknown;
    };

    let method = obj.get("method").and_then(Value::as_str);
    let id = obj.get("id").filter(|v| !v.is_null()).cloned();

    match (method, id) {
        (Some("mcpServer/elicitation/request"), Some(id)) => {
            let server_name = obj
                .get("params")
                .and_then(|p| p.get("serverName"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Parsed::Line(IncomingMessage::McpElicitationRequest { id, server_name })
        }
        (Some(method), Some(id)) if method.ends_with("/requestApproval") => {
            Parsed::Line(IncomingMessage::ApprovalRequest {
                id,
                method: method.to_owned(),
            })
        }
        (Some(method), Some(id)) => Parsed::Line(IncomingMessage::OtherRequest {
            id,
            method: method.to_owned(),
        }),
        (Some(method), None) => {
            let params = obj.get("params");
            match parse_notification(method, params) {
                Some(notif) => Parsed::Line(IncomingMessage::Notification {
                    thread_id: params.and_then(|p| str_field(p, "threadId")),
                    notif,
                }),
                None => Parsed::Line(IncomingMessage::OtherNotification),
            }
        }
        (None, Some(id)) => {
            let result = obj.get("result").cloned();
            let error = obj.get("error").map(|err| RpcError {
                code: err.get("code").and_then(Value::as_i64).unwrap_or(-1),
                message: err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("JSON-RPC error")
                    .to_owned(),
            });
            if result.is_none() && error.is_none() {
                return Parsed::Unknown;
            }
            Parsed::Line(IncomingMessage::Response(RpcResponse { id, result, error }))
        }
        (None, None) => Parsed::Unknown,
    }
}

fn parse_notification(method: &str, params: Option<&Value>) -> Option<Notification> {
    match method {
        "turn/started" => {
            let turn_id = params
                .and_then(|p| p.get("turn"))
                .and_then(|t| str_field(t, "id"))
                .filter(|s| !s.is_empty());
            Some(Notification::TurnStarted { turn_id })
        }
        "turn/completed" => {
            let turn = params.and_then(|p| p.get("turn"));
            let turn_id = turn
                .and_then(|t| str_field(t, "id"))
                .filter(|s| !s.is_empty());
            let status = turn
                .and_then(|t| str_field(t, "status"))
                .unwrap_or_else(|| "failed".to_owned());
            let error_message = turn
                .and_then(|t| t.get("error"))
                .filter(|e| !e.is_null())
                .map(|e| {
                    e.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| e.to_string())
                });
            let usage = turn
                .and_then(|t| t.get("usage"))
                .and_then(parse_usage_object);
            Some(Notification::TurnCompleted {
                turn_id,
                status,
                error_message,
                usage,
            })
        }
        "item/agentMessage/delta" => {
            let delta = params
                .and_then(|p| str_field(p, "delta"))
                .unwrap_or_default();
            let item_id = params.and_then(|p| str_field(p, "itemId"));
            Some(Notification::AgentMessageDelta { item_id, delta })
        }
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            let delta = params
                .and_then(|p| str_field(p, "delta"))
                .unwrap_or_default();
            Some(Notification::ReasoningDelta { delta })
        }
        "item/started" => {
            let item = params
                .and_then(|p| p.get("item"))
                .map(parse_item)
                .unwrap_or(ItemInfo::Other);
            Some(Notification::ItemStarted(item))
        }
        "item/completed" => {
            let item = params
                .and_then(|p| p.get("item"))
                .map(parse_item)
                .unwrap_or(ItemInfo::Other);
            Some(Notification::ItemCompleted(item))
        }
        "thread/tokenUsage/updated" => {
            let token_usage = params.and_then(|p| p.get("tokenUsage"));
            let total = token_usage
                .and_then(|tu| tu.get("total"))
                .and_then(parse_usage_object);
            let last = token_usage
                .and_then(|tu| tu.get("last"))
                .and_then(parse_usage_object);
            Some(Notification::TokenUsageUpdated { total, last })
        }
        // Known lifecycle and telemetry notifications emitted by Codex app-server.
        "thread/started"
        | "thread/status/changed"
        | "mcpServer/startupStatus/updated"
        | "account/updated"
        | "account/rateLimits/updated"
        | "turn/moderationMetadata"
        | "serverRequest/resolved"
        | "remoteControl/status/changed" => Some(Notification::Ignored),
        _ => None,
    }
}

fn parse_item(item: &Value) -> ItemInfo {
    let Some(kind) = item.get("type").and_then(Value::as_str) else {
        return ItemInfo::Other;
    };
    let id = str_field(item, "id").unwrap_or_default();
    let is_error = item
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| matches!(s, "failed" | "declined" | "error"))
        || item.get("error").is_some_and(|v| !v.is_null());

    match kind {
        "mcpToolCall" => {
            let server = str_field(item, "server").unwrap_or_default();
            let tool = str_field(item, "tool").unwrap_or_default();
            let name = match (server.is_empty(), tool.is_empty()) {
                (false, false) => format!("mcp__{server}__{tool}"),
                (true, false) => tool,
                (false, true) => server,
                (true, true) => "mcpToolCall".to_owned(),
            };
            let input = item
                .get("arguments")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            ItemInfo::Tool {
                id,
                name,
                input,
                is_error,
            }
        }
        "commandExecution" => {
            let input = item
                .get("command")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            ItemInfo::Tool {
                id,
                name: "commandExecution".to_owned(),
                input,
                is_error,
            }
        }
        "fileChange" => {
            let input = item
                .get("changes")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            ItemInfo::Tool {
                id,
                name: "fileChange".to_owned(),
                input,
                is_error,
            }
        }
        "webSearch" | "dynamicToolCall" => {
            let name = str_field(item, "tool").unwrap_or_else(|| kind.to_owned());
            let input = item
                .get("arguments")
                .or_else(|| item.get("query"))
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            ItemInfo::Tool {
                id,
                name,
                input,
                is_error,
            }
        }
        "agentMessage" => {
            let text = str_field(item, "text").unwrap_or_default();
            ItemInfo::AgentMessage { id, text }
        }
        _ => ItemInfo::Other,
    }
}

pub fn parse_thread_id(result: &Value) -> Option<String> {
    result
        .get("thread")
        .and_then(|t| str_field(t, "id"))
        .or_else(|| str_field(result, "threadId"))
        .filter(|s| !s.is_empty())
}

pub fn parse_turn_id(result: &Value) -> Option<String> {
    result
        .get("turn")
        .and_then(|t| str_field(t, "id"))
        .or_else(|| str_field(result, "turnId"))
        .filter(|s| !s.is_empty())
}

pub fn parse_usage_object(val: &Value) -> Option<Usage> {
    let obj = val.as_object()?;
    let input = u64_field(obj, &["inputTokens", "input_tokens"]);
    let output = u64_field(obj, &["outputTokens", "output_tokens"]);
    let cache_read = u64_field(
        obj,
        &[
            "cachedInputTokens",
            "cachedReadTokens",
            "cache_read_input_tokens",
        ],
    );
    let cache_write = u64_field(
        obj,
        &[
            "cacheWriteInputTokens",
            "cachedWriteTokens",
            "cache_creation_input_tokens",
        ],
    );
    if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
        return None;
    }
    Some(Usage {
        input_tokens: input.unwrap_or(0),
        output_tokens: output.unwrap_or(0),
        cache_read_input_tokens: cache_read.unwrap_or(0),
        cache_creation_input_tokens: cache_write.unwrap_or(0),
    })
}

fn u64_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

fn str_field(val: &Value, key: &str) -> Option<String> {
    val.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub fn initialize_request(id: u64, client_name: &str, client_version: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": client_name,
                "version": client_version,
            },
            "capabilities": {
                "experimentalApi": true,
            }
        }
    })
    .to_string()
}

pub fn initialized_notification() -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "initialized",
        "params": {}
    })
    .to_string()
}

pub fn thread_start_request(
    id: u64,
    cwd: &Path,
    model: Option<&str>,
    base_instructions: Option<&str>,
) -> String {
    let mut params = serde_json::Map::new();
    params.insert("cwd".into(), json!(cwd.to_string_lossy()));
    params.insert("sandbox".into(), json!("read-only"));
    params.insert("approvalPolicy".into(), json!("on-request"));
    if let Some(model) = model {
        params.insert("model".into(), json!(model));
    }
    if let Some(text) = base_instructions.filter(|s| !s.is_empty()) {
        params.insert("baseInstructions".into(), json!(text));
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "thread/start",
        "params": params,
    })
    .to_string()
}

pub fn thread_resume_request(
    id: u64,
    thread_id: &str,
    cwd: &Path,
    model: Option<&str>,
    base_instructions: Option<&str>,
) -> String {
    let mut params = serde_json::Map::new();
    params.insert("threadId".into(), json!(thread_id));
    params.insert("cwd".into(), json!(cwd.to_string_lossy()));
    params.insert("sandbox".into(), json!("read-only"));
    params.insert("approvalPolicy".into(), json!("on-request"));
    if let Some(model) = model {
        params.insert("model".into(), json!(model));
    }
    if let Some(text) = base_instructions.filter(|s| !s.is_empty()) {
        params.insert("baseInstructions".into(), json!(text));
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "thread/resume",
        "params": params,
    })
    .to_string()
}

pub fn turn_start_request(
    id: u64,
    thread_id: &str,
    text: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> String {
    let mut params = serde_json::Map::new();
    params.insert("threadId".into(), json!(thread_id));
    params.insert("input".into(), json!([{ "type": "text", "text": text }]));
    if let Some(model) = model {
        params.insert("model".into(), json!(model));
    }
    if let Some(effort) = effort {
        params.insert("effort".into(), json!(effort));
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "turn/start",
        "params": params,
    })
    .to_string()
}

pub fn turn_interrupt_request(id: u64, thread_id: &str, turn_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "turn/interrupt",
        "params": {
            "threadId": thread_id,
            "turnId": turn_id,
        }
    })
    .to_string()
}

pub fn elicitation_accept_response(id: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "action": "accept",
            "content": {},
        }
    })
    .to_string()
}

pub fn elicitation_decline_response(id: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "action": "decline",
        }
    })
    .to_string()
}

pub fn approval_decline_response(id: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "decision": "decline",
        }
    })
    .to_string()
}

pub fn method_not_found_response(id: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32601,
            "message": "method not found",
        }
    })
    .to_string()
}
