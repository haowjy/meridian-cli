//! The tables `session_message` and `session_part` of its database, as OpenCode 2 writes them. When it was updated from version 1, it copied
//! that one's conversations there.

use crate::transcript::text::{body_of, first_text, input_of, some, text_of, tool};
use crate::transcript::{Builder, Conversations, Database, Kept, Message, Speaker};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io;

pub static CONVERSATIONS: Conversations = Conversations {
    kept: Kept::InDatabase { has, all, read },
    gives: |id| id.starts_with("ses_"),
    readable: str::to_owned,
};

fn tables(database: &dyn Database) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    let query = "SELECT name FROM sqlite_master WHERE type = 'table'";
    database.rows(query, &[], &mut |row| {
        names.extend(row[0].map(str::to_owned));
    })?;
    Ok(names)
}

fn has(database: &dyn Database, id: &str) -> io::Result<bool> {
    let mut is_there = false;
    if tables(database)?.iter().any(|it| it == "session_v2") {
        let query = "SELECT id FROM session_v2 WHERE id = ?";
        database.rows(query, &[id], &mut |_| is_there = true)?;
    }
    Ok(is_there)
}

fn all(database: &dyn Database) -> io::Result<HashMap<String, String>> {
    let tables = tables(database)?;
    let has_table = |name: &str| tables.iter().any(|it| it == name);
    let mut all = HashMap::new();
    if has_table("session_v2") {
        // `time_updated` of a session stays when a message of it is written, and the number of its last event doesn't.
        let last = match has_table("event_sequence") {
            true => "SELECT seq FROM event_sequence WHERE aggregate_id = s.id",
            false => "SELECT max(seq) FROM session_message WHERE session_id = s.id",
        };
        let query = format!("SELECT id, CAST(({last}) AS TEXT) FROM session_v2 s");
        database.rows(&query, &[], &mut |row| {
            if let Some(id) = row[0] {
                all.insert(id.to_owned(), row[1].unwrap_or_default().to_owned());
            }
        })?;
    }
    Ok(all)
}

fn read(database: &dyn Database, id: &str, builder: &mut Builder) -> io::Result<()> {
    builder.set_id(id);
    // Before there was a table for them, a message had all of its parts itself. By the order of the index on `seq`, so nothing is sorted.
    let query = match tables(database)?.iter().any(|it| it == "session_part") {
        true => {
            "SELECT m.id, m.type, m.data, p.data FROM session_message m
             LEFT JOIN session_part p ON p.session_id = m.session_id AND p.message_id = m.id
             WHERE m.session_id = ? ORDER BY m.seq, m.time_created, m.id, p.ordinal"
        }
        false => {
            "SELECT id, type, data, NULL FROM session_message
             WHERE session_id = ? ORDER BY seq, time_created, id"
        }
    };
    let mut last: Option<Row> = None;
    database.rows(query, &[id], &mut |row| {
        let [id, kind, data, part] = row else {
            return;
        };
        let id = id.unwrap_or_default();
        if last.as_ref().is_none_or(|it| it.id != id)
            && let Some(done) = last.replace(Row {
                id: id.to_owned(),
                kind: kind.unwrap_or_default().to_owned(),
                data: parsed(data.unwrap_or_default(), builder),
                parts: Vec::new(),
            })
        {
            done.tell(builder);
        }
        if let (Some(row), Some(part)) = (&mut last, part) {
            row.parts.push(parsed(part, builder));
        }
    })?;
    if let Some(done) = last {
        done.tell(builder);
    }
    Ok(())
}

fn parsed(json: &str, builder: &mut Builder) -> Value {
    match crate::transcript::lines::object(json.as_bytes(), &|_, _| true) {
        Some(fields) => Value::Object(fields),
        None => {
            builder.mark_incomplete();
            Value::Object(Map::new())
        }
    }
}

struct Row {
    id: String,
    kind: String,
    data: Value,
    parts: Vec<Value>,
}

impl Row {
    fn tell(self, builder: &mut Builder) {
        let by = match self.kind.as_str() {
            "user" => Speaker::User,
            // Such as the text of a file that the person named.
            "synthetic" => Speaker::Injected,
            "assistant" => {
                let own = self.data["content"].as_array().into_iter().flatten();
                let parts = own.chain(&self.parts).filter(|it| it.is_object());
                return parts.for_each(|it| tell_part(it, builder));
            }
            _ => return,
        };
        if let Some(text) = some(text_of(&self.data["text"])) {
            builder.say(Message::Said { by, text });
        }
    }
}

fn tell_part(part: &Value, builder: &mut Builder) {
    let Some(kind) = part["type"].as_str() else {
        return builder.mark_incomplete();
    };
    match kind {
        "text" => match part["text"].as_str().map(str::trim) {
            Some("") => {}
            Some(text) => builder.say(Message::Said {
                by: Speaker::Assistant,
                text: text.to_owned(),
            }),
            None => builder.mark_incomplete(),
        },
        "tool" => tell_call(part, builder),
        _ => {}
    }
}

fn tell_call(part: &Value, builder: &mut Builder) {
    let state = &part["state"];
    // One that failed isn't shown, nor one that still runs.
    if state["status"] != "completed" {
        return;
    }
    let texts = |blocks: &Value| {
        let blocks = blocks.as_array().into_iter().flatten();
        let blocks = blocks.filter(|it| it["type"] == "text");
        let texts = blocks.filter_map(|it| some(it["text"].as_str()?.trim().to_owned()));
        some(texts.collect::<Vec<_>>().join("\n"))
    };
    let own = state["output"].as_str().map(|it| it.trim().to_owned());
    let output = own.or_else(|| texts(&state["content"]));
    let output = output.and_then(some).or_else(|| {
        let shown = state["metadata"]["output"].as_str()?;
        some(shown.trim().to_owned())
    });
    let failed = state["metadata"]["exit"]
        .as_i64()
        .is_some_and(|code| code != 0)
        || state["metadata"].get("error").is_some_and(|it| {
            !it.is_null() && it != &Value::Bool(false) && it.as_str() != Some("")
        });
    let fields = part.as_object();
    let text = |keys: &[&str]| fields.and_then(|it| first_text(it, keys));
    let name = text(&["name"])
        .or_else(|| text(&["tool"]))
        .unwrap_or("tool");
    let id = text(&["callID", "call_id", "id"]).map(str::to_owned);
    let input = state.get("input").filter(|it| it.is_object());
    let about = [
        "command",
        "filePath",
        "file_path",
        "path",
        "pattern",
        "description",
    ];
    let body = body_of(input, &about);
    let tool = tool(name, &body, input_of(input));
    builder.say(Message::Call {
        id: id.clone(),
        tool,
    });
    if let Some(text) = output {
        builder.say(Message::Result { id, text, failed });
    }
}
