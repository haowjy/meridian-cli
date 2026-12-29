//! Stands in for the APIs of Claude and Codex, so that the real CLIs run the tools that a test names, without a model:
//! what they allow is all theirs, and costs nothing.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// A tool by its name, with its arguments. Codex takes a text for a tool with one of its own kind.
pub type Call = (&'static str, Value);

pub struct ScriptedModel {
    pub url: String,
    state: Arc<Mutex<State>>,
}

struct State {
    /// Begins the IDs of its calls: a conversation that goes on has those of another model too.
    prefix: String,
    calls: Vec<Call>,
    /// How many of them it has asked for.
    issued: usize,
    /// By the number of the call.
    results: BTreeMap<usize, String>,
    /// All that Claude asked, but for titles.
    asked: Vec<Value>,
    /// What it signed in with, each once.
    keys: BTreeSet<String>,
}

impl State {
    /// The number of the next call, or of none.
    fn issue(&mut self) -> usize {
        let at = self.issued;
        self.issued += 1;
        at
    }
}

impl ScriptedModel {
    /// It asks for one call after the other, and then says `done`. A subagent takes the next ones.
    pub fn new(calls: Vec<Call>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State {
            prefix: format!("call_{}_", listener.local_addr().unwrap().port()),
            calls,
            issued: 0,
            results: BTreeMap::new(),
            asked: Vec::new(),
            keys: BTreeSet::new(),
        }));
        let shared = Arc::clone(&state);
        // It ends with the test's process.
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = Arc::clone(&shared);
                std::thread::spawn(move || {
                    let _ = serve(&stream, &state);
                });
            }
        });
        Self { url, state }
    }

    pub fn asked(&self) -> Vec<Value> {
        self.state.lock().unwrap().asked.clone()
    }

    pub fn keys(&self) -> Vec<String> {
        self.state.lock().unwrap().keys.iter().cloned().collect()
    }

    /// Of each call what the CLI answered. A call that never ran has none.
    pub fn results(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let all = 0..state.calls.len();
        all.map(|at| {
            state
                .results
                .get(&at)
                .cloned()
                .unwrap_or("never ran".into())
        })
        .collect()
    }
}

fn serve(mut stream: &TcpStream, state: &Mutex<State>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    loop {
        let (mut first, mut length) = (String::new(), 0);
        if reader.read_line(&mut first)? == 0 {
            return Ok(());
        }
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let Some((name, value)) = line.split_once(':') else {
                break;
            };
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap();
            }
            if ["x-api-key", "authorization"].contains(&name.to_ascii_lowercase().as_str()) {
                let mut state = state.lock().unwrap();
                state.keys.insert(value.trim().to_owned());
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let asked = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let answer = answer(&first, &asked, &mut state.lock().unwrap());
        let (status, kind, text) = answer.unwrap_or(("404 Not Found", "text/plain", String::new()));
        let length = text.len();
        write!(
            stream,
            "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {length}\r\n\r\n{text}"
        )?;
    }
}

fn answer(
    first: &str,
    asked: &Value,
    state: &mut State,
) -> Option<(&'static str, &'static str, String)> {
    let path = first.split(' ').nth(1)?;
    if !first.starts_with("POST") {
        return None;
    }
    if path.contains("count_tokens") {
        return Some((
            "200 OK",
            "application/json",
            json!({ "input_tokens": 1 }).to_string(),
        ));
    }
    let events = match path.contains("/responses") {
        true => {
            learn(asked["input"].as_array()?, "call_id", "output", state);
            as_openai(state)
        }
        false => {
            // Claude asks a model for a title too, without tools.
            let tools = asked["tools"].as_array();
            let has_tools = tools.is_some_and(|it| it.iter().any(|tool| tool["name"] == "Bash"));
            for message in asked["messages"].as_array()? {
                if let Some(parts) = message["content"].as_array() {
                    learn(parts, "tool_use_id", "content", state);
                }
            }
            if has_tools {
                state.asked.push(asked.clone());
            }
            as_anthropic(state, has_tools)
        }
    };
    let lines = events.iter().map(|event| {
        let name = event["type"].as_str().unwrap();
        format!("event: {name}\ndata: {event}\n\n")
    });
    Some(("200 OK", "text/event-stream", lines.collect()))
}

fn learn(parts: &[Value], id: &str, field: &str, state: &mut State) {
    for part in parts {
        let call = part[id]
            .as_str()
            .and_then(|id| id.strip_prefix(&state.prefix));
        let result = match &part[field] {
            Value::Null => continue,
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        if let Some(at) = call.and_then(|it| it.parse().ok()) {
            state.results.insert(at, result);
        }
    }
}

fn as_openai(state: &mut State) -> Vec<Value> {
    let at = state.issue();
    let id = format!("{}{at}", state.prefix);
    let item = match state.calls.get(at) {
        Some((tool, Value::String(input))) => json!({
            "type": "custom_tool_call", "name": tool, "input": input,
            "id": format!("item_{at}"), "call_id": id, "status": "completed",
        }),
        Some((tool, arguments)) => json!({
            "type": "function_call", "name": tool, "arguments": arguments.to_string(),
            "id": format!("item_{at}"), "call_id": id, "status": "completed",
        }),
        None => json!({
            "type": "message", "role": "assistant", "id": format!("item_{at}"), "status": "completed",
            "content": [{ "type": "output_text", "text": "done", "annotations": [] }],
        }),
    };
    let usage = json!({ "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 });
    vec![
        json!({ "type": "response.created", "response": { "id": "r" } }),
        json!({ "type": "response.output_item.done", "output_index": 0, "item": item }),
        json!({ "type": "response.completed", "response": { "id": "r", "usage": usage } }),
    ]
}

fn as_anthropic(state: &mut State, has_tools: bool) -> Vec<Value> {
    let at = match has_tools {
        true => state.issue(),
        false => state.calls.len(),
    };
    let id = format!("{}{at}", state.prefix);
    let call = state.calls.get(at);
    let (block, delta, why) = match call {
        Some((tool, input)) => (
            json!({ "type": "tool_use", "id": id, "name": tool, "input": {} }),
            json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
            "tool_use",
        ),
        None => (
            json!({ "type": "text", "text": "" }),
            json!({ "type": "text_delta", "text": "done" }),
            "end_turn",
        ),
    };
    let usage = json!({ "input_tokens": 1, "output_tokens": 1 });
    let message = json!({
        "id": format!("msg_{at}"), "type": "message", "role": "assistant", "model": "scripted",
        "content": [], "stop_reason": null, "stop_sequence": null, "usage": usage,
    });
    vec![
        json!({ "type": "message_start", "message": message }),
        json!({ "type": "content_block_start", "index": 0, "content_block": block }),
        json!({ "type": "content_block_delta", "index": 0, "delta": delta }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": why, "stop_sequence": null }, "usage": usage }),
        json!({ "type": "message_stop" }),
    ]
}
