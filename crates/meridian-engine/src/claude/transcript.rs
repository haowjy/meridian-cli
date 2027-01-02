//! `<store>/projects/<project>/<ID>.jsonl`. A subagent's is a file of its own, below its session's directory.

use crate::transcript::lines::{Fields, each_object};
use crate::transcript::text::{body_of, input_of, some, text_of, tool};
use crate::transcript::{
    Builder, Conversations, Kept, Message, Speaker, entries_of, is_uuid, squeezed, stem_of,
};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub static CONVERSATIONS: Conversations = Conversations {
    kept: Kept::InFiles {
        files,
        id_of: stem_of,
        // The file of what was typed has the first too.
        begins_with: |line| {
            let is_text = |name| line.get(name).is_some_and(Value::is_string);
            is_text("sessionId") && is_text("type")
        },
        read,
    },
    gives: is_uuid,
    readable,
};

fn files(store: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = entries_of(entries_of(vec![store.join("projects")])?)?;
    files.retain(|it| it.extension().is_some_and(|it| it == "jsonl"));
    Ok(files)
}

fn wants(name: &str, line: &Fields) -> bool {
    let kind = line.get("type").and_then(Value::as_str);
    let is_any_of = |kinds: &[&str]| kind.is_none_or(|it| kinds.contains(&it));
    match name {
        "type" | "sessionId" => true,
        "message" | "tool_use_result" => is_any_of(&["assistant", "user"]),
        "isMeta" | "isSynthetic" | "isCompactSummary" | "origin" => is_any_of(&["user"]),
        "attachment" => is_any_of(&["attachment"]),
        "data" => is_any_of(&["progress"]),
        "content" | "text" | "subtype" | "summary" | "handoff" => is_any_of(&["system"]),
        _ => false,
    }
}

fn read(file: File, builder: &mut Builder) -> io::Result<()> {
    // The last line was a compaction that says nothing itself.
    let mut awaits_summary = false;
    let incomplete = each_object(&file, wants, |line| {
        if let Some(id) = line.get("sessionId").and_then(Value::as_str) {
            builder.set_id(id);
        }
        let field = |name| line.get(name).unwrap_or(&Value::Null);
        let has_waited = std::mem::take(&mut awaits_summary);
        match field("type").as_str().unwrap_or_default() {
            "system" if field("subtype") == "compact_boundary" => {
                let said = ["summary", "handoff", "content"].map(|it| text_of(field(it)));
                let summary = said.into_iter().find(|it| !it.is_empty());
                awaits_summary = summary.is_none();
                builder.compact(summary);
            }
            "system" => builder.suggest_setup(|| {
                let said = ["content", "text"].map(|it| text_of(field(it)));
                said.into_iter().find(|it| !it.is_empty())
            }),
            kind @ ("assistant" | "user") => {
                let messages = messages(kind, &line);
                let is_summary = line.get("isCompactSummary") == Some(&Value::Bool(true))
                    || has_waited && line.get("isSynthetic") == Some(&Value::Bool(true));
                if is_summary && kind == "user" {
                    let texts = messages.iter().filter_map(|it| match it {
                        Message::Said { text, .. } => Some(text.as_str()),
                        _ => None,
                    });
                    let summary = texts.collect::<Vec<_>>().join("\n\n");
                    if !summary.is_empty() {
                        return builder.set_setup(summary);
                    }
                }
                messages.into_iter().for_each(|it| builder.say(it));
            }
            "attachment" => queued(field("attachment")).map_or((), |it| builder.say(it)),
            // How older versions wrote what a subagent did.
            "progress" => {
                if let Some(Value::Object(nested)) = field("data").get("message")
                    && let Some(kind @ ("assistant" | "user")) =
                        nested.get("type").and_then(Value::as_str)
                {
                    let messages = messages(kind, nested);
                    messages.into_iter().for_each(|it| builder.say(it));
                }
            }
            _ => {}
        }
    })?;
    if incomplete {
        builder.mark_incomplete();
    }
    Ok(())
}

/// Claude says who made a message in the user's place.
fn user(line: &Value, is_meta: Option<&Value>) -> Speaker {
    let kind = line.get("kind").filter(|it| !it.is_null());
    match is_meta == Some(&Value::Bool(true)) || kind.is_some_and(|it| it != "human") {
        true => Speaker::Injected,
        false => Speaker::User,
    }
}

/// A message that came while the agent worked is an attachment.
fn queued(attachment: &Value) -> Option<Message> {
    if attachment["type"] != "queued_command" {
        return None;
    }
    let by = match attachment["commandMode"].as_str()? {
        "prompt" => user(&attachment["origin"], attachment.get("isMeta")),
        "task-notification" => Speaker::Injected,
        _ => return None,
    };
    let text = some(text_of(&attachment["prompt"]))?;
    Some(Message::Said { by, text })
}

/// `kind` is `assistant` or `user`.
fn messages(kind: &str, line: &Fields) -> Vec<Message> {
    let is_agents = kind == "assistant";
    let by = match is_agents {
        true => Speaker::Assistant,
        false => user(
            line.get("origin").unwrap_or(&Value::Null),
            line.get("isMeta"),
        ),
    };
    let said = |text| some(text).map(|text| Message::Said { by, text });
    let message = |block: &Value| match block["type"].as_str() {
        Some("tool_use") if is_agents => {
            let input = block.get("input");
            let about = [
                "file_path",
                "path",
                "command",
                "pattern",
                "description",
                "skill",
            ];
            let body = body_of(input, &about);
            let name = block["name"].as_str().unwrap_or_default();
            let tool = tool(name, &body, input_of(input));
            Some(Message::Call {
                id: id_in(block, "id"),
                tool,
            })
        }
        Some("tool_result") if !is_agents => Some(Message::Result {
            id: id_in(block, "tool_use_id"),
            text: text_of(&block["content"]),
            failed: block["is_error"] == Value::Bool(true),
        }),
        Some("text") => said(text_of(&block["text"])),
        _ => said(text_of(block)),
    };
    let found = match line.get("message").and_then(|it| it.get("content")) {
        Some(Value::Array(blocks)) => blocks.iter().filter_map(message).collect(),
        Some(text) => said(text_of(text)).into_iter().collect(),
        None => Vec::new(),
    };
    let result = line.get("tool_use_result").map(text_of).and_then(some);
    match result.filter(|_| found.is_empty() && !is_agents) {
        Some(text) => vec![Message::Result {
            id: None,
            text,
            failed: false,
        }],
        None => found,
    }
}

fn id_in(block: &Value, name: &str) -> Option<String> {
    let id = block[name].as_str()?.trim();
    some(id.to_owned())
}

/// Commands, `!` shells, reminders and long output come in tags of Claude's.
fn readable(text: &str) -> String {
    if !text.contains('<') {
        return text.to_owned();
    }
    let mut text = text.to_owned();
    for hidden in ["local-command-caveat", "system-reminder", "usage"] {
        text = replace(&text, hidden, |_| String::new());
    }
    if tag(&text, "command-name").is_some() {
        text = replace(&text, "command-message", |_| String::new());
        text = replace(&text, "command-name", |it| {
            let name = it.trim().trim_start_matches('/');
            format!("/{}", if name.is_empty() { "command" } else { name })
        });
    } else {
        text = replace(&text, "command-message", squeezed);
    }
    text = replace(&text, "command-args", squeezed);
    text = replace(&text, "local-command-stdout", |it| {
        without_ansi(it).trim().to_owned()
    });
    text = replace(&text, "bash-input", |it| {
        let cmd = it.trim();
        if cmd.is_empty() {
            "$".to_owned()
        } else {
            format!("$ {cmd}")
        }
    });
    text = replace(&text, "bash-stdout", |it| {
        let out = it.trim();
        if out.is_empty() {
            String::new()
        } else {
            format!("\n{out}")
        }
    });
    text = replace(&text, "bash-stderr", |it| {
        let err = it.trim();
        if err.is_empty() {
            String::new()
        } else {
            format!("\nstderr: {err}")
        }
    });
    for shown in ["user_query", "persisted-output", "system_notification"] {
        text = replace(&text, shown, |it| it.trim().to_owned());
    }
    replace(&text, "tool_use_error", |it| {
        some(squeezed(it)).map_or_else(String::new, |it| format!("[error: {it}]"))
    })
}

/// The next `<name>…</name>`: where it begins, what is in it, and where it ends.
fn tag<'a>(text: &'a str, name: &str) -> Option<(usize, &'a str, usize)> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let start = text.find(&open)?;
    let inside = start + open.len();
    let length = text[inside..].find(&close)?;
    let end = inside + length;
    Some((start, &text[inside..end], end + close.len()))
}

fn replace(text: &str, name: &str, by: impl Fn(&str) -> String) -> String {
    let mut replaced = String::new();
    let mut rest = text;
    while let Some((start, inside, end)) = tag(rest, name) {
        replaced += &rest[..start];
        replaced += &by(inside);
        rest = &rest[end..];
    }
    replaced + rest
}

fn without_ansi(text: &str) -> String {
    let mut parts = text.split("\x1b[");
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let after = part.trim_start_matches(|it: char| it.is_ascii_digit() || it == ';');
        match after.strip_prefix(|it: char| it.is_ascii_alphabetic()) {
            Some(after) => plain += after,
            None => plain = plain + "\x1b[" + part,
        }
    }
    plain
}
