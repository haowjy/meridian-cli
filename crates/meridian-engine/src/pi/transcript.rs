//! `<store>/<project>/<time>_<ID>.jsonl`, or without the project where a variable names the directory. Each entry names the one before it, and
//! where a person went back, the file has branches. Pi goes on with the one that ends last, so that is read.

use crate::transcript::lines::{Fields, each_line, object};
use crate::transcript::text::{body_of, input_of, some, text_of, tool};
use crate::transcript::{
    Builder, Conversations, Kept, Message, Speaker, entries_of, stem_of, strip,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub static CONVERSATIONS: Conversations = Conversations {
    kept: Kept::InFiles {
        find,
        all,
        begins_with: |line| {
            let id = line.get("id").and_then(Value::as_str);
            line.get("type") == Some(&json!("session")) && id.is_some_and(|it| !it.is_empty())
        },
        id_of: stem_of,
        read,
    },
    readable: str::to_owned,
};

/// Their names without `.jsonl`.
fn names(store: &Path) -> io::Result<Vec<(PathBuf, String)>> {
    let is_file = |it: &PathBuf| it.extension().is_some_and(|it| it == "jsonl");
    let (mut files, projects): (Vec<_>, Vec<_>) = entries_of(vec![store.to_owned()])?
        .into_iter()
        .partition(is_file);
    files.extend(entries_of(projects)?.into_iter().filter(is_file));
    let named = files.into_iter().filter_map(|it| {
        let name = stem_of(&it)?;
        Some((it, name))
    });
    Ok(named.collect())
}

fn find(store: &Path, id: &str) -> io::Result<Vec<PathBuf>> {
    let end = format!("_{id}");
    let names = names(store)?.into_iter();
    Ok(names
        .filter(|(_, name)| name.ends_with(&end))
        .map(|(file, _)| file)
        .collect())
}

/// The time before it has no `_`.
fn all(store: &Path) -> io::Result<Vec<String>> {
    let names = names(store)?;
    let ids = names.iter().filter_map(|(_, name)| name.split_once('_'));
    Ok(ids.map(|(_, id)| id.to_owned()).collect())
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

fn read(mut file: File, builder: &mut Builder) -> io::Result<()> {
    let mut entries: HashMap<String, Entry> = HashMap::new();
    let mut leaf = None;
    let mut has_header = false;
    each_line(&file, |at, line| {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        let is_named =
            |name: &str, _: &Fields| matches!(name, "type" | "id" | "parentId" | "version");
        let Some(fields) = object(line, &is_named) else {
            // One without its end is still in the writing.
            if line.ends_with(b"\n") {
                builder.miss("malformed_row");
            }
            return Ok(());
        };
        let text = |name| fields.get(name).and_then(Value::as_str);
        let kind = text("type").unwrap_or_default();
        if !has_header && entries.is_empty() {
            has_header = kind == "session";
            if has_header {
                if !matches!(fields.get("version").and_then(Value::as_u64), Some(3)) {
                    builder.miss("unsupported_dialect");
                }
                return Ok(());
            }
            builder.miss("missing_header");
        }
        let parent = fields.get("parentId");
        let (Some(id), Some(Value::String(_) | Value::Null)) = (text("id"), parent) else {
            builder.miss("invalid_entry");
            return Ok(());
        };
        if !KNOWN.contains(&kind) {
            builder.miss("unknown_type");
        }
        let entry = Entry {
            parent: text("parentId").map(str::to_owned),
            at,
            length: line.len(),
        };
        if entries.insert(id.to_owned(), entry).is_some() {
            builder.miss("duplicate_id");
        }
        leaf = Some(id.to_owned());
        Ok(())
    })?;
    let mut branch = Vec::new();
    while let Some(id) = leaf {
        // Taken out, so that a circle ends.
        let Some(entry) = entries.remove(&id) else {
            builder.miss("missing_parent");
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
