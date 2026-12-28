//! As much of `agy` as a fork meets: `agy -p` with one JSON object a line both ways, and `agy acp`, which alone can fork.
//! With `FAKE_FORK_MS` that takes this long.

use serde_json::{Value, json};
use std::io::{Write, stdin, stdout};
use std::time::Duration;

fn lines() -> impl Iterator<Item = Value> {
    let lines = stdin().lines().map_while(Result::ok);
    lines.map(|line| serde_json::from_str(&line).expect("JSON"))
}

fn say(line: &Value) {
    writeln!(stdout(), "{line}").expect("the shim reads this");
}

pub fn server() {
    for asked in lines() {
        let result = match asked["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "fork": {} } },
            }),
            Some("session/fork") => {
                let limit =
                    std::env::var("FAKE_FORK_MS").map_or(0, |it| it.parse().expect("a number"));
                std::thread::sleep(Duration::from_millis(limit));
                json!({ "sessionId": format!("forked-{}", std::process::id()) })
            }
            other => panic!("a fork needs no {other:?}"),
        };
        say(&json!({ "jsonrpc": "2.0", "id": asked["id"], "result": result }));
    }
}

pub fn headless(conversation: Option<&str>) {
    let new = || format!("begun-{}", std::process::id());
    let id = conversation.map_or_else(new, str::to_owned);
    say(&json!({ "event": "init", "conversation_id": id, "init": {} }));
    for message in lines() {
        let step = |step: Value| {
            let mut step = step;
            step["conversation_id"] = json!(id);
            say(&json!({ "event": "step_update", "step_update": step }));
        };
        step(json!({ "step_index": 0, "state": "DONE", "step_type": "user_input" }));
        let text = message["message"]["content"].as_str().expect("text");
        step(
            json!({ "step_index": 1, "state": "DONE", "step_type": "agent_response", "text_delta": text }),
        );
        let result = json!({ "conversation_id": id, "status": "SUCCESS", "response": text });
        say(&json!({ "event": "result", "result": result }));
    }
}
