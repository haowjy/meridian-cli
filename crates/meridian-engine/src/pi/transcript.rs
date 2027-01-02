//! `<store>/<project>/<time>_<ID>.jsonl`, or without the project where a variable names the directory. Each entry names the one before it, and
//! where a person went back, the file has branches. Pi goes on with the one that ends last, so that is read.

use crate::transcript::lines::{Fields, each_line, object};
use crate::transcript::text::{body_of, input_of, some, text_of, tool};
use crate::transcript::{Builder, Conversations, Kept, Message, Speaker, entries_of, stem_of};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub static CONVERSATIONS: Conversations = Conversations {
    kept: Kept::InFiles {
        files,
        id_of,
        begins_with: |line| {
            line.get("type") == Some(&json!("session"))
                && line
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|it| !it.is_empty())
        },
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

/// As Pi takes one from its person.
fn gives(id: &str) -> bool {
    let is_plain = |it: char| it.is_ascii_alphanumeric();
    id.starts_with(is_plain)
        && id.ends_with(is_plain)
        && id
            .chars()
            .all(|it| is_plain(it) || matches!(it, '-' | '_' | '.'))
}

struct Entry {
    parent: Option<String>,
    at: u64,
    length: usize,
}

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
            if line.ends_with(b"\n") {
                builder.mark_incomplete();
            }
            return Ok(());
        };
        if has_header.is_none() {
            let is_header = fields.get("type") == Some(&json!("session"));
            has_header = Some(is_header);
            if is_header && let Some(id) = fields.get("id").and_then(Value::as_str) {
                builder.set_id(id);
            }
            return Ok(());
        }
        // **One that can't be used is not where the conversation went on.**
        match entry_in(&fields) {
            Some((id, parent)) => {
                let entry = Entry {
                    parent: parent.map(str::to_owned),
                    at,
                    length: line.len(),
                };
                entries.insert(id.to_owned(), entry);
                leaf = Some(id.to_owned());
            }
            None => builder.mark_incomplete(),
        }
        Ok(())
    })?;
    if has_header != Some(true) {
        builder.mark_incomplete();
    }
    let mut branch = Vec::new();
    // Taken out, so that a circle ends and counts as incomplete.
    while let Some(id) = leaf {
        let Some(entry) = entries.remove(&id) else {
            builder.mark_incomplete();
            break;
        };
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

/// Its ID and that of the one before it.
fn entry_in(line: &Fields) -> Option<(&str, Option<&str>)> {
    let text = |name| line.get(name).and_then(Value::as_str);
    let id = match text("type") {
        Some("leaf") | None => return None,
        Some(_) => text("id").filter(|it| !it.is_empty())?,
    };
    match line.get("parentId") {
        Some(Value::Null) => Some((id, None)),
        Some(Value::String(parent)) => Some((id, Some(parent))),
        _ => None,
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

fn message(message: &Value, builder: &mut Builder) {
    if !message.is_object() {
        return builder.mark_incomplete();
    }
    let role = message["role"].as_str().unwrap_or_default();
    let by = match role {
        "bashExecution" => {
            let parts = (message["command"].as_str(), message["output"].as_str());
            let (Some(command), Some(output)) = parts else {
                return builder.mark_incomplete();
            };
            let input = some(command.to_owned());
            let failed = message["exitCode"].as_i64().is_some_and(|code| code != 0)
                || message["cancelled"] == Value::Bool(true);
            builder.say(Message::Call {
                id: None,
                tool: tool("bash", command, input),
            });
            return builder.say(Message::Result {
                id: None,
                text: output.trim().to_owned(),
                failed,
            });
        }
        "assistant" => Speaker::Assistant,
        "user" => Speaker::User,
        "custom" => Speaker::Injected,
        "system" | "toolResult" => Speaker::Unseen,
        _ => return,
    };
    let mut messages = Vec::new();
    let mut skipped_block = false;
    let said = |text: &str| {
        let text = some(text.trim().to_owned());
        text.map(|text| Message::Said { by, text })
    };
    match &message["content"] {
        Value::String(text) => messages.extend(said(text)),
        Value::Array(blocks) => {
            for block in blocks {
                match (block["type"].as_str(), by) {
                    (Some("text"), _) => match block["text"].as_str() {
                        Some(text) => messages.extend(said(text)),
                        None => builder.mark_incomplete(),
                    },
                    (Some("thinking"), Speaker::Assistant) => {}
                    (Some("toolCall"), Speaker::Assistant) => match call(block) {
                        Some(call) => messages.push(call),
                        None => builder.mark_incomplete(),
                    },
                    _ => skipped_block = true,
                }
            }
        }
        _ => return builder.mark_incomplete(),
    }
    if role != "toolResult" {
        return messages.into_iter().for_each(|it| builder.say(it));
    }
    // One with only a picture says nothing, and its call stays without a result.
    if !messages.is_empty() || !skipped_block {
        let texts = messages.iter().filter_map(|it| match it {
            Message::Said { text, .. } => Some(text.as_str()),
            _ => None,
        });
        let text = texts.collect::<Vec<_>>().join("\n");
        let id = message["toolCallId"].as_str().map(str::to_owned);
        let failed = message["isError"] == Value::Bool(true);
        builder.say(Message::Result { id, text, failed });
    }
}

fn call(block: &Value) -> Option<Message> {
    let name = block["name"].as_str().filter(|it| !it.trim().is_empty())?;
    let arguments = block.get("arguments").filter(|it| it.is_object())?;
    let about = [
        "file_path",
        "path",
        "command",
        "pattern",
        "description",
        "skill",
    ];
    let body = body_of(Some(arguments), &about);
    let tool = tool(name, &body, input_of(Some(arguments)));
    let id = block["id"].as_str().map(str::to_owned);
    Some(Message::Call { id, tool })
}
