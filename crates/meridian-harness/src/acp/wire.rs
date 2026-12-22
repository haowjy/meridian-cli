use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde_json::{Value, json};

use super::AcpMcpServer;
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
    PermissionRequest(PermissionRequest),
    MalformedPermissionRequest { id: Value },
    SessionUpdate(SessionUpdate),
    OtherRequest { id: Value, method: String },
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
pub struct PermissionRequest {
    pub id: Value,
    pub tool_call: PermissionToolCall,
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionToolCall {
    pub tool_call_id: String,
    pub name: String,
    pub args: Value,
    pub raw_input: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    pub option_id: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionUpdate {
    AgentMessageChunk {
        text: String,
    },
    AgentThoughtChunk {
        text: String,
    },
    ToolCall {
        tool_call_id: String,
        name: String,
        input: Value,
    },
    ToolCallUpdate {
        tool_call_id: String,
        status: String,
    },
    UsageUpdate {
        usage: Option<Usage>,
    },
    Ignored,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InitializeResult {
    pub load_session: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionCreatedResult {
    pub session_id: Option<String>,
    pub config_options: Vec<ConfigOption>,
    pub models: Vec<String>,
    pub model_names: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub category: Option<String>,
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptResult {
    pub stop_reason: Option<String>,
    pub usage: Option<Usage>,
}

/// Strict MCP permission policy:
/// allows ONLY MCP tool calls targeting a server in `allowed_servers`:
/// - `call_mcp_tool` whose `ServerName` (in `args` or `rawInput`) matches an entry `s`
///   either exactly (`server_name == s`) or with an 8-lowercase-hex suffix (`{s}_<8hex>`), OR
/// - `mcp__{s}__*`.
///
/// Denies every native tool and every other MCP server.
pub fn is_mcp_tool_allowed(tool_call: &PermissionToolCall, allowed_servers: &[String]) -> bool {
    if allowed_servers.is_empty() {
        return false;
    }
    if let Some(after_mcp) = tool_call.name.strip_prefix("mcp__") {
        return allowed_servers.iter().any(|s| {
            !s.is_empty()
                && after_mcp
                    .strip_prefix(s.as_str())
                    .is_some_and(|rest| rest.starts_with("__"))
        });
    }
    if tool_call.name == "call_mcp_tool" {
        let Some(server_name) = tool_call
            .args
            .get("ServerName")
            .or_else(|| tool_call.raw_input.get("ServerName"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        return allowed_servers.iter().any(|s| {
            !s.is_empty()
                && (server_name == s
                    || server_name
                        .strip_prefix(s.as_str())
                        .and_then(|rest| rest.strip_prefix('_'))
                        .is_some_and(|hex| {
                            hex.len() == 8
                                && hex
                                    .bytes()
                                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                        }))
        });
    }
    false
}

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
        (Some("session/request_permission"), Some(id)) => {
            let Some(params) = obj.get("params").and_then(Value::as_object) else {
                return Parsed::Line(IncomingMessage::MalformedPermissionRequest { id });
            };
            let Some(tool_call_val) = params.get("toolCall").filter(|v| v.is_object()) else {
                return Parsed::Line(IncomingMessage::MalformedPermissionRequest { id });
            };
            let tool_call = PermissionToolCall {
                tool_call_id: str_field(tool_call_val, "toolCallId").unwrap_or_default(),
                name: str_field(tool_call_val, "name").unwrap_or_default(),
                args: tool_call_val.get("args").cloned().unwrap_or(Value::Null),
                raw_input: tool_call_val
                    .get("rawInput")
                    .cloned()
                    .unwrap_or(Value::Null),
            };
            let options = params
                .get("options")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|opt| {
                            let option_id = str_field(opt, "optionId")?;
                            let kind = str_field(opt, "kind").unwrap_or_default();
                            Some(PermissionOption { option_id, kind })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Parsed::Line(IncomingMessage::PermissionRequest(PermissionRequest {
                id,
                tool_call,
                options,
            }))
        }
        (Some(method), Some(id)) => Parsed::Line(IncomingMessage::OtherRequest {
            id,
            method: method.to_owned(),
        }),
        (Some("session/update"), None) => {
            let Some(update) = obj.get("params").and_then(|p| p.get("update")) else {
                return Parsed::Line(IncomingMessage::SessionUpdate(SessionUpdate::Ignored));
            };
            Parsed::Line(IncomingMessage::SessionUpdate(parse_session_update(update)))
        }
        (Some(_), None) => Parsed::Line(IncomingMessage::OtherNotification),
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

fn parse_session_update(update: &Value) -> SessionUpdate {
    let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
        return SessionUpdate::Ignored;
    };
    match kind {
        "agent_message_chunk" => match extract_text_content(update) {
            Some(text) => SessionUpdate::AgentMessageChunk { text },
            None => SessionUpdate::Ignored,
        },
        "agent_thought_chunk" => match extract_text_content(update) {
            Some(text) => SessionUpdate::AgentThoughtChunk { text },
            None => SessionUpdate::Ignored,
        },
        "tool_call" => {
            let tool_call_id = str_field(update, "toolCallId").unwrap_or_default();
            let name = str_field(update, "name")
                .filter(|s| !s.is_empty())
                .or_else(|| str_field(update, "title").filter(|s| !s.is_empty()))
                .unwrap_or_else(|| "tool".to_owned());
            let input = update
                .get("rawInput")
                .filter(|v| !v.is_null())
                .or_else(|| update.get("args").filter(|v| !v.is_null()))
                .cloned()
                .unwrap_or_else(|| json!({}));
            SessionUpdate::ToolCall {
                tool_call_id,
                name,
                input,
            }
        }
        "tool_call_update" => {
            let tool_call_id = str_field(update, "toolCallId").unwrap_or_default();
            let status = str_field(update, "status").unwrap_or_default();
            SessionUpdate::ToolCallUpdate {
                tool_call_id,
                status,
            }
        }
        "usage_update" => {
            let usage = update
                .get("usage")
                .and_then(parse_usage_object)
                .or_else(|| extract_meta_turn_usage(update));
            SessionUpdate::UsageUpdate { usage }
        }
        _ => SessionUpdate::Ignored,
    }
}

fn extract_text_content(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    if content.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    content
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn extract_meta_turn_usage(update: &Value) -> Option<Usage> {
    let meta = update.get("_meta")?.as_object()?;
    for vendor_val in meta.values() {
        if let Some(turn_usage) = vendor_val.get("turnUsage")
            && let Some(usage) = parse_usage_object(turn_usage)
        {
            return Some(usage);
        }
    }
    None
}

pub fn parse_initialize_result(result: &Value) -> InitializeResult {
    let caps = result
        .get("agentCapabilities")
        .or_else(|| result.get("agent_capabilities"));
    let load_session = caps.is_some_and(|c| {
        let direct = c
            .get("loadSession")
            .or_else(|| c.get("load_session"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let nested = c
            .get("sessionCapabilities")
            .or_else(|| c.get("session_capabilities"))
            .and_then(|sc| sc.get("load"))
            .is_some_and(|v| !v.is_null());
        direct || nested
    });
    InitializeResult { load_session }
}

pub fn parse_session_created_result(result: &Value) -> SessionCreatedResult {
    let session_id = result
        .get("sessionId")
        .or_else(|| result.get("session_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut models = Vec::new();
    let mut model_names = BTreeMap::new();

    let raw_config_options = result
        .get("configOptions")
        .or_else(|| result.get("config_options"))
        .and_then(Value::as_array);

    let config_options = raw_config_options
        .map(|arr| {
            arr.iter()
                .filter_map(|opt| {
                    let id = str_field(opt, "id")?;
                    let category = str_field(opt, "category");
                    let raw_vals = opt.get("options").and_then(Value::as_array);
                    let options = raw_vals
                        .map(|vals| {
                            vals.iter()
                                .filter_map(|v| str_field(v, "value"))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();

                    if models.is_empty()
                        && (category.as_deref() == Some("model") || id == "model")
                        && let Some(vals) = raw_vals
                    {
                        let mut seen = HashSet::new();
                        for v in vals {
                            let Some(model_id) = v
                                .get("value")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            else {
                                continue;
                            };
                            if seen.insert(model_id.to_owned()) {
                                models.push(model_id.to_owned());
                                if let Some(name) = v
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    model_names.insert(model_id.to_owned(), name.to_owned());
                                }
                            }
                        }
                    }

                    Some(ConfigOption {
                        id,
                        category,
                        options,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    if models.is_empty()
        && let Some(available) = result
            .get("models")
            .and_then(|m| {
                m.get("availableModels")
                    .or_else(|| m.get("available_models"))
            })
            .and_then(Value::as_array)
    {
        let mut seen = HashSet::new();
        for item in available {
            let Some(model_id) = item
                .get("modelId")
                .or_else(|| item.get("model_id"))
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if seen.insert(model_id.to_owned()) {
                models.push(model_id.to_owned());
                if let Some(name) = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    model_names.insert(model_id.to_owned(), name.to_owned());
                }
            }
        }
    }

    SessionCreatedResult {
        session_id,
        config_options,
        models,
        model_names,
    }
}

pub fn parse_prompt_result(result: &Value) -> PromptResult {
    let stop_reason = result
        .get("stopReason")
        .or_else(|| result.get("stop_reason"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let usage = result.get("usage").and_then(parse_usage_object);
    PromptResult { stop_reason, usage }
}

pub fn parse_usage_object(val: &Value) -> Option<Usage> {
    let obj = val.as_object()?;
    let input = u64_field(obj, &["inputTokens", "input_tokens"]);
    let output = u64_field(obj, &["outputTokens", "output_tokens"]);
    let cache_read = u64_field(obj, &["cachedReadTokens", "cache_read_input_tokens"]);
    let cache_write = u64_field(obj, &["cachedWriteTokens", "cache_creation_input_tokens"]);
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
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": false,
                    "writeTextFile": false,
                },
                "terminal": false,
            },
            "clientInfo": {
                "name": client_name,
                "version": client_version,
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

pub fn session_new_request(
    id: u64,
    cwd: &Path,
    mcp_servers: &[AcpMcpServer],
    meta: Option<&Value>,
) -> String {
    session_open_request(id, "session/new", None, cwd, mcp_servers, meta)
}

pub fn session_load_request(
    id: u64,
    session_id: &str,
    cwd: &Path,
    mcp_servers: &[AcpMcpServer],
    meta: Option<&Value>,
) -> String {
    session_open_request(id, "session/load", Some(session_id), cwd, mcp_servers, meta)
}

fn session_open_request(
    id: u64,
    method: &str,
    session_id: Option<&str>,
    cwd: &Path,
    mcp_servers: &[AcpMcpServer],
    meta: Option<&Value>,
) -> String {
    let mut params = serde_json::Map::new();
    if let Some(session_id) = session_id {
        params.insert("sessionId".into(), json!(session_id));
    }
    params.insert("cwd".into(), json!(cwd.to_string_lossy()));
    params.insert("mcpServers".into(), json!(mcp_servers));
    if let Some(meta) = meta.filter(|v| !v.is_null()) {
        params.insert("_meta".into(), meta.clone());
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string()
}

pub fn session_set_config_option_request(
    id: u64,
    session_id: &str,
    config_id: &str,
    value: &str,
) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_config_option",
        "params": {
            "sessionId": session_id,
            "configId": config_id,
            "value": value,
        }
    })
    .to_string()
}

pub fn session_prompt_request(id: u64, session_id: &str, text: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [
                { "type": "text", "text": text }
            ]
        }
    })
    .to_string()
}

pub fn session_cancel_notification(session_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": {
            "sessionId": session_id,
        }
    })
    .to_string()
}

pub fn permission_selected_response(id: &Value, option_id: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "outcome": {
                "outcome": "selected",
                "optionId": option_id,
            }
        }
    })
    .to_string()
}

pub fn permission_cancelled_response(id: &Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "outcome": {
                "outcome": "cancelled",
            }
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
