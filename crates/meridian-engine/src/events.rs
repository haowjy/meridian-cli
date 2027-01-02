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
    /// The CLI has these in its own conversation, whatever becomes of its process. Before that a message can be lost
    /// although an execution carries it.
    #[serde(rename = "message.saved")]
    MessageSaved { ids: Vec<String> },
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
    ToolStart {
        id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<Value>,
    },
    #[serde(rename = "tool.end")]
    ToolEnd {
        id: String,
        name: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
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
        /// What of `detail` is shown in its place ([`shown_command`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    /// `allow`, `deny` or `withdrawn`. `answered` where a person was asked too, and nothing says whose answer
    /// counted.
    #[serde(rename = "permission.closed")]
    PermissionClosed {
        id: String,
        decision: String,
        /// The call that it was for, by its ID in `tool.start`. One that was denied ends as an error without having run.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_id: Option<String>,
    },
    /// The CLI refused it by itself, by its settings or its own judgment, and asked nobody. `detail` is what it was to do, as
    /// far as the CLI says.
    #[serde(rename = "permission.refused")]
    PermissionRefused {
        tool: String,
        detail: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        why: String,
        /// As in `permission.closed`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_id: Option<String>,
    },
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
    ConversationHeld {
        native_id: String,
        /// Who told its agent what it goes by, as the host of the server said when it opened: another thread of the host's.
        /// Absent for the TUI's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        told_by: Option<String>,
        /// The person has just begun it, afresh or as a copy. Absent for an older one, and where nobody knows.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        begins: bool,
    },
    /// The same, and it is on the screen now.
    #[serde(rename = "conversation.shown")]
    ConversationShown {
        native_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        told_by: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        begins: bool,
    },
    /// Of a TUI's server: a subagent works here. What it asks for is for this conversation of the person's, which began it or
    /// the subagent that did.
    #[serde(rename = "subagent.held")]
    SubagentHeld {
        native_id: String,
        works_for: String,
    },
    /// What this conversation's agent is told is in it now, for good, even if that is nothing. In a TUI with a server, `told_by`
    /// is as above.
    #[serde(rename = "instructions.held")]
    InstructionsHeld {
        native_id: String,
        /// What the host called them. Empty where there are none.
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        told_by: Option<String>,
    },
    /// Whether an execution of it runs there, on the screen or not.
    #[serde(rename = "conversation.active")]
    ConversationActive { native_id: String, active: bool },
    /// Of the server of a person's TUI. While it isn't known, what was last said to be active proves nothing.
    #[serde(rename = "activity.known")]
    ActivityKnown { is_known: bool },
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
    /// From a later build. Only ever read, and nothing follows from it.
    #[serde(other, skip_serializing)]
    Unknown,
}

impl HarnessEvent {
    /// The preview is cut short.
    pub fn unknown(kind: impl Into<String>, raw: &Value) -> Self {
        let mut raw = raw.clone();
        scrub(&mut raw);
        Self::UnknownMessage {
            kind: kind.into(),
            raw_preview: raw.to_string().chars().take(PREVIEW_CHARS).collect(),
        }
    }

    /// Without private fields and `scrubbed`, in all that isn't the person's or the model's own words. Every event passes
    /// here.
    pub(crate) fn scrubbed(mut self) -> Self {
        match &mut self {
            Self::MessageFailed { reason, .. } => *reason = scrubbed(reason),
            Self::ExecutionError { reason, detail, .. } => {
                *reason = scrubbed(reason);
                *detail = detail.as_deref().map(scrubbed);
            }
            Self::HarnessExited { error, .. } => *error = error.as_deref().map(scrubbed),
            Self::PermissionRefused {
                detail,
                summary,
                why,
                ..
            } => {
                scrub(detail);
                *summary = summary.as_deref().map(scrubbed);
                *why = scrubbed(why);
            }
            // Below the CLI's own fields is what the tool is to be called with, which a person must see to allow it.
            Self::PermissionOpened {
                detail: Value::Object(fields),
                ..
            } => fields.retain(|name, _| !is_private(name)),
            // `unknown` did it before it cut the preview.
            _ => {}
        }
        self
    }
}

/// Show a preview only for a value that the harness's own transcript keeps.
/// The marker counts bytes of the complete UTF-8 text (or of compact JSON for a structured value).
pub(crate) fn recorded_payload(value: &Value) -> Value {
    const PREVIEW_BYTES: usize = 16 * 1024;
    match value {
        Value::String(text) if text.len() > PREVIEW_BYTES => serde_json::json!({
            "preview": &text[..text.floor_char_boundary(PREVIEW_BYTES)],
            "truncated": true,
            "original_bytes": text.len(),
        }),
        Value::String(_) => value.clone(),
        value => {
            let text = value.to_string();
            if text.len() > PREVIEW_BYTES {
                return serde_json::json!({
                    "preview": &text[..text.floor_char_boundary(PREVIEW_BYTES)],
                    "truncated": true,
                    "original_bytes": text.len(),
                });
            }
            value.clone()
        }
    }
}

const LEFT_OUT: &str = "[left out]";

/// Parts of the names of fields that name the account.
const NAMES: [&str; 6] = [
    "account",
    "credential",
    "email",
    "organization",
    "org_",
    "orgid",
];

/// What the names of fields that open it end in.
const OPENERS: [&str; 8] = [
    "token",
    "secret",
    "password",
    "api_key",
    "api-key",
    "apikey",
    "authorization",
    "cookie",
];

/// How keys and tokens begin.
const PREFIXES: [&str; 13] = [
    "sk-",
    "sk_",
    "pk_",
    "rk_",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "xox",
    "AIza",
    "AKIA",
    "ya29.",
    "eyJ",
];

fn is_private(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    OPENERS.iter().any(|opener| name.ends_with(opener))
        || NAMES.iter().any(|private| name.contains(private))
}

fn scrub(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|name, _| !is_private(name));
            fields.values_mut().for_each(scrub);
        }
        Value::Array(items) => items.iter_mut().for_each(scrub),
        Value::String(text) => *text = scrubbed(text),
        _ => {}
    }
}

fn is_address(word: &str) -> bool {
    let domain = word.split_once('@').filter(|(name, _)| !name.is_empty());
    let end = domain.and_then(|(_, domain)| domain.trim_end_matches('.').rsplit_once('.'));
    end.is_some_and(|(_, end)| end.chars().all(|it| it.is_ascii_alphabetic()))
}

/// Free text without the words that are an e-mail address or begin like a key or a token. An account's name or number, or
/// a key of another kind, stays: free text doesn't say what they are, and a guess would damage the message that tells
/// the person what to do. It is their own account, and the log is in their own home.
fn scrubbed(text: &str) -> String {
    let in_word = |it: char| it.is_ascii_alphanumeric() || "-_@.*+".contains(it);
    let mut shown = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (word, after) = rest.split_at(rest.find(|it| !in_word(it)).unwrap_or(rest.len()));
        let is_key = PREFIXES.iter().any(|it| word.starts_with(it));
        shown += if is_key || is_address(word) {
            LEFT_OUT
        } else {
            word
        };
        let (between, next) = after.split_at(after.find(in_word).unwrap_or(after.len()));
        shown += between;
        rest = next;
    }
    shown
}

/// A request to run a command, as it is shown to whoever decides. Of anything else they are shown all of the request: a part of it could
/// hide what they allow. So it is none where the request has a field that isn't in `minor`, as with a tool of another kind that calls one
/// of its arguments `command`, or a command that is to run outside of the sandbox.
pub fn shown_command(input: &Value, minor: &[&str], reason: Option<&str>) -> Option<String> {
    let command = input["command"].as_str().filter(|it| !it.is_empty())?;
    let mut others = input.as_object()?.iter().filter(|it| it.0 != "command");
    if others.any(|(name, value)| !value.is_null() && !minor.contains(&name.as_str())) {
        return None;
    }
    Some(match reason {
        Some(reason) => format!("{command} ({reason})"),
        None => command.to_owned(),
    })
}
