//! Stands in for the APIs of Anthropic, OpenAI (both kinds) and Gemini, so that the real CLIs run the tools that a test
//! names, without a model: what they allow is all theirs, and costs nothing.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// A tool by its name, with its arguments. Codex takes a text for a tool with one of its own kind, and has the tools of an MCP
/// server in a namespace: `namespace/tool`.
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
    /// What it was asked with, less the questions that come without tools, as for a title.
    asked: Vec<Value>,
    /// What it signed in with, each once.
    keys: BTreeSet<String>,
    is_over: bool,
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
            is_over: false,
        }));
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if shared.lock().unwrap().is_over {
                    break;
                }
                let state = Arc::clone(&shared);
                std::thread::spawn(move || {
                    let _ = serve(&stream, &state);
                });
            }
        });
        Self { url, state }
    }

    /// The same model for whatever goes on from here.
    #[allow(dead_code, reason = "not every test needs it")]
    pub fn then(&self, calls: Vec<Call>) {
        let mut state = self.state.lock().unwrap();
        state.prefix += "then_";
        state.calls = calls;
        state.issued = 0;
        state.results.clear();
        state.asked.clear();
    }

    pub fn asked(&self) -> Vec<Value> {
        self.state.lock().unwrap().asked.clone()
    }

    #[allow(dead_code, reason = "not every test needs it")]
    pub fn keys(&self) -> Vec<String> {
        self.state.lock().unwrap().keys.iter().cloned().collect()
    }

    #[allow(dead_code, reason = "not every test needs it")]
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

/// A test may have a hundred of these, and macOS gives a process 256 open files.
impl Drop for ScriptedModel {
    fn drop(&mut self) {
        if let Ok(mut state) = self.state.lock() {
            state.is_over = true;
        }
        let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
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
    if first.starts_with("GET /v1beta/models") {
        let model = json!({
            "name": "models/gemini-4-neon", "displayName": "scripted", "inputTokenLimit": 1_000_000,
            "outputTokenLimit": 8_192, "supportedGenerationMethods": ["generateContent"],
        });
        let models = json!({ "models": [model] });
        return Some(("200 OK", "application/json", models.to_string()));
    }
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
    let has_any_tool = asked["tools"].as_array().is_some_and(|it| !it.is_empty());
    // Codex names its tools somewhere else.
    if has_any_tool || path.contains("/responses") {
        state.asked.push(asked.clone());
    }
    let unnamed = match path {
        _ if path.contains("/chat/completions") => {
            learn(
                asked["messages"].as_array()?,
                "tool_call_id",
                "content",
                state,
            );
            Some(as_completions(state, has_any_tool))
        }
        _ if path.contains("GenerateContent") => {
            for message in asked["contents"].as_array()? {
                let parts = message["parts"].as_array().into_iter().flatten();
                let answers: Vec<_> = parts.map(|it| it["functionResponse"].clone()).collect();
                learn(&answers, "id", "response", state);
            }
            let last = asked["contents"].as_array()?.last()?.to_string();
            // Antigravity asks for a summary with its tools there.
            let may_call = has_any_tool && !last.contains("Do not call any tools");
            Some(as_gemini(state, may_call, &asked["contents"]))
        }
        _ => None,
    };
    if let Some(events) = unnamed {
        let lines = events.iter().map(|event| format!("data: {event}\n\n"));
        return Some(("200 OK", "text/event-stream", lines.collect()));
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

/// The next call, with its ID, unless it is over or this isn't the conversation itself.
fn next(state: &mut State, has_tools: bool) -> Option<(String, Call)> {
    let at = has_tools.then(|| state.issue())?;
    let call = state.calls.get(at)?.clone();
    Some((format!("{}{at}", state.prefix), call))
}

fn as_completions(state: &mut State, has_tools: bool) -> Vec<String> {
    let (delta, why) = match next(state, has_tools) {
        Some((id, (tool, arguments))) => {
            let function = json!({ "name": tool, "arguments": arguments.to_string() });
            let call = json!({ "index": 0, "id": id, "type": "function", "function": function });
            (
                json!({ "role": "assistant", "tool_calls": [call] }),
                "tool_calls",
            )
        }
        None => (json!({ "role": "assistant", "content": "done" }), "stop"),
    };
    let chunk = |delta: Value, why: Value| {
        let choice = json!({ "index": 0, "delta": delta, "finish_reason": why });
        json!({
            "id": "c", "object": "chat.completion.chunk", "created": 1, "model": "scripted", "choices": [choice],
            "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 },
        })
        .to_string()
    };
    vec![
        chunk(delta, Value::Null),
        chunk(json!({}), json!(why)),
        "[DONE]".to_owned(),
    ]
}

fn as_gemini(state: &mut State, has_tools: bool, asked: &Value) -> Vec<String> {
    let part = match next(state, has_tools) {
        Some((id, (tool, arguments))) => {
            json!({ "functionCall": { "id": id, "name": tool, "args": arguments } })
        }
        None => json!({ "text": "done" }),
    };
    let tokens = asked.to_string().len() / 4;
    let answer = json!({
        "candidates": [{ "index": 0, "finishReason": "STOP", "content": { "role": "model", "parts": [part] } }],
        // By this Antigravity decides when to summarize.
        "usageMetadata": { "promptTokenCount": tokens, "candidatesTokenCount": 1, "totalTokenCount": tokens + 1 },
    });
    vec![answer.to_string()]
}

fn as_openai(state: &mut State) -> Vec<Value> {
    let at = state.issue();
    let id = format!("{}{at}", state.prefix);
    let item = match state.calls.get(at) {
        Some((tool, Value::String(input))) => json!({
            "type": "custom_tool_call", "name": tool, "input": input,
            "id": format!("item_{at}"), "call_id": id, "status": "completed",
        }),
        Some((tool, arguments)) => {
            let mut item = json!({
                "type": "function_call", "name": tool, "arguments": arguments.to_string(),
                "id": format!("item_{at}"), "call_id": id, "status": "completed",
            });
            if let Some((namespace, tool)) = tool.split_once('/') {
                item["namespace"] = json!(namespace);
                item["name"] = json!(tool);
            }
            item
        }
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
