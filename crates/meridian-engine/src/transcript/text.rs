//! Texts exactly as Python Meridian makes them, since what is searched and cited is made of them.

use super::ToolCall;
use serde_json::{Map, Value};
use std::fmt::Write;

/// Python's `str.isspace`, which also has the four separators of ASCII.
pub fn is_space(it: char) -> bool {
    it.is_whitespace() || matches!(it, '\u{1c}'..='\u{1f}')
}

pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// On one line, with one space between words.
pub fn squeezed(text: &str) -> String {
    let mut squeezed = String::new();
    for word in text.split(is_space).filter(|it| !it.is_empty()) {
        if !squeezed.is_empty() {
            squeezed.push(' ');
        }
        squeezed += word;
    }
    squeezed
}

/// On one line of `limit` characters at most.
pub fn preview(text: &str, limit: usize) -> String {
    // The rest of a long one is never looked at.
    let mut short = String::new();
    let mut length = 0;
    for word in text.split(is_space).filter(|it| !it.is_empty()) {
        let gap = usize::from(length > 0);
        let word: String = word.chars().take(limit + 1).collect();
        short.extend(std::iter::repeat_n(' ', gap));
        short += &word;
        length += gap + word.chars().count();
        if length > limit {
            let cut: String = short.chars().take(limit.saturating_sub(3)).collect();
            return format!("{}...", cut.trim_end_matches(is_space));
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
    let text = text.trim_start_matches(is_space);
    MERIDIANS.iter().any(|it| text.starts_with(it))
}

/// All the text in a value of any shape.
pub fn text_of(value: &Value) -> String {
    let join = |parts: &mut dyn Iterator<Item = &Value>| {
        let parts = parts.map(text_of).filter(|it| !it.is_empty());
        parts.collect::<Vec<_>>().join("\n")
    };
    match value {
        Value::String(text) => strip(text).to_owned(),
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
    texts.map(strip).find(|it| !it.is_empty())
}

pub fn some(text: String) -> Option<String> {
    Some(text).filter(|it| !it.is_empty())
}

/// Python's `bool()`.
pub fn is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(it)) => *it,
        Some(Value::Number(it)) => it.as_f64() != Some(0.0),
        Some(Value::String(it)) => !it.is_empty(),
        Some(Value::Array(it)) => !it.is_empty(),
        Some(Value::Object(it)) => !it.is_empty(),
    }
}

/// Everything that a call was given.
pub fn input_of(arguments: Option<&Value>) -> Option<String> {
    let arguments = arguments.filter(|it| is_truthy(Some(it)))?;
    some(match arguments {
        Value::String(text) => strip(text).to_owned(),
        value => json(value),
    })
}

/// What a call is about: the first of these arguments that it has, or all of them.
pub fn body_of(arguments: Option<&Value>, keys: &[&str]) -> String {
    let named = arguments.and_then(Value::as_object);
    let named = named.and_then(|it| first_text(it, keys)).map(str::to_owned);
    named.or_else(|| input_of(arguments)).unwrap_or_default()
}

/// By the name that every CLI's tool of that kind goes by.
pub fn tool(name: &str, body: &str, input: Option<String>) -> ToolCall {
    let name = strip(name).to_lowercase();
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

/// Without spaces, its fields in order, and in ASCII.
pub fn json(value: &Value) -> String {
    let mut text = String::new();
    write_json(value, &mut text);
    text
}

fn write_json(value: &Value, out: &mut String) {
    match value {
        Value::String(text) => write_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (at, item) in items.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(fields) => {
            // `serde_json` keeps them in order only as long as no crate of the host asks it not to.
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_by_key(|(name, _)| *name);
            out.push('{');
            for (at, (name, value)) in fields.into_iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                write_string(name, out);
                out.push(':');
                write_json(value, out);
            }
            out.push('}');
        }
        plain => out.push_str(&plain.to_string()),
    }
}

fn write_string(text: &str, out: &mut String) {
    out.push('"');
    for it in text.chars() {
        match it {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(it),
            _ => {
                for unit in it.encode_utf16(&mut [0; 2]) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
}
