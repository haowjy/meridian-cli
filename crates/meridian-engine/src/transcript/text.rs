//! Small helpers for extracting and formatting transcript text.

use super::ToolCall;
use serde_json::{Map, Value};

/// On one line, with one space between words.
pub fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// On one line of `limit` characters at most.
pub fn preview(text: &str, limit: usize) -> String {
    // The rest of a long one is never looked at.
    let mut short = String::new();
    let mut length = 0;
    for word in text.split_whitespace() {
        let gap = usize::from(length > 0);
        let word: String = word.chars().take(limit + 1).collect();
        short.extend(std::iter::repeat_n(' ', gap));
        short += &word;
        length += gap + word.chars().count();
        if length > limit {
            let cut: String = short.chars().take(limit.saturating_sub(3)).collect();
            return format!("{}...", cut.trim_end());
        }
    }
    short
}

/// What Meridian itself puts in the user's place begins like this. The others are how it began before it had the mark.
const MERIDIANS: [&str; 8] = [
    "[Meridian]",
    "Spawns you started have finished",
    "This spawn has gone idle.",
    "Descendant spawns are still running",
    "Background tasks are still running",
    "Background tasks finished, but",
    "Before this spawn closes, confirm",
    "If you are finished, run `meridian spawn done`; your reply to this message",
];

pub fn is_meridians(text: &str) -> bool {
    let text = text.trim_start();
    MERIDIANS.iter().any(|it| text.starts_with(it))
}

/// All the text in a value of any shape.
pub fn text_of(value: &Value) -> String {
    let join = |parts: &mut dyn Iterator<Item = &Value>| {
        let parts = parts.map(text_of).filter(|it| !it.is_empty());
        parts.collect::<Vec<_>>().join("\n")
    };
    match value {
        Value::String(text) => text.trim().to_owned(),
        Value::Array(items) => join(&mut items.iter()),
        Value::Object(fields) => {
            let keys = ["text", "content", "message", "output", "toolUseResult"];
            join(&mut keys.iter().filter_map(|key| fields.get(*key)))
        }
        _ => String::new(),
    }
}

/// The first of these fields that has text.
pub fn first_text<'a>(fields: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    let texts = keys.iter().filter_map(|key| fields.get(*key)?.as_str());
    texts.map(str::trim).find(|it| !it.is_empty())
}

pub fn some(text: String) -> Option<String> {
    Some(text).filter(|it| !it.is_empty())
}

/// Everything that a call was given.
pub fn input_of(arguments: Option<&Value>) -> Option<String> {
    match arguments? {
        Value::Null | Value::Bool(false) => None,
        Value::String(text) => some(text.trim().to_owned()),
        Value::Array(items) if items.is_empty() => None,
        Value::Object(fields) if fields.is_empty() => None,
        value => serde_json::to_string(value).ok().and_then(some),
    }
}

/// What a call is about: the first of these arguments that it has, or all of them.
pub fn body_of(arguments: Option<&Value>, keys: &[&str]) -> String {
    let named = arguments.and_then(Value::as_object);
    let named = named.and_then(|it| first_text(it, keys)).map(str::to_owned);
    named.or_else(|| input_of(arguments)).unwrap_or_default()
}

/// By the name that every CLI's tool of that kind goes by.
pub fn tool(name: &str, body: &str, input: Option<String>) -> ToolCall {
    let name = name.trim().to_lowercase();
    let (name, body) = match name.as_str() {
        "exec_command" | "shell" | "terminal" | "run_command" => {
            let fields: Option<Map<String, Value>> = serde_json::from_str(body).ok();
            let command = fields.as_ref().and_then(|it| first_text(it, &["cmd"]));
            ("bash".to_owned(), command.unwrap_or(body).to_owned())
        }
        "write_stdin" => ("stdin".to_owned(), String::new()),
        "" => ("tool".to_owned(), body.to_owned()),
        _ => (name, body.to_owned()),
    };
    ToolCall { name, body, input }
}
