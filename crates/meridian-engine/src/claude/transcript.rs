//! `<store>/projects/<project>/<ID>.jsonl`. A subagent's is a file of its own, below its session's directory.

use crate::transcript::lines::{Fields, each_object};
use crate::transcript::text::{body_of, input_of, is_truthy, some, text_of, tool};
use crate::transcript::{
    Builder, Conversations, Kept, Message, Speaker, entries_of, is_space, is_uuid, squeezed,
    stem_of, strip,
};
use serde_json::Value;
use std::collections::HashMap;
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
        id_in: |line| line.get("sessionId")?.as_str(),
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
        "type" => true,
        "message" | "tool_use_result" => is_any_of(&["assistant", "user"]),
        "isMeta" | "isSynthetic" | "isCompactSummary" | "origin" => is_any_of(&["user"]),
        "attachment" => is_any_of(&["attachment"]),
        "data" => is_any_of(&["progress"]),
        "content" | "text" => is_any_of(&["assistant", "user", "system"]),
        "subtype" | "summary" | "handoff" => is_any_of(&["system"]),
        _ => false,
    }
}

fn read(file: File, builder: &mut Builder) -> io::Result<()> {
    // The last line was a compaction that says nothing itself.
    let mut awaits_summary = false;
    each_object(&file, wants, |line| {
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
                let is_summary = is_truthy(line.get("isCompactSummary"))
                    || has_waited && is_truthy(line.get("isSynthetic"));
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
    })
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
            Some(Message::call(id_in(block, "id"), name, &body, tool))
        }
        Some("tool_result") if !is_agents => Some(Message::Result {
            id: id_in(block, "tool_use_id"),
            text: text_of(&block["content"]),
        }),
        Some("text") => said(text_of(&block["text"])),
        _ => said(text_of(block)),
    };
    let messages = |content: &Value| -> Vec<_> {
        match content {
            Value::Array(blocks) => blocks.iter().filter_map(message).collect(),
            text => said(text_of(text)).into_iter().collect(),
        }
    };
    let whole = line.get("message");
    let content = whole.and_then(|it| it.get("content"));
    // The others are where older versions had it.
    let text = whole.filter(|it| it.is_string());
    let places = [content, line.get("content"), text.or(line.get("text"))];
    let mut found = places.into_iter().flatten().map(messages);
    let found = found.find(|it| !it.is_empty()).unwrap_or_default();
    let result = line.get("tool_use_result").map(text_of).and_then(some);
    match result.filter(|_| found.is_empty() && !is_agents) {
        Some(text) => vec![Message::Result { id: None, text }],
        None => found,
    }
}

fn id_in(block: &Value, name: &str) -> Option<String> {
    let id = strip(block[name].as_str()?);
    some(id.to_owned())
}

/// Commands, `!` shells, reminders and long output come in tags of Claude's.
fn readable(text: &str) -> String {
    let mut text = text.to_owned();
    if !text.contains('<') {
        return text;
    }
    text = beside_each_other(&text);
    text = blocks(
        &text,
        &["command-name", "command-args", "command-message"],
        command,
    );
    for hidden in ["local-command-caveat", "system-reminder", "usage"] {
        text = replace(&text, hidden, |_| String::new());
    }
    text = replace(&text, "local-command-stdout", |it| {
        strip(&without_ansi(it)).to_owned()
    });
    text = replace(&text, "bash-input", |it| {
        strip(&format!("$ {}", strip(it))).to_owned()
    });
    text = blocks(&text, &["bash-stdout", "bash-stderr"], shell_output);
    text = replace(&text, "system_notification", notification);
    for shown in ["user_query", "persisted-output"] {
        text = replace(&text, shown, |it| strip(it).to_owned());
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

/// A shell's output begins on a line of its own.
fn beside_each_other(text: &str) -> String {
    const END: &str = "</bash-input>";
    let mut parts = text.split(END);
    let mut joined = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        joined += END;
        let output = part.trim_start_matches(is_space);
        let is_output = ["<bash-stdout>", "<bash-stderr>"].iter();
        match is_output.clone().any(|it| output.starts_with(it)) {
            true => joined = joined + "\n" + output,
            false => joined += part,
        }
    }
    joined
}

/// Each run of these tags with only space between, and around it, is replaced as one. `by` is given all of it.
fn blocks(text: &str, names: &[&str], by: fn(&str) -> String) -> String {
    // One may end with another's.
    let end_of = |text: &str| {
        let opened = names.iter().find_map(|name| {
            let open = format!("<{name}>");
            text.starts_with(&open).then_some(open.len())
        })?;
        let ends = names.iter().filter_map(|name| {
            let close = format!("</{name}>");
            Some(opened + text[opened..].find(&close)? + close.len())
        });
        ends.min()
    };
    let mut replaced = String::new();
    let mut rest = text;
    loop {
        let starts = names
            .iter()
            .filter_map(|name| rest.find(&format!("<{name}>")));
        let Some(first) = starts.min() else {
            return replaced + rest;
        };
        let mut end = first;
        while let Some(length) = end_of(&rest[end..]) {
            end += length;
            let after = rest[end..].trim_start_matches(is_space);
            end = rest.len() - after.len();
        }
        if end == first {
            return replaced + rest;
        }
        let before = rest[..first].trim_end_matches(is_space);
        replaced += before;
        replaced += &by(&rest[before.len()..end]);
        rest = &rest[end..];
    }
}

/// The tags in a text by their names. Of two with one name the last counts.
fn tags<'a>(text: &'a str, names: &[&'static str]) -> HashMap<&'static str, &'a str> {
    let all = in_order(text, names).into_iter();
    all.collect()
}

fn in_order<'a>(text: &'a str, names: &[&'static str]) -> Vec<(&'static str, &'a str)> {
    let mut found = Vec::new();
    let mut rest = text;
    loop {
        let next = names
            .iter()
            .filter_map(|name| Some((*name, tag(rest, name)?)));
        let Some((name, (_, inside, end))) = next.min_by_key(|(_, it)| it.0) else {
            return found;
        };
        found.push((name, inside));
        rest = &rest[end..];
    }
}

fn command(block: &str) -> String {
    let tags = tags(block, &["command-name", "command-args", "command-message"]);
    let text = |name| tags.get(name).map(|it| squeezed(it)).unwrap_or_default();
    let name = tags.get("command-name").map_or("", |it| strip(it));
    let words = match name {
        "" => [text("command-message"), text("command-args")],
        _ => {
            let name = name.trim_start_matches('/');
            let name = Some(name).filter(|it| !it.is_empty()).unwrap_or("command");
            [format!("/{name}"), text("command-args")]
        }
    };
    let words = words.into_iter().filter(|it| !it.is_empty());
    words.collect::<Vec<_>>().join(" ")
}

fn shell_output(block: &str) -> String {
    let parts = in_order(block, &["bash-stdout", "bash-stderr"]);
    let shown = parts.iter().filter_map(|(name, text)| {
        let text = some(strip(text).to_owned())?;
        Some(match *name {
            "bash-stdout" => text,
            _ => format!("stderr: {text}"),
        })
    });
    let shown = shown.collect::<Vec<_>>().join("\n");
    let is_all_stdout = !parts.is_empty() && parts.iter().all(|it| it.0 == "bash-stdout");
    let shown = match shown.is_empty() {
        true if is_all_stdout => "(no output)".to_owned(),
        _ => shown,
    };
    let begins_a_line = block.split('<').next().is_some_and(|it| it.contains('\n'));
    match begins_a_line && !shown.is_empty() {
        true => format!("\n{shown}"),
        false => shown,
    }
}

fn notification(text: &str) -> String {
    let tags = tags(text, &["status", "summary"]);
    let known = ["status", "summary"].map(|it| tags.get(it).map(|it| squeezed(it)));
    let known: Vec<_> = known.into_iter().flatten().filter_map(some).collect();
    let said = match known.is_empty() {
        true => squeezed(text),
        false => known.join(" — "),
    };
    some(said).map_or_else(String::new, |it| format!("[notification: {it}]"))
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
