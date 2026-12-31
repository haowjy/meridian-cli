//! `<store>/<program>/brain/<ID>/.system_generated/logs/transcript_full.jsonl`, a step on each line. Google documents none of it: this is what
//! `agy` 1.5.13 to 1.6.5 wrote. `transcript.jsonl` beside it has the same with its long texts cut.

use crate::transcript::lines::{Fields, each_object};
use crate::transcript::text::{first_text, input_of, json, some, tool};
use crate::transcript::{
    Builder, Conversations, Kept, Message, Speaker, ToolCall, entries_of, strip,
};
use serde_json::Value;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub static CONVERSATIONS: Conversations = Conversations {
    kept: Kept::InFiles {
        find,
        all,
        begins_with: |line| {
            line.get("step_index").is_some_and(Value::is_i64)
                && line.get("type").is_some_and(Value::is_string)
        },
        id_of,
        read,
    },
    readable: str::to_owned,
};

const BELOW: [&str; 3] = [".system_generated", "logs", "transcript_full.jsonl"];

fn brains(store: &Path) -> io::Result<Vec<PathBuf>> {
    let programs = entries_of(vec![store.to_owned()])?;
    Ok(programs.iter().map(|it| it.join("brain")).collect())
}

fn transcript_in(conversation: &Path) -> PathBuf {
    let mut path = conversation.to_owned();
    path.extend(BELOW);
    path
}

fn find(store: &Path, id: &str) -> io::Result<Vec<PathBuf>> {
    let brains = brains(store)?;
    let files = brains.iter().map(|it| transcript_in(&it.join(id)));
    Ok(files.filter(|it| it.is_file()).collect())
}

fn all(store: &Path) -> io::Result<Vec<String>> {
    let conversations = entries_of(brains(store)?)?;
    let files = conversations.iter().map(|it| transcript_in(it));
    Ok(files
        .filter(|it| it.is_file())
        .filter_map(|it| id_of(&it))
        .collect())
}

fn id_of(path: &Path) -> Option<String> {
    let conversation = path.ancestors().nth(BELOW.len())?;
    let is_one = path.ends_with(BELOW.iter().collect::<PathBuf>());
    let id = conversation.file_name()?.to_str()?;
    is_one.then(|| id.to_owned())
}

fn read(file: File, builder: &mut Builder) -> io::Result<()> {
    let wants = |name: &str, _: &Fields| {
        matches!(name, "type" | "source" | "content" | "error" | "tool_calls")
    };
    let mut is_first = true;
    each_object(&file, wants, |step| {
        let text = |name: &str| step.get(name).and_then(Value::as_str).map_or("", strip);
        let content = text("content");
        let mut say = |by, text: &str| {
            if !text.is_empty() {
                let text = text.to_owned();
                builder.say(Message::Said { by, text });
            }
        };
        match step.get("type").and_then(Value::as_str).unwrap_or_default() {
            "USER_INPUT" => {
                let said = inside(content, "USER_REQUEST");
                if text("source") != "USER_EXPLICIT" {
                    return say(Speaker::Injected, said);
                }
                // Only there Python Meridian put its instructions. Where a later one has them too, somebody quotes them.
                match instructions(said).filter(|_| std::mem::take(&mut is_first)) {
                    Some((setup, task)) => {
                        say(Speaker::User, task);
                        builder.suggest_setup(|| some(setup.to_owned()));
                    }
                    None => say(Speaker::User, said),
                }
                is_first = false;
            }
            "SYSTEM_MESSAGE" => say(Speaker::Injected, inside(content, "SYSTEM_MESSAGE")),
            "PLANNER_RESPONSE" => {
                say(Speaker::Assistant, content);
                let calls = step.get("tool_calls").and_then(Value::as_array);
                let calls = calls.into_iter().flatten().filter_map(call);
                calls.for_each(|it| builder.say(it));
            }
            "GENERIC" => builder.say(Message::Result {
                id: None,
                text: strip(without_times(content)).to_owned(),
            }),
            "CHECKPOINT" => builder.compact(some(content.to_owned())),
            "ERROR_MESSAGE" => {
                let said = [content, text("error")];
                if let Some(said) = said.into_iter().find(|it| !it.is_empty()) {
                    builder.say(Message::Note(said.to_owned()));
                }
            }
            _ => builder
                .leave_out("Unrecognised Antigravity transcript entry; rendering is incomplete."),
        }
    })
}

/// What is between a tag's two lines. The instructions of `agy` speak of these tags in the middle of a line.
fn inside<'a>(text: &'a str, tag: &str) -> &'a str {
    let begins_line = |at: usize| at == 0 || text.as_bytes()[at - 1] == b'\n';
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut opens = text.match_indices(&open).map(|it| it.0);
    let mut closes = text.rmatch_indices(&close).map(|it| it.0);
    let start = opens.find(|at| begins_line(*at)).map(|it| it + open.len());
    let end = closes.find(|at| begins_line(*at));
    let inside = start.zip(end).and_then(|(start, end)| text.get(start..end));
    strip(inside.unwrap_or(text))
}

/// Each result begins with when it was made.
fn without_times(text: &str) -> &str {
    let mut rest = text;
    while rest.starts_with("Created At: ") || rest.starts_with("Completed At: ") {
        let Some((_, after)) = rest.split_once('\n') else {
            break;
        };
        rest = after;
    }
    rest
}

/// What Python Meridian told a spawn ahead of its task, and the task. The second is how that ended before it had a mark.
fn instructions(text: &str) -> Option<(&str, &str)> {
    const END: &str = "<!-- meridian:instructions-end -->";
    const OLDER_END: &str = "# Report\n\n\
        **IMPORTANT - Your final assistant message must be the run report.**\n\n\
        Provide a plain markdown report in your final assistant message.\n\n\
        Include: what was done, key decisions made, files created/modified, \
        verification results, and any issues or blockers.";
    let (told, task) = text.split_once(END).or_else(|| {
        let end = text.find(OLDER_END)? + OLDER_END.len();
        Some(text.split_at(end))
    })?;
    Some((strip(told), strip(task)))
}

fn call(call: &Value) -> Option<Message> {
    let name = strip(call["name"].as_str()?);
    if name.is_empty() {
        return None;
    }
    let arguments = call["args"].as_object();
    let text = |key: &str| {
        arguments
            .and_then(|it| first_text(it, &[key]))
            .unwrap_or("")
    };
    let input = arguments.and_then(|_| input_of(call.get("args")));
    let about = [
        "CommandLine",
        "Path",
        "query",
        "Prompt",
        "Message",
        "toolSummary",
    ];
    let body = about.map(text).into_iter().find(|it| !it.is_empty());
    let body = body.unwrap_or_default();
    let named = |kind: &str, body: String| ToolCall {
        name: kind.to_owned(),
        body,
        input: input.clone(),
    };
    let tool = match name {
        "run_command" => named("bash", body.to_owned()),
        "read_file" => named("read", body.to_owned()),
        "write_file" => named("write", body.to_owned()),
        "edit_file" => named("edit", body.to_owned()),
        "call_mcp_tool" => {
            let given = json(&call["args"]["Arguments"]);
            let what = format!("{}.{} {given}", text("ServerName"), text("ToolName"));
            named("mcp", what)
        }
        _ => tool(name, body, input),
    };
    let about = tool.body.clone();
    Some(Message::call(None, name, &about, tool))
}
