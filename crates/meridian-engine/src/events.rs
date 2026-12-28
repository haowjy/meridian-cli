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
    /// The preview is cut short.
    pub fn unknown(kind: impl Into<String>, raw: &Value) -> Self {
        let mut raw = raw.clone();
        scrub(&mut raw);
        Self::UnknownMessage {
            kind: kind.into(),
            raw_preview: raw.to_string().chars().take(PREVIEW_CHARS).collect(),
        }
    }

    /// Without what names the account or opens it, in all that isn't the person's or the model's own words. Every
    /// event passes here.
    pub(crate) fn scrubbed(mut self) -> Self {
        match &mut self {
            Self::MessageFailed { reason, .. } => *reason = scrubbed(reason),
            Self::ExecutionError { reason, detail, .. } => {
                *reason = scrubbed(reason);
                *detail = detail.as_deref().map(scrubbed);
            }
            Self::HarnessExited { error, .. } => *error = error.as_deref().map(scrubbed),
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

/// How the IDs of accounts, and tokens and keys begin.
const PREFIXES: [&str; 20] = [
    "org-",
    "org_",
    "user-",
    "user_",
    "acct_",
    "proj_",
    "cred_",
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

fn is_opener(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    OPENERS.iter().any(|opener| name.ends_with(opener))
}

fn is_private(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    is_opener(name) || NAMES.iter().any(|private| lower.contains(private))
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

/// An ID, a token or an e-mail address.
fn is_private_word(word: &str) -> bool {
    // `user-agent` is a word like any other.
    let is_plain = |rest: &str| {
        let mut chars = rest.trim_end_matches('.').chars();
        chars.all(|it| it.is_ascii_lowercase() || it == '-')
    };
    let mut rests = PREFIXES.iter().filter_map(|it| word.strip_prefix(it));
    rests.any(|rest| !is_plain(rest)) || word.find('@').is_some_and(|at| at > 0)
}

/// Free text, in which JSON may stand.
fn scrubbed(text: &str) -> String {
    let in_word = |it: char| it.is_ascii_alphanumeric() || "-_@.*+".contains(it);
    let mut shown = String::new();
    let mut rest = text;
    let mut word = "";
    // The value of `token=`, or what follows `Bearer`.
    let mut is_value = false;
    while let Some(first) = rest.chars().next() {
        let mut json = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        if first == '{'
            && let Some(Ok(mut value)) = json.next()
        {
            scrub(&mut value);
            shown += &value.to_string();
            rest = &rest[json.byte_offset()..];
            (word, is_value) = ("", false);
            continue;
        }
        let same = in_word(first);
        let next = |it: char| in_word(it) != same || it == '{';
        let end = rest[first.len_utf8()..].find(next);
        let end = end.map_or(rest.len(), |end| end + first.len_utf8());
        let part = &rest[..end];
        let is_scheme = |it: &str| ["Bearer", "bearer", "Basic"].contains(&it);
        if !same {
            let assigns = part.trim_start_matches(['"', '\'', ' ']);
            is_value = is_scheme(word) && part == " "
                || is_opener(word) && assigns.starts_with([':', '=']);
            shown += part;
            rest = &rest[end..];
        } else if is_value && !is_scheme(part) {
            let is_quoted = shown.ends_with('"');
            let ends = |it: char| match is_quoted {
                true => it == '"',
                false => it.is_whitespace() || "\"',;&)".contains(it),
            };
            shown += LEFT_OUT;
            rest = &rest[rest.find(ends).unwrap_or(rest.len())..];
            (word, is_value) = ("", false);
        } else {
            shown += if is_private_word(part) {
                LEFT_OUT
            } else {
                part
            };
            rest = &rest[end..];
            word = part;
        }
    }
    shown
}
