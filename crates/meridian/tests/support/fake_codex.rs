//! What a Codex TUI and its app-server do that Meridian sees, as `codex --remote` and `codex app-server
//! --listen`. The TUI sends each line typed at it as a message, and prints every answer. The server runs
//! `shell` and `tool` in a thread as an agent there would: Meridian, with Codex's own environment and
//! `_meta`. `turn` only says that an execution started or ended. What a thread's agent was told is kept in Meridian's home, as
//! Codex keeps it: what is added to its history or `summarize` replaces it, the latter by what the thread was last opened
//! with, and `told` returns it. The turns that a person or Meridian begins are in `fake_turns.rs`.
//!
//! As `codex app-server --stdio` it runs one spawn, and answers a message with what that thread's agent was told. While
//! there is a file `gone` in Meridian's home, it is killed as soon as something is added to the history. While there is one
//! `held`, neither of them adds anything, and `asked-to-add` is there once they are to.

#[path = "fake_turns.rs"]
mod fake_turns;

use fake_turns::Turns;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write, stdin, stdout};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async, client_async};

/// Every message goes through here, both ways, until the other side is gone. Never with a read timeout: on Windows a socket on which
/// one has expired can fail at a later read, with error 997.
async fn talk(
    socket: WebSocketStream<TcpStream>,
    mut sends: UnboundedReceiver<String>,
    hear: impl Fn(&str),
) {
    let (mut write, mut read) = socket.split();
    loop {
        tokio::select! {
            Some(message) = sends.recv() => {
                if write.send(Message::text(message)).await.is_err() {
                    return;
                }
            }
            message = read.next() => match message {
                Some(Ok(Message::Text(text))) => hear(&text),
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return,
            },
        }
    }
}

fn runtime() -> Runtime {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all().build().unwrap()
}

fn address(url: &str) -> &str {
    url.strip_prefix("ws://").expect("a WebSocket's URL")
}

pub fn tui(url: &str, secret_variable: &str, resume: Option<&str>) {
    let secret = std::env::var(secret_variable).expect("the secret");
    let mut request = url.into_client_request().unwrap();
    let bearer = format!("Bearer {secret}").parse().unwrap();
    request.headers_mut().insert("Authorization", bearer);
    let runtime = runtime();
    let (socket, _) = runtime.block_on(async {
        let stream = TcpStream::connect(address(url)).await.unwrap();
        let opened = client_async(request, stream).await;
        opened.expect("the proxy lets it in")
    });
    let (sender, sends) = unbounded_channel();
    std::thread::spawn(move || {
        runtime.block_on(talk(socket, sends, |message| {
            let message: Value = serde_json::from_str(message).unwrap();
            // One without a turn is the shim's, for the person.
            let is_event = message["id"].is_null() && message["params"]["turnId"] != "meridian";
            if !is_event {
                let _ = writeln!(stdout(), "{message}");
            }
        }));
        let _ = writeln!(stdout(), "DISCONNECTED");
    });
    let _ = writeln!(stdout(), "READY {}", std::process::id());
    let open = match resume {
        Some(id) => {
            // Codex takes longer still, and all of Meridian is there before it.
            std::thread::sleep(Duration::from_millis(500));
            json!({ "id": 1, "method": "thread/resume", "params": { "threadId": id } })
        }
        None => json!({ "id": 1, "method": "thread/start", "params": {} }),
    };
    sender.send(open.to_string()).unwrap();
    for line in stdin().lines().map_while(Result::ok) {
        match line.strip_prefix("exit ") {
            Some(code) => std::process::exit(code.parse().expect("a number")),
            None => sender.send(line).unwrap(),
        }
    }
}

struct Server {
    /// Meridian's MCP server, as the command line has it.
    meridian: String,
    variables: Vec<String>,
    threads: AtomicU32,
    /// Of each thread: what goes to its own MCP server, and whoever waits for an answer of that.
    tools: Mutex<HashMap<String, Tool>>,
    turns: Turns,
}

type Waiting = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

struct Tool {
    stdin: std::process::ChildStdin,
    waiting: Waiting,
    calls: u64,
}

pub fn server(url: &str, secret_sha256: &str, config: &str) {
    let part = |name: &str, end: &str| {
        let (_, after) = config.split_once(name).expect("a table with it");
        after.split_once(end).expect("its end").0.to_owned()
    };
    // Every user of the machine can read them.
    let shows = |it: String| it.contains("developer_instructions");
    assert!(!std::env::args().any(shows), "they are an argument");
    let server = Arc::new(Server {
        meridian: serde_json::from_str(&part("command=", ",args=")).unwrap(),
        variables: serde_json::from_str(&part("env_vars=", ",tools=")).unwrap(),
        threads: AtomicU32::new(0),
        tools: Mutex::default(),
        turns: Turns::default(),
    });
    let listener = TcpListener::bind(address(url)).unwrap();
    let port = listener.local_addr().unwrap().port();
    // In color, as where the environment asks for it.
    eprintln!(
        "codex app-server (WebSockets)\n  \x1b[2mlistening on:\x1b[0m \x1b[32mws://127.0.0.1:{port}\x1b[0m"
    );
    for stream in listener.incoming() {
        let (server, secret_sha256) = (server.clone(), secret_sha256.to_owned());
        std::thread::spawn(move || {
            let check = |request: &Request, response: Response| {
                let given = request.headers()["Authorization"].to_str().unwrap();
                let given = given.strip_prefix("Bearer ").unwrap();
                let hash = Sha256::digest(given)
                    .into_iter()
                    .map(|it| format!("{it:02x}"));
                assert_eq!(hash.collect::<String>(), secret_sha256);
                Ok(response)
            };
            let (sender, sends) = unbounded_channel();
            let hear = |message: &str| {
                let (server, sender) = (server.clone(), sender.clone());
                let message: Value = serde_json::from_str(message).unwrap();
                std::thread::spawn(move || server.answer(message, &sender));
            };
            runtime().block_on(async {
                let stream = stream.unwrap();
                stream.set_nonblocking(true).unwrap();
                let stream = TcpStream::from_std(stream).unwrap();
                let socket = accept_hdr_async(stream, check).await.unwrap();
                talk(socket, sends, hear).await;
            });
        });
    }
}

fn history_file(thread: &str) -> PathBuf {
    let home = std::env::var_os("MERIDIAN_NEXT_HOME").expect("a home");
    PathBuf::from(home).join(format!("{thread}.history"))
}

fn history(thread: &str) -> Option<Value> {
    let kept = std::fs::read(history_file(thread)).ok()?;
    Some(serde_json::from_slice(&kept).unwrap())
}

fn keep_history(thread: &str, history: &Value) {
    std::fs::write(history_file(thread), history.to_string()).unwrap();
}

fn open_thread(method: &str, params: &Value, number: u32) -> Value {
    let thread = params["threadId"].as_str().unwrap_or_default();
    let id = match method {
        "thread/resume" => thread.to_owned(),
        _ => format!("thread-{}-{number}", std::process::id()),
    };
    let opened_with = params["developerInstructions"].clone();
    let from = match method {
        "thread/fork" => json!(thread),
        _ => history(thread).map_or(Value::Null, |it| it["forked_from"].clone()),
    };
    let before = history(thread).unwrap_or(json!({ "told": opened_with, "added": 0 }));
    let (told, added) = (&before["told"], &before["added"]);
    let all =
        json!({ "told": told, "added": added, "opened_with": opened_with, "forked_from": from });
    keep_history(&id, &all);
    json!({ "thread": {
        "id": id,
        "path": history_file(&id).with_extension("jsonl"),
        "ephemeral": params["ephemeral"] == true,
        "parentThreadId": params["parent"],
        "forkedFromId": from,
        "status": { "type": "idle" },
        "told": opened_with,
    }, "activePermissionProfile": { "id": params["config"]["default_permissions"] } })
}

fn add_to_history(params: &Value) -> Value {
    let file = |name: &str| history_file("").with_file_name(name);
    std::fs::write(file("asked-to-add"), "").unwrap();
    while file("held").exists() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let thread = params["threadId"].as_str().unwrap();
    let item = &params["items"][0];
    assert_eq!(item["role"], "developer");
    let mut history = history(thread).unwrap();
    history["told"] = item["content"][0]["text"].clone();
    history["added"] = json!(history["added"].as_u64().unwrap_or(0) + 1);
    keep_history(thread, &history);
    json!({})
}

pub fn headless() {
    let say = |line: Value| println!("{line}");
    for (number, line) in (0..).zip(stdin().lines().map_while(Result::ok)) {
        let asked: Value = serde_json::from_str(&line).unwrap();
        let (params, thread) = (&asked["params"], &asked["params"]["threadId"]);
        let result = match asked["method"].as_str().unwrap() {
            "initialized" => continue,
            "initialize" => json!({ "userAgent": "meridian/0.180.0 (a stand-in)" }),
            "configRequirements/read" => json!({ "requirements": null }),
            "config/read" => json!({ "config": {}, "layers": [] }),
            "thread/read" => json!({ "thread": { "id": thread, "model": "of-the-parent" } }),
            method @ ("thread/start" | "thread/resume" | "thread/fork") => {
                open_thread(method, params, number)
            }
            "thread/inject_items" => {
                let added = add_to_history(params);
                if history_file("").with_file_name("gone").exists() {
                    std::process::exit(9);
                }
                added
            }
            "turn/start" => json!({ "turn": { "id": "turn" } }),
            "thread/settings/update" => json!({}),
            other => panic!("{other}"),
        };
        say(json!({ "id": asked["id"], "result": result }));
        if asked["method"] != "turn/start" {
            continue;
        }
        let tell = |method: &str, mut more: Value| {
            more["threadId"] = thread.clone();
            say(json!({ "method": method, "params": more }));
        };
        let told = &history(thread.as_str().unwrap()).unwrap()["told"];
        let message = json!({
            "type": "userMessage", "id": "m", "clientId": params["clientUserMessageId"],
        });
        let answer = json!({ "type": "agentMessage", "id": "a", "text": told });
        tell("turn/started", json!({ "turn": { "id": "turn" } }));
        for item in [message, answer] {
            tell("item/completed", json!({ "turnId": "turn", "item": item }));
        }
        let ended = json!({ "id": "turn", "status": "completed" });
        tell("turn/completed", json!({ "turn": ended }));
    }
}

impl Server {
    fn answer(&self, message: Value, sender: &UnboundedSender<String>) {
        let params = &message["params"];
        let thread = params["threadId"].as_str().unwrap_or_default();
        if self.turns.answer(&message, sender) {
            return;
        }
        let result = match message["method"].as_str().unwrap() {
            method @ ("thread/start" | "thread/resume" | "thread/fork") => {
                let number = self.threads.fetch_add(1, Ordering::Relaxed);
                open_thread(method, params, number)
            }
            "thread/inject_items" => add_to_history(params),
            "config/read" => json!({ "config": { "developer_instructions": "Mine." } }),
            "told" => json!({ "text": history(thread).unwrap()["told"], "done": true }),
            "summarize" => {
                let opened_with = history(thread).unwrap()["opened_with"].take();
                let history =
                    json!({ "told": opened_with, "opened_with": opened_with, "added": 0 });
                keep_history(thread, &history);
                json!({})
            }
            "turn" => {
                let method = params["is"].as_str().unwrap();
                let told = json!({ "method": method, "params": { "threadId": thread } });
                sender.send(told.to_string()).unwrap();
                json!({})
            }
            "shell" => {
                let args = params["args"].as_array().unwrap();
                let mut command = Command::new(&self.meridian);
                command.args(args.iter().filter_map(Value::as_str));
                command.env("CODEX_SESSION_ID", thread);
                let output = command.output().unwrap();
                let text = [output.stdout, output.stderr].concat();
                let text = String::from_utf8_lossy(&text);
                json!({ "text": text.trim(), "done": output.status.success() })
            }
            "tool" => self.call(thread, &params["args"]),
            other => panic!("{other}"),
        };
        let _ = sender.send(json!({ "id": message["id"], "result": result }).to_string());
    }

    fn call(&self, thread: &str, args: &Value) -> Value {
        let (sender, answer) = channel();
        {
            let mut tools = self.tools.lock().unwrap();
            let tool = tools
                .entry(thread.to_owned())
                .or_insert_with(|| self.start_tool());
            tool.calls += 1;
            tool.waiting.lock().unwrap().insert(tool.calls, sender);
            let params = json!({
                "name": "meridian",
                "arguments": { "args": args },
                "_meta": { "threadId": "a-subagent", "sessionId": thread },
            });
            let call = json!({ "id": tool.calls, "method": "tools/call", "params": params });
            writeln!(tool.stdin, "{call}").unwrap();
        }
        let result = answer.recv().unwrap()["result"].take();
        json!({ "text": result["content"][0]["text"], "done": result["isError"] == false })
    }

    /// It gets nothing of the server's environment that wasn't named.
    fn start_tool(&self) -> Tool {
        let mut command = Command::new(&self.meridian);
        command.arg("mcp").env_clear();
        for name in ["HOME", "PATH", "USERPROFILE", "SystemRoot"] {
            command.envs(std::env::var(name).map(|value| (name, value)));
        }
        let named = self.variables.iter();
        command.envs(named.filter_map(|name| Some((name, std::env::var(name).ok()?))));
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let waiting = Waiting::default();
        let (asked, lines) = (waiting.clone(), child.stdout.take().unwrap());
        let stdin = child.stdin.take().unwrap();
        std::thread::spawn(move || {
            for line in BufReader::new(lines).lines().map_while(Result::ok) {
                let answer: Value = serde_json::from_str(&line).unwrap();
                let id = answer["id"].as_u64().unwrap();
                let _ = asked.lock().unwrap().remove(&id).unwrap().send(answer);
            }
            let _ = child.wait();
        });
        Tool {
            stdin,
            waiting,
            calls: 0,
        }
    }
}
