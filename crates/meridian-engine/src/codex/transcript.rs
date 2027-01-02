//! `<store>/sessions/<year>/<month>/<day>/rollout-<time>-<ID>.jsonl`, or in `archived_sessions` once its person has archived it.

use crate::transcript::lines::{Fields, each_object};
use crate::transcript::text::{input_of, some, text_of, tool};
use crate::transcript::{
    Builder, Conversations, Kept, Message, Speaker, entries_of, is_uuid, stem_of, strip,
};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub static CONVERSATIONS: Conversations = Conversations {
    kept: Kept::InFiles {
        files,
        id_of,
        begins_with: |line| {
            let kind = line.get("type").and_then(Value::as_str);
            matches!(kind, Some("session_meta" | "event_msg" | "response_item"))
        },
        // The other lines have the IDs of what is in them.
        id_in: |line| {
            let is_header = line.get("type")? == "session_meta";
            line.get("payload")?
                .get("id")?
                .as_str()
                .filter(|_| is_header)
        },
        read,
    },
    gives: is_uuid,
    readable: str::to_owned,
};

fn files(store: &Path) -> io::Result<Vec<PathBuf>> {
    let mut days = vec![store.join("sessions")];
    for _ in ["year", "month", "day"] {
        days = entries_of(days)?;
    }
    days.push(store.join("archived_sessions"));
    entries_of(days)
}

fn id_of(path: &Path) -> Option<String> {
    let stem = stem_of(path)?;
    let rest = stem.strip_prefix("rollout-")?;
    // `2026-12-31T00-05-07-` comes before it.
    let id = rest.get("2026-12-31T00-05-07-".len()..)?;
    (!id.is_empty()).then(|| id.to_owned())
}

fn read(file: File, builder: &mut Builder) -> io::Result<()> {
    let wants = |name: &str, line: &Fields| match name {
        "type" => true,
        "payload" => {
            let kind = line.get("type").and_then(Value::as_str);
            kind.is_none_or(|it| matches!(it, "response_item" | "compacted"))
        }
        _ => false,
    };
    each_object(&file, wants, |line| {
        let payload = line.get("payload").unwrap_or(&Value::Null);
        match line.get("type").and_then(Value::as_str) {
            Some("response_item") => messages(payload).into_iter().for_each(|it| builder.say(it)),
            // Without a message, the summary is there only encrypted.
            Some("compacted") => builder.compact(some(text_of(&payload["message"]))),
            _ => {}
        }
    })
}

fn messages(item: &Value) -> Vec<Message> {
    let id = || {
        let ids = ["call_id", "id"].iter();
        let mut ids = ids.filter_map(|it| some(strip(item[it].as_str()?).to_owned()));
        ids.next()
    };
    let message = match item["type"].as_str().unwrap_or_default() {
        "message" => return said(item),
        "function_call" | "custom_tool_call" => {
            let arguments = item.get("arguments").or_else(|| item.get("input"));
            let body = text_of(arguments.unwrap_or(&Value::Null));
            let name = item["name"].as_str().unwrap_or_default();
            let tool = tool(name, &body, input_of(arguments));
            Message::call(id(), name, &body, tool)
        }
        "function_call_output" | "custom_tool_call_output" => Message::Result {
            id: id(),
            text: text_of(&item["output"]),
        },
        _ => return Vec::new(),
    };
    vec![message]
}

fn said(item: &Value) -> Vec<Message> {
    let role = item["role"].as_str().unwrap_or("assistant");
    let texts = match &item["content"] {
        Value::Array(blocks) => blocks.iter().map(text_of).filter_map(some).collect(),
        content => Vec::from_iter(some(text_of(content))),
    };
    // Where older versions had it.
    let texts = match texts.is_empty() {
        true => Vec::from_iter(some(text_of(&item["text"]))),
        false => texts,
    };
    // Codex gives its own context in the user's place.
    let is_context = |text: &str| {
        text.starts_with("# AGENTS.md instructions") || text.starts_with("<environment_context>")
    };
    let messages = texts.into_iter().map(|text| Message::Said {
        by: match role {
            "user" if is_context(&text) => Speaker::Injected,
            "user" => Speaker::User,
            "assistant" => Speaker::Assistant,
            _ => Speaker::Unseen,
        },
        text,
    });
    messages.collect()
}
