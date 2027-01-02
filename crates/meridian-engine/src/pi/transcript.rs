//! `<store>/<project>/<time>_<ID>.jsonl`, or without the project where a variable names the directory. Each entry names the one before it, and
//! where a person went back, the file has branches. Pi goes on with the one that ends last, so that is read.

use crate::transcript::lines::{Fields, each_line, object};
use crate::transcript::text::{body_of, input_of, some, text_of, tool};
use crate::transcript::{
    Builder, Conversations, Kept, Message, Speaker, entries_of, stem_of, strip,
};
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub static CONVERSATIONS: Conversations = Conversations {
    kept: Kept::InFiles {
        files,
        id_of,
        begins_with: |line| line.get("type") == Some(&json!("session")) && id_in(line).is_some(),
        id_in,
        read,
    },
    gives,
    readable: str::to_owned,
};

fn files(store: &Path) -> io::Result<Vec<PathBuf>> {
    let is_file = |it: &PathBuf| it.extension().is_some_and(|it| it == "jsonl");
    let entries = entries_of(vec![store.to_owned()])?.into_iter();
    let (mut files, projects): (_, Vec<_>) = entries.partition(is_file);
    files.extend(entries_of(projects)?.into_iter().filter(is_file));
    Ok(files)
}

/// The time has no `_`, and an ID may have some.
fn id_of(path: &Path) -> Option<String> {
    let name = stem_of(path)?;
    let (_, id) = name.split_once('_')?;
    Some(id.to_owned())
}

fn id_in(line: &Fields) -> Option<&str> {
    line.get("id")?.as_str().filter(|it| !it.is_empty())
}

/// As Pi takes one from its person.
fn gives(id: &str) -> bool {
    let is_plain = |it: char| it.is_ascii_alphanumeric();
    id.starts_with(is_plain)
        && id.ends_with(is_plain)
        && id
            .chars()
            .all(|it| is_plain(it) || matches!(it, '-' | '_' | '.'))
}

/// The entries that it may have, beside a `message`.
const KNOWN: [&str; 11] = [
    "message",
    "compaction",
    "branch_summary",
    "custom_message",
    "model_change",
    "thinking_level_change",
    "custom",
    "label",
    "session_info",
    "context_edit",
    "usage",
];

struct Entry {
    parent: Option<String>,
    at: u64,
    length: usize,
}

/// Python Meridian's search has the same words for what is wrong with a file.
fn read(mut file: File, builder: &mut Builder) -> io::Result<()> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut leaf = None;
    let mut has_header = None;
    each_line(&file, |at, line| {
        if line.iter().all(u8::is_ascii_whitespace) || has_header == Some(false) {
            return Ok(());
        }
        let Some(fields) = object(line, &|_, _| true) else {
            // One without its end is still in the writing.
            if serde_json::from_slice::<IgnoredAny>(line).is_ok() {
                builder.miss("unknown_row");
            } else if line.ends_with(b"\n") {
                builder.miss("malformed_row");
            }
            return Ok(());
        };
        if has_header.is_none() {
            // Without one, nothing tells what the rest means.
            has_header = Some(is_header(&fields, builder));
            return Ok(());
        }
        // **One that can't be used is not where the conversation went on.**
        match entry_in(&fields) {
            Ok((id, parent)) => {
                check(&fields, builder);
                let entry = Entry {
                    parent: parent.map(str::to_owned),
                    at,
                    length: line.len(),
                };
                if entries.insert(id.to_owned(), entry).is_some() {
                    builder.miss("duplicate_id");
                }
                leaf = Some(id.to_owned());
            }
            Err(what) => builder.miss(what),
        }
        Ok(())
    })?;
    if has_header != Some(true) {
        builder.miss("missing_header");
    }
    check_parents(&entries, builder);
    let mut branch = Vec::new();
    // Taken out, so that a circle ends.
    while let Some(entry) = leaf.and_then(|it| entries.remove(&it)) {
        branch.push((entry.at, entry.length));
        leaf = entry.parent;
    }
    let mut line = Vec::new();
    for (at, length) in branch.into_iter().rev() {
        file.seek(SeekFrom::Start(at))?;
        line.resize(length, 0);
        file.read_exact(&mut line)?;
        if let Some(entry) = object(&line, &|_, _| true) {
            take(&entry, builder);
        }
    }
    Ok(())
}

fn is_header(line: &Fields, builder: &mut Builder) -> bool {
    let field = |name| line.get(name);
    if field("type") != Some(&json!("session")) {
        return false;
    }
    if !field("id").is_some_and(Value::is_string) || field("cwd").is_none() {
        builder.miss("invalid_header");
    }
    if field("version") != Some(&json!(3)) {
        builder.miss("unsupported_dialect");
    }
    true
}

/// Its ID and that of the one before it, or what is wrong with it.
fn entry_in(line: &Fields) -> Result<(&str, Option<&str>), &'static str> {
    let text = |name| line.get(name).and_then(Value::as_str);
    let id = match text("type") {
        Some("leaf") => return Err("unsupported_leaf"),
        Some(_) => text("id").filter(|it| !it.is_empty()),
        None => None,
    };
    match (id.ok_or("invalid_entry")?, line.get("parentId")) {
        (id, Some(Value::Null)) => Ok((id, None)),
        (id, Some(Value::String(parent))) => Ok((id, Some(parent))),
        _ => Err("invalid_parent"),
    }
}

/// What it says, which is read as far as that goes.
fn check(entry: &Fields, builder: &mut Builder) {
    let has = |of: &Fields, name| {
        let text = of.get(name).and_then(Value::as_str);
        text.is_some_and(|it| !strip(it).is_empty())
    };
    match entry
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "message" => {
            let message = entry.get("message").and_then(Value::as_object);
            let is_fine = message.is_some_and(|it| {
                let role = it.get("role").and_then(Value::as_str);
                role.is_some_and(|role| {
                    role != "assistant" || has(it, "provider") && has(it, "model")
                })
            });
            if !is_fine {
                builder.miss("invalid_message");
            }
        }
        "model_change" if !has(entry, "provider") || !has(entry, "modelId") => {
            builder.miss("invalid_model_change");
        }
        kind if !KNOWN.contains(&kind) => builder.miss("unknown_type"),
        _ => {}
    }
}

/// Also of the branches that aren't read.
fn check_parents(entries: &HashMap<String, Entry>, builder: &mut Builder) {
    // In which walk each was passed.
    let mut passed: HashMap<&str, usize> = HashMap::new();
    for (walk, id) in entries.keys().enumerate() {
        let mut at = Some(id.as_str());
        while let Some(id) = at {
            let Some(entry) = entries.get(id) else {
                builder.miss("missing_parent");
                break;
            };
            match passed.insert(id, walk) {
                Some(before) if before == walk => {
                    builder.miss("cycle");
                    break;
                }
                Some(_) => break,
                None => at = entry.parent.as_deref(),
            }
        }
    }
}

fn take(entry: &Fields, builder: &mut Builder) {
    let field = |name| entry.get(name).unwrap_or(&Value::Null);
    match field("type").as_str().unwrap_or_default() {
        "message" => message(field("message"), builder),
        "custom_message" => message(
            &json!({"role": "custom", "content": field("content")}),
            builder,
        ),
        "compaction" => builder.compact(some(text_of(field("summary")))),
        "branch_summary" => {
            let summary = text_of(field("summary"));
            builder.say(Message::Note(format!("Pi branch summary:\n{summary}")));
        }
        "context_edit" => {
            let target = field("targetId").as_str().unwrap_or("unknown entry");
            builder.say(Message::Note(match field("replacement") {
                Value::Null => format!("Pi context edit: removed {target} from model context"),
                _ => format!("Pi context edit: replaced content of {target}"),
            }));
        }
        _ => {}
    }
}

const MALFORMED: &str = "Malformed Pi message content; rendering is incomplete.";

fn message(message: &Value, builder: &mut Builder) {
    if !message.is_object() {
        return builder.leave_out("Malformed Pi message; rendering is incomplete.");
    }
    let role = message["role"].as_str().unwrap_or_default();
    let by = match role {
        "bashExecution" => {
            let parts = (message["command"].as_str(), message["output"].as_str());
            let (Some(command), Some(output)) = parts else {
                return builder.leave_out(MALFORMED);
            };
            let input = some(command.to_owned());
            builder.say(Message::Call {
                id: None,
                marker: format!("[tool: bash {command}]"),
                tool: tool("bash", command, input),
            });
            return builder.say(Message::Result {
                id: None,
                text: strip(output).to_owned(),
            });
        }
        "assistant" => Speaker::Assistant,
        "user" => Speaker::User,
        "custom" => Speaker::Injected,
        "system" | "toolResult" => Speaker::Unseen,
        _ => return builder.leave_out("Unsupported Pi message role; rendering is incomplete."),
    };
    let mut messages = Vec::new();
    let mut problem = None;
    let said = |text: &str| {
        let text = some(strip(text).to_owned());
        text.map(|text| Message::Said { by, text })
    };
    match &message["content"] {
        Value::String(text) => messages.extend(said(text)),
        Value::Array(blocks) => {
            for block in blocks {
                match (block["type"].as_str(), by) {
                    (Some("text"), _) => match block["text"].as_str() {
                        Some(text) => messages.extend(said(text)),
                        None => problem = Some(MALFORMED),
                    },
                    (Some("thinking"), Speaker::Assistant) => {}
                    (Some("toolCall"), Speaker::Assistant) => match call(block) {
                        Some(call) => messages.push(call),
                        None => problem = Some(MALFORMED),
                    },
                    _ => {
                        problem = Some("Unsupported Pi message content; rendering is incomplete.");
                    }
                }
            }
        }
        _ => return builder.leave_out(MALFORMED),
    }
    if let Some(problem) = problem {
        builder.leave_out(problem);
    }
    if role != "toolResult" {
        return messages.into_iter().for_each(|it| builder.say(it));
    }
    // One with only a picture says nothing, and its call stays without a result.
    if !messages.is_empty() || problem.is_none() {
        let texts = messages.iter().filter_map(|it| match it {
            Message::Said { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let text = texts.collect::<Vec<_>>().join("\n");
        let id = message["toolCallId"].as_str().map(str::to_owned);
        builder.say(Message::Result { id, text });
    }
}

fn call(block: &Value) -> Option<Message> {
    let name = block["name"].as_str().filter(|it| !strip(it).is_empty())?;
    let arguments = block.get("arguments").filter(|it| it.is_object());
    arguments?;
    let about = [
        "file_path",
        "path",
        "command",
        "pattern",
        "description",
        "skill",
    ];
    let body = body_of(arguments, &about);
    let tool = tool(name, &body, input_of(arguments));
    let id = block["id"].as_str().map(str::to_owned);
    Some(Message::call(id, name, &body, tool))
}
