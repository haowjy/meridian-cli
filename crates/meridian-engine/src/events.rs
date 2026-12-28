//! What every adapter reports, and nothing one CLI's own above it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

const PREVIEW_CHARS: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum HarnessEvent {
    #[serde(rename = "native.bound")]
    NativeBound { native_id: String },
    /// No message IDs when the CLI started the execution itself.
    #[serde(rename = "execution.started")]
    ExecutionStarted { message_ids: Vec<String> },
    #[serde(rename = "execution.joined")]
    ExecutionJoined { message_ids: Vec<String> },
    #[serde(rename = "message.sending")]
    MessageSending { id: String },
    /// The CLI didn't take it, so it waits again.
    #[serde(rename = "message.refused")]
    MessageRefused { id: String },
    #[serde(rename = "message.failed")]
    MessageFailed { id: String, reason: String },
    /// It can no longer start, and nothing says whether it was read. Never sent again.
    #[serde(rename = "message.unknown")]
    MessageUnknown { id: String },
    /// It was never sent.
    #[serde(rename = "message.withdrawn")]
    MessageWithdrawn { id: String },
    /// `generating`, `waiting` or `compacting`.
    #[serde(rename = "phase")]
    Phase { phase: String },
    #[serde(rename = "stream")]
    Stream {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reasoning: bool,
    },
    #[serde(rename = "tool.start")]
    ToolStart { id: String, name: String },
    #[serde(rename = "tool.end")]
    ToolEnd {
        id: String,
        name: String,
        is_error: bool,
    },
    /// `input_tokens` leaves out what the cache read or wrote, whatever the CLI's own count does.
    #[serde(rename = "response.completed")]
    ResponseCompleted {
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
    },
    #[serde(rename = "permission.opened")]
    PermissionOpened {
        id: String,
        tool: String,
        detail: Value,
    },
    /// `allow`, `deny` or `withdrawn`. `answered` where a person was asked too, and nothing says whose answer
    /// counted.
    #[serde(rename = "permission.closed")]
    PermissionClosed { id: String, decision: String },
    #[serde(rename = "background.changed")]
    BackgroundChanged { running: bool },
    /// `text` is the CLI's final answer.
    #[serde(rename = "execution.completed")]
    ExecutionCompleted { text: String },
    /// `text` is what had arrived by then, here and in an error.
    #[serde(rename = "execution.cancelled")]
    ExecutionCancelled {
        interrupt_id: Option<String>,
        text: String,
    },
    #[serde(rename = "execution.error")]
    ExecutionError {
        reason: String,
        detail: Option<String>,
        text: String,
    },
    /// Of a TUI's server: the TUI is in this conversation too, though it doesn't show it.
    #[serde(rename = "conversation.held")]
    ConversationHeld { native_id: String },
    /// The same, and it is on the screen now.
    #[serde(rename = "conversation.shown")]
    ConversationShown { native_id: String },
    /// Whether an execution of it runs there, on the screen or not.
    #[serde(rename = "conversation.active")]
    ConversationActive { native_id: String, active: bool },
    /// Always the last event.
    #[serde(rename = "harness.exited")]
    HarnessExited {
        code: Option<i32>,
        signal: Option<i32>,
        killed: usize,
        error: Option<String>,
    },
    /// Something the adapter doesn't know, or that needs a person's look.
    #[serde(rename = "unknown.message")]
    UnknownMessage { kind: String, raw_preview: String },
}

impl HarnessEvent {
    /// The preview is cut short and holds nothing that names the account.
    pub fn unknown(kind: impl Into<String>, raw: &Value) -> Self {
        let mut raw = raw.clone();
        scrub(&mut raw);
        Self::UnknownMessage {
            kind: kind.into(),
            raw_preview: raw.to_string().chars().take(PREVIEW_CHARS).collect(),
        }
    }
}

fn scrub(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| {
                let name = name.to_ascii_lowercase();
                ![
                    "account",
                    "credential",
                    "email",
                    "organization",
                    "org_",
                    "orgid",
                ]
                .iter()
                .any(|private| name.contains(private))
            });
            fields.values_mut().for_each(scrub);
        }
        Value::Array(items) => items.iter_mut().for_each(scrub),
        _ => {}
    }
}
