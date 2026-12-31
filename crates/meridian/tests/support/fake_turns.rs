//! The turns of the stand-in for `codex app-server`. `turn/start` begins one or joins the one that runs, which goes on until
//! `finish`. What it takes in it shows, and then saves in the thread's file. `next` says what goes otherwise with the next request
//! for a turn: `refuse` with this error, or `die`, before it takes anything in, once it has shown it or once it has saved it. To one that `is_unsaved` it
//! never answers, doesn't tell what it takes in, and leaves what it would save beside the thread's file, for the test to add.
//! `ask` has the server send this request of its own, and returns what it was answered.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Default)]
pub struct Turns(Mutex<State>);

#[derive(Default)]
struct State {
    /// By thread, the turn that runs.
    running: HashMap<String, String>,
    begun: u32,
    next: Value,
    asked: HashMap<String, Sender<Value>>,
}

impl Turns {
    /// Whether it is about a turn. Then it is answered.
    pub fn answer(&self, message: &Value, sender: &UnboundedSender<String>) -> bool {
        let params = &message["params"];
        let thread = params["threadId"].as_str().unwrap_or_default();
        let result = match message["method"].as_str() {
            None => {
                let id = message["id"].as_str().unwrap();
                let waiting = self.0.lock().unwrap().asked.remove(id).unwrap();
                waiting.send(message["result"].clone()).unwrap();
                return true;
            }
            Some("turn/start") => {
                if let Some(answer) = self.start(message, sender) {
                    let _ = sender.send(answer.to_string());
                }
                return true;
            }
            Some("next") => {
                self.0.lock().unwrap().next = params["is"].clone();
                json!({})
            }
            Some("finish") => {
                let turn = self.0.lock().unwrap().running.remove(thread).unwrap();
                save(thread, &json!({ "type": "task_complete", "turn_id": turn }));
                let turn = json!({ "id": turn, "status": "completed" });
                tell(sender, "turn/completed", thread, json!({ "turn": turn }));
                json!({})
            }
            Some("ask") => {
                let (answer, answered) = channel();
                let id = {
                    let mut state = self.0.lock().unwrap();
                    let id = format!("s{}", state.asked.len());
                    state.asked.insert(id.clone(), answer);
                    let turn = &state.running[thread];
                    let params = json!({ "threadId": thread, "turnId": turn });
                    let request = json!({ "id": id, "method": message["params"]["method"], "params": params });
                    sender.send(request.to_string()).unwrap();
                    id
                };
                let answer = answered.recv().unwrap();
                tell(
                    sender,
                    "serverRequest/resolved",
                    thread,
                    json!({ "requestId": id }),
                );
                answer
            }
            Some(_) => return false,
        };
        let answer = json!({ "id": message["id"], "result": result });
        let _ = sender.send(answer.to_string());
        true
    }

    fn start(&self, message: &Value, sender: &UnboundedSender<String>) -> Option<Value> {
        let mut state = self.0.lock().unwrap();
        let params = &message["params"];
        let thread = params["threadId"].as_str().unwrap();
        let is_prompt = params["input"].as_array().is_some_and(|it| !it.is_empty());
        let next = state.next.take();
        let dies = |when: &str| {
            if next["die"] == when {
                // What it said is still on its way.
                std::thread::sleep(Duration::from_millis(100));
                std::process::exit(9);
            }
        };
        dies("before");
        let running = state.running.get(thread).cloned();
        let refusal = match next["refuse"].as_str() {
            None if !is_prompt && running.is_some() => {
                Some("failed to submit turn input: EmptyInput")
            }
            refusal => refusal,
        };
        if let Some(refusal) = refusal {
            let error = json!({ "code": -32600, "message": refusal });
            return Some(json!({ "id": message["id"], "error": error }));
        }
        let is_new = running.is_none();
        let turn = running.unwrap_or_else(|| {
            state.begun += 1;
            format!("turn-{}-{}", std::process::id(), state.begun)
        });
        state.running.insert(thread.to_owned(), turn.clone());
        if is_new {
            let turn = json!({ "id": turn });
            tell(sender, "turn/started", thread, json!({ "turn": turn }));
        }
        let is_unsaved = next["is_unsaved"] == true;
        let taken_in = |item: Value| {
            if is_unsaved {
                return;
            }
            let params = json!({ "turnId": turn, "item": item });
            tell(sender, "item/completed", thread, params);
        };
        let mut texts = Vec::new();
        for (key, entry) in params["additionalContext"]
            .as_object()
            .into_iter()
            .flatten()
        {
            match key.as_str() {
                "automation_run" => taken_in(json!({
                    "type": "functionCallOutput", "kind": "automation", "output": entry["value"],
                })),
                _ => texts.push(&entry["value"]),
            }
        }
        if is_prompt {
            let id = &params["clientUserMessageId"];
            taken_in(json!({ "type": "userMessage", "clientId": id }));
        }
        dies("shown");
        let items = texts
            .into_iter()
            .map(|it| json!({ "type": "function_call_output", "output": it }));
        if is_unsaved {
            let lines: String = items.map(|it| line(&it)).collect();
            let file = super::history_file(thread);
            // Whole once it is there.
            std::fs::write(file.with_extension("part"), lines).unwrap();
            std::fs::rename(file.with_extension("part"), file.with_extension("unsaved")).unwrap();
            return None;
        }
        items.for_each(|it| save(thread, &it));
        dies("saved");
        let result = json!({ "turn": { "id": turn } });
        Some(json!({ "id": message["id"], "result": result }))
    }
}

fn tell(sender: &UnboundedSender<String>, method: &str, thread: &str, mut params: Value) {
    params["threadId"] = json!(thread);
    let _ = sender.send(json!({ "method": method, "params": params }).to_string());
}

fn save(thread: &str, payload: &Value) {
    let path = super::history_file(thread).with_extension("jsonl");
    let file = OpenOptions::new().create(true).append(true).open(path);
    write!(file.unwrap(), "{}", line(payload)).unwrap();
}

fn line(payload: &Value) -> String {
    format!("{}\n", json!({ "payload": payload }))
}
