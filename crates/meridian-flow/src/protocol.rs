//! Exact Rust types for Meridian Flow's canonical `/api/runner/ws` v1 protocol.
//!
//! Mirrors `packages/contracts/src/runner/ws-protocol.ts` and
//! `packages/contracts/src/threads/turn.ts` byte-for-byte.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Number, Value};

pub const RUNNER_WS_PROTOCOL_VERSION: u8 = 1;
pub const RUNNER_WS_PATH: &str = "/api/runner/ws";
pub const RUNNER_WS_MACHINE_ID_PARAM: &str = "machineId";

/// Zero-sized marker that always serializes as `1` and only deserializes `1`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProtocolV1;

impl Serialize for ProtocolV1 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(RUNNER_WS_PROTOCOL_VERSION)
    }
}

impl<'de> Deserialize<'de> for ProtocolV1 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = u8::deserialize(deserializer)?;
        if v == RUNNER_WS_PROTOCOL_VERSION {
            Ok(ProtocolV1)
        } else {
            Err(serde::de::Error::custom(format!(
                "unsupported runner ws protocol version: {v}"
            )))
        }
    }
}

/// Zero-sized marker that always serializes as `"2.0"` and only deserializes `"2.0"`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JsonRpcVersion;

impl Serialize for JsonRpcVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("2.0")
    }
}

impl<'de> Deserialize<'de> for JsonRpcVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        if s == "2.0" {
            Ok(JsonRpcVersion)
        } else {
            Err(serde::de::Error::custom(format!(
                "expected jsonrpc 2.0, got {s}"
            )))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarmSessionState {
    Working,
    IdleWarm,
    IdleCold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarmSessionInfo {
    pub thread_id: String,
    pub session_id: String,
    pub state: WarmSessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_until: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    #[serde(
        rename = "modelNames",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub model_names: BTreeMap<String, String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallationInfo {
    pub machine_id: String,
    pub installation_id: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_version: Option<String>,
    pub capabilities: InstallationCapabilities,
    pub verified_isolation: bool,
    pub warm_sessions: Vec<WarmSessionInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveTurnRef {
    pub thread_id: String,
    pub turn_id: String,
    pub last_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFile {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBundle {
    pub slug: String,
    pub name: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<SkillFile>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    String(String),
    Number(Number),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: JsonRpcVersion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<JsonRpcId>,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: JsonRpcVersion,
    pub id: Option<JsonRpcId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn error(id: Option<JsonRpcId>, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JsonRpcVersion,
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerErrorDetail {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_long_tokens: Option<u64>,
}

pub type RunnerProviderOptions = BTreeMap<String, Map<String, Value>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerProviderError {
    pub status: Option<u16>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerErrorCode {
    NetworkError,
    RateLimited,
    ServerError,
    AuthError,
    InvalidRequest,
    ContentFiltered,
    ContextOverflow,
    ProviderError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerParseError {
    pub raw: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    StopSequence,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSessionRef {
    pub harness: String,
    pub session_id: String,
    pub through_turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerMediaReference {
    pub provider: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RunnerMediaSource {
    Url { url: String },
    Data { data: String },
    Reference { reference: RunnerMediaReference },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerTextPart {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<RunnerProviderOptions>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerMediaPart {
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_count: Option<u64>,
    pub source: RunnerMediaSource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerToolResultContentPart {
    Text {
        text: String,
        #[serde(
            rename = "providerOptions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        provider_options: Option<RunnerProviderOptions>,
    },
    Media {
        #[serde(rename = "mediaType")]
        media_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
        #[serde(rename = "pageCount", default, skip_serializing_if = "Option::is_none")]
        page_count: Option<u64>,
        source: RunnerMediaSource,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerContentPart {
    Text {
        text: String,
        #[serde(
            rename = "providerOptions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        provider_options: Option<RunnerProviderOptions>,
    },
    Media {
        #[serde(rename = "mediaType")]
        media_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filename: Option<String>,
        #[serde(rename = "pageCount", default, skip_serializing_if = "Option::is_none")]
        page_count: Option<u64>,
        source: RunnerMediaSource,
    },
    Reasoning {
        text: String,
        #[serde(
            rename = "providerOptions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        provider_options: Option<RunnerProviderOptions>,
    },
    ToolUse {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        #[serde(rename = "toolName")]
        tool_name: String,
        input: Map<String, Value>,
        #[serde(
            rename = "inputParseError",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        input_parse_error: Option<RunnerParseError>,
        #[serde(
            rename = "providerOptions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        provider_options: Option<RunnerProviderOptions>,
    },
    ToolResult {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        content: Vec<RunnerToolResultContentPart>,
        #[serde(rename = "isError", default, skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
        #[serde(
            rename = "providerOptions",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        provider_options: Option<RunnerProviderOptions>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments_parse_error: Option<RunnerParseError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerModelCallTiming {
    pub request_started_at: String,
    pub latency_ms: Option<u64>,
    pub time_to_first_token_ms: Option<u64>,
    pub generation_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerGenerateResult {
    pub content: Vec<RunnerContentPart>,
    pub tool_calls: Vec<RunnerToolCall>,
    pub finish_reason: Option<FinishReason>,
    pub usage: RunnerUsage,
    pub model: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metering_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usage_incomplete: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<RunnerModelCallTiming>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RunnerStreamEvent {
    #[serde(rename = "start")]
    Start { model: String, provider: String },
    #[serde(rename = "text.delta", rename_all = "camelCase")]
    TextDelta {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        part_index: Option<u64>,
    },
    #[serde(rename = "reasoning.delta", rename_all = "camelCase")]
    ReasoningDelta {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        part_index: Option<u64>,
    },
    #[serde(rename = "tool_call.delta", rename_all = "camelCase")]
    ToolCallDelta {
        id: String,
        name: String,
        arguments_delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        part_index: Option<u64>,
    },
    #[serde(rename = "usage")]
    Usage { usage: RunnerUsage },
    #[serde(rename = "end")]
    End { result: RunnerGenerateResult },
    #[serde(rename = "error", rename_all = "camelCase")]
    Error {
        code: RunnerErrorCode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<RunnerGenerateResult>,
        message: String,
        retryable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_error: Option<RunnerProviderError>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerPhase {
    Generating,
    Waiting,
    Compacting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunEndedStatus {
    Ok,
    Cancelled,
    Error,
    Suspended,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RunnerRuntimeEvent {
    #[serde(rename = "phase")]
    Phase { phase: RunnerPhase },
    #[serde(rename = "stream")]
    Stream { event: RunnerStreamEvent },
    #[serde(rename = "tool.start", rename_all = "camelCase")]
    ToolStart {
        call_id: String,
        name: String,
        input: Value,
    },
    #[serde(rename = "tool.end", rename_all = "camelCase")]
    ToolEnd {
        call_id: String,
        name: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<Map<String, Value>>,
    },
    #[serde(rename = "response.completed")]
    ResponseCompleted { response: RunnerGenerateResult },
    #[serde(rename = "turn.completed", rename_all = "camelCase")]
    TurnCompleted {
        turn_id: String,
        runner_kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_session_ref: Option<ExternalSessionRef>,
    },
    #[serde(rename = "run.ended", rename_all = "camelCase")]
    RunEnded {
        status: RunEndedStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finish_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<RunnerErrorDetail>,
    },
}

impl RunnerRuntimeEvent {
    pub fn is_terminal(&self) -> bool {
        matches!(self, RunnerRuntimeEvent::RunEnded { .. })
    }
}

/// Server → Runner frames (all carry `"v": 1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RunnerServerFrame {
    #[serde(rename = "hello.ack", rename_all = "camelCase")]
    HelloAck {
        v: ProtocolV1,
        server_time: String,
        heartbeat_ms: u64,
        active_turn_cursors: BTreeMap<String, u64>,
        terminal_turn_ids: Vec<String>,
    },
    #[serde(rename = "session.open", rename_all = "camelCase")]
    SessionOpen {
        v: ProtocolV1,
        req_id: String,
        thread_id: String,
        space_slug: String,
        harness: String,
        cwd_key: String,
        agent_prompt: String,
        skills: Vec<SkillBundle>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_session_id: Option<String>,
    },
    #[serde(rename = "session.prompt", rename_all = "camelCase")]
    SessionPrompt {
        v: ProtocolV1,
        req_id: String,
        thread_id: String,
        turn_id: String,
        execution_id: String,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prior_conversation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
    },
    #[serde(rename = "session.cancel", rename_all = "camelCase")]
    SessionCancel {
        v: ProtocolV1,
        req_id: String,
        thread_id: String,
        turn_id: String,
        reason: String,
    },
    #[serde(rename = "mcp.response", rename_all = "camelCase")]
    McpResponse {
        v: ProtocolV1,
        req_id: String,
        thread_id: String,
        turn_id: String,
        payload: JsonRpcResponse,
    },
    #[serde(rename = "seq.ack", rename_all = "camelCase")]
    SeqAck {
        v: ProtocolV1,
        turn_id: String,
        acked_seq: u64,
    },
}

/// Runner → Server frames (all carry `"v": 1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RunnerClientFrame {
    #[serde(rename = "register", rename_all = "camelCase")]
    Register {
        v: ProtocolV1,
        machine_id: String,
        machine_name: String,
        runner_version: String,
        os: String,
        installations: Vec<InstallationInfo>,
        active_turns: Vec<ActiveTurnRef>,
    },
    #[serde(rename = "ack", rename_all = "camelCase")]
    Ack {
        v: ProtocolV1,
        req_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<RunnerErrorDetail>,
    },
    #[serde(rename = "event", rename_all = "camelCase")]
    Event {
        v: ProtocolV1,
        thread_id: String,
        turn_id: String,
        seq: u64,
        event: Box<RunnerRuntimeEvent>,
    },
    #[serde(rename = "mcp.request", rename_all = "camelCase")]
    McpRequest {
        v: ProtocolV1,
        req_id: String,
        thread_id: String,
        turn_id: String,
        call_id: String,
        payload: JsonRpcRequest,
    },
    #[serde(rename = "heartbeat", rename_all = "camelCase")]
    Heartbeat {
        v: ProtocolV1,
        active_turns: Vec<ActiveTurnRef>,
        warm_sessions: Vec<WarmSessionInfo>,
    },
    #[serde(rename = "session.error", rename_all = "camelCase")]
    SessionError {
        v: ProtocolV1,
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        code: String,
        message: String,
        recoverable: bool,
    },
}

impl RunnerClientFrame {
    pub fn ack_ok(req_id: impl Into<String>) -> Self {
        Self::Ack {
            v: ProtocolV1,
            req_id: req_id.into(),
            ok: true,
            error: None,
        }
    }

    pub fn ack_err(
        req_id: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Ack {
            v: ProtocolV1,
            req_id: req_id.into(),
            ok: false,
            error: Some(RunnerErrorDetail {
                code: code.into(),
                message: message.into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn server_frames_match_ws_protocol_ts_json() {
        let frames = vec![
            (
                json!({
                    "v": 1,
                    "type": "hello.ack",
                    "serverTime": "2026-12-20T12:00:00Z",
                    "heartbeatMs": 15000,
                    "activeTurnCursors": { "turn_1": 42 },
                    "terminalTurnIds": ["turn_0"]
                }),
                RunnerServerFrame::HelloAck {
                    v: ProtocolV1,
                    server_time: "2026-12-20T12:00:00Z".into(),
                    heartbeat_ms: 15000,
                    active_turn_cursors: BTreeMap::from([("turn_1".into(), 42)]),
                    terminal_turn_ids: vec!["turn_0".into()],
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "session.open",
                    "reqId": "req_1",
                    "threadId": "thr_1",
                    "spaceSlug": "my-novel",
                    "harness": "claude",
                    "cwdKey": "cwd_abc",
                    "agentPrompt": "You are an editor.",
                    "skills": [{
                        "slug": "prose",
                        "name": "Prose",
                        "content": "# Prose",
                        "files": [{ "path": "notes.md", "content": "hi" }]
                    }],
                    "resumeSessionId": "sess_prev"
                }),
                RunnerServerFrame::SessionOpen {
                    v: ProtocolV1,
                    req_id: "req_1".into(),
                    thread_id: "thr_1".into(),
                    space_slug: "my-novel".into(),
                    harness: "claude".into(),
                    cwd_key: "cwd_abc".into(),
                    agent_prompt: "You are an editor.".into(),
                    skills: vec![SkillBundle {
                        slug: "prose".into(),
                        name: "Prose".into(),
                        content: "# Prose".into(),
                        files: Some(vec![SkillFile {
                            path: "notes.md".into(),
                            content: "hi".into(),
                        }]),
                    }],
                    resume_session_id: Some("sess_prev".into()),
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "session.prompt",
                    "reqId": "req_2",
                    "threadId": "thr_1",
                    "turnId": "turn_1",
                    "executionId": "exec_1",
                    "prompt": "Write chapter 1",
                    "priorConversation": "<prior>...</prior>",
                    "model": "claude-sonnet-4-5",
                    "effort": "high"
                }),
                RunnerServerFrame::SessionPrompt {
                    v: ProtocolV1,
                    req_id: "req_2".into(),
                    thread_id: "thr_1".into(),
                    turn_id: "turn_1".into(),
                    execution_id: "exec_1".into(),
                    prompt: "Write chapter 1".into(),
                    prior_conversation: Some("<prior>...</prior>".into()),
                    model: Some("claude-sonnet-4-5".into()),
                    effort: Some("high".into()),
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "session.cancel",
                    "reqId": "req_3",
                    "threadId": "thr_1",
                    "turnId": "turn_1",
                    "reason": "user_stopped"
                }),
                RunnerServerFrame::SessionCancel {
                    v: ProtocolV1,
                    req_id: "req_3".into(),
                    thread_id: "thr_1".into(),
                    turn_id: "turn_1".into(),
                    reason: "user_stopped".into(),
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "mcp.response",
                    "reqId": "req_4",
                    "threadId": "thr_1",
                    "turnId": "turn_1",
                    "payload": {
                        "jsonrpc": "2.0",
                        "id": 7,
                        "result": { "tools": [] }
                    }
                }),
                RunnerServerFrame::McpResponse {
                    v: ProtocolV1,
                    req_id: "req_4".into(),
                    thread_id: "thr_1".into(),
                    turn_id: "turn_1".into(),
                    payload: JsonRpcResponse {
                        jsonrpc: JsonRpcVersion,
                        id: Some(JsonRpcId::Number(7.into())),
                        result: Some(json!({ "tools": [] })),
                        error: None,
                    },
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "seq.ack",
                    "turnId": "turn_1",
                    "ackedSeq": 12
                }),
                RunnerServerFrame::SeqAck {
                    v: ProtocolV1,
                    turn_id: "turn_1".into(),
                    acked_seq: 12,
                },
            ),
        ];

        for (expected_json, frame) in frames {
            let parsed: RunnerServerFrame = serde_json::from_value(expected_json.clone()).unwrap();
            assert_eq!(parsed, frame);
            let serialized = serde_json::to_value(&frame).unwrap();
            assert_eq!(serialized, expected_json);
        }
    }

    #[test]
    fn client_frames_and_runtime_events_match_ws_protocol_ts_json() {
        let client_frames = vec![
            (
                json!({
                    "v": 1,
                    "type": "register",
                    "machineId": "mach_1",
                    "machineName": "MacBook",
                    "runnerVersion": "0.1.0",
                    "os": "macos",
                    "installations": [{
                        "machineId": "mach_1",
                        "installationId": "inst_1",
                        "harness": "claude",
                        "binaryVersion": "2.1.353",
                        "capabilities": { "streaming": true, "resume": true, "mcp": true },
                        "verifiedIsolation": true,
                        "warmSessions": [{
                            "threadId": "thr_1",
                            "sessionId": "sess_1",
                            "state": "idle_warm",
                            "warmUntil": "2026-12-20T12:05:00Z"
                        }]
                    }],
                    "activeTurns": [{ "threadId": "thr_1", "turnId": "turn_1", "lastSeq": 5 }]
                }),
                RunnerClientFrame::Register {
                    v: ProtocolV1,
                    machine_id: "mach_1".into(),
                    machine_name: "MacBook".into(),
                    runner_version: "0.1.0".into(),
                    os: "macos".into(),
                    installations: vec![InstallationInfo {
                        machine_id: "mach_1".into(),
                        installation_id: "inst_1".into(),
                        harness: "claude".into(),
                        binary_version: Some("2.1.353".into()),
                        capabilities: InstallationCapabilities {
                            streaming: Some(true),
                            resume: Some(true),
                            steer: None,
                            mcp: Some(true),
                            models: None,
                            model_names: BTreeMap::new(),
                            extra: BTreeMap::new(),
                        },
                        verified_isolation: true,
                        warm_sessions: vec![WarmSessionInfo {
                            thread_id: "thr_1".into(),
                            session_id: "sess_1".into(),
                            state: WarmSessionState::IdleWarm,
                            warm_until: Some("2026-12-20T12:05:00Z".into()),
                        }],
                    }],
                    active_turns: vec![ActiveTurnRef {
                        thread_id: "thr_1".into(),
                        turn_id: "turn_1".into(),
                        last_seq: 5,
                    }],
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "ack",
                    "reqId": "req_1",
                    "ok": true
                }),
                RunnerClientFrame::ack_ok("req_1"),
            ),
            (
                json!({
                    "v": 1,
                    "type": "mcp.request",
                    "reqId": "req_mcp_1",
                    "threadId": "thr_1",
                    "turnId": "turn_1",
                    "callId": "turn_1:1",
                    "payload": {
                        "jsonrpc": "2.0",
                        "id": "call-1",
                        "method": "tools/list",
                        "params": {}
                    }
                }),
                RunnerClientFrame::McpRequest {
                    v: ProtocolV1,
                    req_id: "req_mcp_1".into(),
                    thread_id: "thr_1".into(),
                    turn_id: "turn_1".into(),
                    call_id: "turn_1:1".into(),
                    payload: JsonRpcRequest {
                        jsonrpc: JsonRpcVersion,
                        id: Some(JsonRpcId::String("call-1".into())),
                        method: "tools/list".into(),
                        params: Some(Map::new()),
                    },
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "heartbeat",
                    "activeTurns": [],
                    "warmSessions": [{
                        "threadId": "thr_1",
                        "sessionId": "sess_1",
                        "state": "working"
                    }]
                }),
                RunnerClientFrame::Heartbeat {
                    v: ProtocolV1,
                    active_turns: vec![],
                    warm_sessions: vec![WarmSessionInfo {
                        thread_id: "thr_1".into(),
                        session_id: "sess_1".into(),
                        state: WarmSessionState::Working,
                        warm_until: None,
                    }],
                },
            ),
            (
                json!({
                    "v": 1,
                    "type": "session.error",
                    "threadId": "thr_1",
                    "turnId": "turn_1",
                    "code": "cli_missing",
                    "message": "claude not found",
                    "recoverable": true
                }),
                RunnerClientFrame::SessionError {
                    v: ProtocolV1,
                    thread_id: "thr_1".into(),
                    turn_id: Some("turn_1".into()),
                    code: "cli_missing".into(),
                    message: "claude not found".into(),
                    recoverable: true,
                },
            ),
        ];

        for (expected_json, frame) in client_frames {
            let parsed: RunnerClientFrame = serde_json::from_value(expected_json.clone()).unwrap();
            assert_eq!(parsed, frame);
            let serialized = serde_json::to_value(&frame).unwrap();
            assert_eq!(serialized, expected_json);
        }

        // Runtime events
        let events = vec![
            (
                json!({ "type": "phase", "phase": "generating" }),
                RunnerRuntimeEvent::Phase {
                    phase: RunnerPhase::Generating,
                },
            ),
            (
                json!({ "type": "stream", "event": { "type": "start", "model": "claude-sonnet-4-5", "provider": "anthropic" } }),
                RunnerRuntimeEvent::Stream {
                    event: RunnerStreamEvent::Start {
                        model: "claude-sonnet-4-5".into(),
                        provider: "anthropic".into(),
                    },
                },
            ),
            (
                json!({ "type": "stream", "event": { "type": "text.delta", "text": "Hello", "partIndex": 0 } }),
                RunnerRuntimeEvent::Stream {
                    event: RunnerStreamEvent::TextDelta {
                        text: "Hello".into(),
                        part_index: Some(0),
                    },
                },
            ),
            (
                json!({ "type": "stream", "event": { "type": "reasoning.delta", "text": "Thinking..." } }),
                RunnerRuntimeEvent::Stream {
                    event: RunnerStreamEvent::ReasoningDelta {
                        text: "Thinking...".into(),
                        part_index: None,
                    },
                },
            ),
            (
                json!({
                    "type": "stream",
                    "event": {
                        "type": "tool_call.delta",
                        "id": "tc_1",
                        "name": "edit_draft",
                        "argumentsDelta": "{\"a\":1}"
                    }
                }),
                RunnerRuntimeEvent::Stream {
                    event: RunnerStreamEvent::ToolCallDelta {
                        id: "tc_1".into(),
                        name: "edit_draft".into(),
                        arguments_delta: "{\"a\":1}".into(),
                        part_index: None,
                    },
                },
            ),
            (
                json!({
                    "type": "stream",
                    "event": {
                        "type": "usage",
                        "usage": { "inputTokens": 100, "outputTokens": 50, "cacheReadTokens": 20 }
                    }
                }),
                RunnerRuntimeEvent::Stream {
                    event: RunnerStreamEvent::Usage {
                        usage: RunnerUsage {
                            input_tokens: 100,
                            output_tokens: 50,
                            cache_read_tokens: Some(20),
                            ..Default::default()
                        },
                    },
                },
            ),
            (
                json!({
                    "type": "tool.start",
                    "callId": "turn_1:1",
                    "name": "edit_draft",
                    "input": { "text": "hi" }
                }),
                RunnerRuntimeEvent::ToolStart {
                    call_id: "turn_1:1".into(),
                    name: "edit_draft".into(),
                    input: json!({ "text": "hi" }),
                },
            ),
            (
                json!({
                    "type": "tool.end",
                    "callId": "turn_1:1",
                    "name": "edit_draft",
                    "isError": false,
                    "summary": "Edited"
                }),
                RunnerRuntimeEvent::ToolEnd {
                    call_id: "turn_1:1".into(),
                    name: "edit_draft".into(),
                    is_error: false,
                    summary: Some("Edited".into()),
                    meta: None,
                },
            ),
            (
                json!({
                    "type": "response.completed",
                    "response": {
                        "content": [{ "type": "text", "text": "Hello world" }],
                        "toolCalls": [],
                        "finishReason": "end_turn",
                        "usage": { "inputTokens": 10, "outputTokens": 5 },
                        "model": "claude-sonnet-4-5",
                        "provider": "anthropic"
                    }
                }),
                RunnerRuntimeEvent::ResponseCompleted {
                    response: RunnerGenerateResult {
                        content: vec![RunnerContentPart::Text {
                            text: "Hello world".into(),
                            provider_options: None,
                        }],
                        tool_calls: vec![],
                        finish_reason: Some(FinishReason::EndTurn),
                        usage: RunnerUsage {
                            input_tokens: 10,
                            output_tokens: 5,
                            ..Default::default()
                        },
                        model: "claude-sonnet-4-5".into(),
                        provider: "anthropic".into(),
                        metering_status: None,
                        output_usage_incomplete: None,
                        timing: None,
                    },
                },
            ),
            (
                json!({
                    "type": "turn.completed",
                    "turnId": "turn_1",
                    "runnerKind": "claude",
                    "externalSessionRef": {
                        "harness": "claude",
                        "sessionId": "sess_1",
                        "throughTurnId": "turn_1",
                        "machineId": "mach_1",
                        "installationId": "inst_1"
                    }
                }),
                RunnerRuntimeEvent::TurnCompleted {
                    turn_id: "turn_1".into(),
                    runner_kind: "claude".into(),
                    external_session_ref: Some(ExternalSessionRef {
                        harness: "claude".into(),
                        session_id: "sess_1".into(),
                        through_turn_id: "turn_1".into(),
                        machine_id: Some("mach_1".into()),
                        installation_id: Some("inst_1".into()),
                    }),
                },
            ),
            (
                json!({
                    "type": "run.ended",
                    "status": "ok",
                    "finishReason": "end_turn"
                }),
                RunnerRuntimeEvent::RunEnded {
                    status: RunEndedStatus::Ok,
                    finish_reason: Some("end_turn".into()),
                    error: None,
                },
            ),
        ];

        for (expected_json, ev) in events {
            let parsed: RunnerRuntimeEvent = serde_json::from_value(expected_json.clone()).unwrap();
            assert_eq!(parsed, ev);
            let serialized = serde_json::to_value(&ev).unwrap();
            assert_eq!(serialized, expected_json);
        }
    }

    #[test]
    fn jsonrpc_response_serializes_null_id() {
        let resp = JsonRpcResponse::error(None, -32601, "Method not found");
        let val = serde_json::to_value(&resp).unwrap();
        assert_eq!(
            val,
            json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32601, "message": "Method not found" }
            })
        );
    }

    #[test]
    fn rejects_invalid_protocol_version() {
        let bad = json!({ "v": 2, "type": "seq.ack", "turnId": "t", "ackedSeq": 1 });
        assert!(serde_json::from_value::<RunnerServerFrame>(bad).is_err());
    }

    #[test]
    fn installation_capabilities_model_names_omitted_when_empty_and_serialized_when_present() {
        let empty = InstallationCapabilities {
            streaming: Some(true),
            models: Some(vec!["qwen2.5:32b".into()]),
            ..Default::default()
        };
        let empty_val = serde_json::to_value(&empty).unwrap();
        assert_eq!(
            empty_val,
            json!({
                "streaming": true,
                "models": ["qwen2.5:32b"]
            })
        );
        assert!(empty_val.get("modelNames").is_none());

        let populated = InstallationCapabilities {
            streaming: Some(true),
            models: Some(vec!["qwen2.5:32b".into()]),
            model_names: BTreeMap::from([("qwen2.5:32b".into(), "Qwen 32B".into())]),
            ..Default::default()
        };
        let pop_val = serde_json::to_value(&populated).unwrap();
        assert_eq!(
            pop_val,
            json!({
                "streaming": true,
                "models": ["qwen2.5:32b"],
                "modelNames": {
                    "qwen2.5:32b": "Qwen 32B"
                }
            })
        );
        let roundtrip: InstallationCapabilities = serde_json::from_value(pop_val).unwrap();
        assert_eq!(roundtrip, populated);
    }
}
