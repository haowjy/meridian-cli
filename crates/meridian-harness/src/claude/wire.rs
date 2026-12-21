use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use crate::{Decision, Usage};

pub enum Parsed<T> {
    Line(T),
    /// Valid JSON of a shape not understood.
    Unknown,
    Malformed,
}

pub fn parse<'a, T: Deserialize<'a>>(line: &'a str) -> Parsed<T> {
    match serde_json::from_str(line) {
        Ok(parsed) => Parsed::Line(parsed),
        Err(error) if error.is_data() => Parsed::Unknown,
        Err(_) => Parsed::Malformed,
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutLine {
    System(System),
    StreamEvent(StreamEvent),
    Assistant(Assistant),
    User(User),
    Result(ResultLine),
    CommandLifecycle(CommandLifecycle),
    ControlRequest(ControlRequest),
    ControlCancelRequest(ControlCancelRequest),
    ControlResponse(ControlResponse),
    RateLimitEvent,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub struct System {
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Deserialize)]
pub struct StreamEvent {
    pub event: StreamEventBody,
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEventBody {
    MessageStart {
        #[serde(default)]
        message: Option<StreamMessageStart>,
    },
    ContentBlockStart,
    ContentBlockDelta {
        delta: StreamDelta,
    },
    ContentBlockStop,
    MessageDelta {
        #[serde(default)]
        usage: Option<WireUsage>,
    },
    MessageStop,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub struct StreamMessageStart {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub usage: WireUsage,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamDelta {
    TextDelta {
        #[serde(default)]
        text: String,
    },
    ThinkingDelta {
        #[serde(default)]
        thinking: String,
    },
    InputJsonDelta,
    SignatureDelta,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub struct Assistant {
    pub message: AssistantMessage,
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
}

#[derive(Deserialize)]
pub struct AssistantMessage {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub content: Vec<Block>,
    #[serde(default)]
    pub usage: WireUsage,
}

#[derive(Deserialize)]
pub struct User {
    pub message: UserMessage,
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
}

#[derive(Deserialize)]
pub struct UserMessage {
    #[serde(default)]
    pub content: Option<Content>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum Content {
    Blocks(Vec<Block>),
    /// A plain string: a prompt, never a tool result.
    Other(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    ToolUse {
        id: String,
        name: String,
        #[serde(default)]
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        #[serde(default)]
        is_error: Option<bool>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct WireUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

impl From<WireUsage> for Usage {
    fn from(usage: WireUsage) -> Self {
        Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
        }
    }
}

#[derive(Deserialize)]
pub struct ResultLine {
    // Fields whose absence is usable stay optional/defaulted so a changed Claude shape
    // does not discard the entire line.
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub terminal_reason: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub usage: WireUsage,
    /// Cost since the previous result, per model. `total_cost_usd` is not used: it is
    /// cumulative over the native session and carries across `--resume`.
    #[serde(default)]
    pub model_usage_since_last_result: Option<BTreeMap<String, ModelUsage>>,
    #[serde(default)]
    pub user_message_uuids: Vec<String>,
}

#[derive(Deserialize)]
pub struct ModelUsage {
    #[serde(rename = "costUSD", default)]
    pub cost_usd: f64,
}

#[derive(Deserialize)]
pub struct CommandLifecycle {
    pub command_uuid: String,
    pub state: String,
}

#[derive(Deserialize)]
pub struct ControlRequest {
    pub request_id: String,
    pub request: ControlRequestBody,
}

#[derive(Deserialize)]
pub struct ControlRequestBody {
    pub subtype: String,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
}

#[derive(Deserialize)]
pub struct ControlCancelRequest {
    pub request_id: String,
}

#[derive(Deserialize)]
pub struct ControlResponse {
    pub response: ControlResponseBody,
}

#[derive(Deserialize)]
pub struct ControlResponseBody {
    // Other fields can contain account data from initialize.
    pub request_id: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InLine {
    User {
        #[serde(default)]
        uuid: Option<String>,
    },
    ControlRequest(ControlRequest),
    ControlResponse(ControlResponse),
    #[serde(other)]
    Other,
}

/// Claude acknowledges a user message only when it carries a `uuid`.
pub fn user_line(uuid: &str, text: &str) -> String {
    json!({
        "type": "user",
        "uuid": uuid,
        "session_id": "",
        "parent_tool_use_id": null,
        "message": { "role": "user", "content": text },
    })
    .to_string()
}

pub fn interrupt_line(request_id: &str) -> String {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "interrupt" },
    })
    .to_string()
}

pub fn answer_line(request_id: &str, decision: &Decision, asked_input: &Value) -> String {
    let response = match decision {
        Decision::Allow { updated_input } => json!({
            "behavior": "allow",
            "updatedInput": updated_input.as_ref().unwrap_or(asked_input),
        }),
        Decision::Deny { message } => json!({ "behavior": "deny", "message": message }),
    };
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response },
    })
    .to_string()
}
