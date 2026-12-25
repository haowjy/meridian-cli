use std::path::Path;

use serde_json::{Value, json};

use super::CodexMcpServer;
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

/// Asks for the settings Codex resolves for `cwd`: the user's own, and the project's.
pub fn config_read_request(id: u64, cwd: &Path) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "config/read",
        "params": { "cwd": cwd.to_string_lossy(), "excludeOrigins": true },
    })
    .to_string()
}

/// The MCP servers named in a `config/read` result, or `None` when it carries no config.
pub fn parse_configured_mcp_servers(result: &Value) -> Option<Vec<String>> {
    let config = result.get("config")?.as_object()?;
    match config.get("mcp_servers") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(servers) => Some(servers.as_object()?.keys().cloned().collect()),
    }
}

/// What `thread/start` and `thread/resume` both set.
#[derive(Debug, Clone, Copy)]
pub struct ThreadSettings<'a> {
    pub cwd: &'a Path,
    pub model: Option<&'a str>,
    pub base_instructions: Option<&'a str>,
    pub mcp_servers: &'a [CodexMcpServer],
    pub disabled_mcp_servers: &'a [String],
    pub lockdown: bool,
}

impl ThreadSettings<'_> {
    fn params(&self) -> serde_json::Map<String, Value> {
        let mut params = serde_json::Map::new();
        params.insert("cwd".into(), json!(self.cwd.to_string_lossy()));
        if self.lockdown {
            // A resumed thread otherwise keeps the values it was saved with.
            params.insert("sandbox".into(), json!("read-only"));
            params.insert("approvalPolicy".into(), json!("on-request"));
            params.insert("approvalsReviewer".into(), json!("user"));
        }
        // One table for both: it replaces any `-c mcp_servers.*` launch flag, and a dotted
        // key can't address a server whose name has a dot.
        let disabled = self
            .disabled_mcp_servers
            .iter()
            .map(|name| (name.clone(), json!({ "enabled": false })));
        let given = self.mcp_servers.iter().map(|s| {
            let definition = json!({ "command": s.command, "args": s.args });
            (s.name.clone(), definition)
        });
        let servers: serde_json::Map<String, Value> = disabled.chain(given).collect();
        if !servers.is_empty() {
            params.insert("config".into(), json!({ "mcp_servers": servers }));
        }
        if let Some(model) = self.model {
            params.insert("model".into(), json!(model));
        }
        if let Some(text) = self.base_instructions.filter(|s| !s.is_empty()) {
            params.insert("baseInstructions".into(), json!(text));
        }
        params
    }
}

pub fn thread_start_request(id: u64, settings: ThreadSettings<'_>) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "thread/start",
        "params": settings.params(),
    })
    .to_string()
}

pub fn thread_resume_request(id: u64, thread_id: &str, settings: ThreadSettings<'_>) -> String {
    let mut params = settings.params();
    params.insert("threadId".into(), json!(thread_id));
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
    lockdown: bool,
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
    if lockdown {
        // With no environment Codex has nowhere to run a command or apply a patch, so an
        // `allow` rule in the user's `rules/` has nothing to let through.
        params.insert("environments".into(), json!([]));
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
