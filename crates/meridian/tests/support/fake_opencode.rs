//! What an OpenCode TUI and its server do that Meridian sees, as `opencode --server` and `opencode serve --stdio`.
//!
//! The TUI sends each line typed at it, `{"method", "path", "body", "headers"}`, as a request with its password, or with
//! `"headers"` for all that says who asks, and prints each answer with its status as it comes. It prints the events of its own
//! stream too, but for very long ones, and opens that again whenever it ends. With `"breaks"` it leaves its connection after so
//! many milliseconds and prints nothing. With `"late"` the last byte comes only after so many. Three words are for a second TUI that shares the server, and no requests: `join` has it
//! come, and the first one reads no more events, until `leave` has that go.
//!
//! The server keeps its sessions in Meridian's home, as OpenCode keeps them: what is in the inbox, and what the model has got.
//! While a session's file says `waits`, it answers nothing about it. A turn begins with what comes, takes in whatever comes
//! while it runs, and goes on until a request to `/test/…` ends it, as those have it do all that a person or a model would.

use data_encoding::BASE64;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write, stdin, stdout};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const PASSWORD: &str = "OPENCODE_PASSWORD";

fn authorization() -> String {
    let password = std::env::var(PASSWORD).expect("a password");
    let both = BASE64.encode(format!("opencode:{password}").as_bytes());
    format!("Basic {both}")
}

/// The first line, the headers in small letters, and the body.
fn read(stream: &TcpStream) -> (String, String, Value) {
    let mut reader = BufReader::new(stream);
    let (mut first, mut headers) = (String::new(), String::new());
    reader.read_line(&mut first).unwrap();
    while !headers.ends_with("\r\n\r\n") && reader.read_line(&mut headers).unwrap() > 2 {}
    let headers: String = headers
        .lines()
        .map(|line| match line.split_once(':') {
            Some((name, value)) => format!("{}:{value}\n", name.to_ascii_lowercase()),
            None => String::new(),
        })
        .collect();
    let length = headers
        .lines()
        .find_map(|it| it.strip_prefix("content-length:"));
    let mut body = vec![0; length.map_or(0, |it| it.trim().parse().unwrap())];
    reader.read_exact(&mut body).unwrap();
    let body = serde_json::from_slice(&body).unwrap_or_default();
    (first, headers, body)
}

/// Prints what one stream of events brings. The first one stops there at `join`, and goes at `leave`.
fn print_events(stream: TcpStream, is_first: bool, connected: &Sender<()>) {
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    let mut chunked = false;
    loop {
        header.clear();
        if reader.read_line(&mut header).unwrap_or(0) <= 2 {
            break;
        }
        if header
            .to_ascii_lowercase()
            .starts_with("transfer-encoding:")
            && header.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }
    let mut rest = String::new();
    let mut emit = |chunk: &str| {
        rest.push_str(chunk);
        while let Some(at) = rest.find('\n') {
            let line = rest[..at].trim_end_matches('\r').to_owned();
            rest.drain(..=at);
            while is_first && IS_JOINED.load(Ordering::Relaxed) {
                if HAS_LEFT.load(Ordering::Relaxed) {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if let Some(event) = line.strip_prefix("data: ")
                && event.len() < 1 << 20
            {
                let _ = writeln!(stdout(), "{{\"event\":{event}}}");
                let _ = connected.send(());
            }
        }
        true
    };
    if !chunked {
        for line in reader.lines().map_while(Result::ok) {
            if !emit(&format!("{line}\n")) {
                return;
            }
        }
        return;
    }
    let mut size_line = String::new();
    loop {
        size_line.clear();
        if reader.read_line(&mut size_line).unwrap_or(0) == 0 {
            return;
        }
        let hex = size_line.trim().split(';').next().unwrap_or("");
        let Ok(size) = usize::from_str_radix(hex, 16) else {
            return;
        };
        if size == 0 {
            return;
        }
        let mut buf = vec![0; size];
        if reader.read_exact(&mut buf).is_err() {
            return;
        }
        let mut crlf = [0; 2];
        if reader.read_exact(&mut crlf).is_err() {
            return;
        }
        if !emit(&String::from_utf8_lossy(&buf)) {
            return;
        }
    }
}

static IS_JOINED: AtomicBool = AtomicBool::new(false);
static HAS_LEFT: AtomicBool = AtomicBool::new(false);

/// Sends a request to a server's address, which may have a path, and returns its connection.
fn request(address: &str, method: &str, path: &str, headers: &Value, body: &Value) -> TcpStream {
    let (mut stream, last) = begin_request(address, method, path, headers, body);
    stream.write_all(&last).unwrap();
    stream
}

/// Returns its last byte too, which isn't sent.
fn begin_request(
    address: &str,
    method: &str,
    path: &str,
    headers: &Value,
    body: &Value,
) -> (TcpStream, Vec<u8>) {
    let headers = headers.as_object().unwrap().iter();
    let headers: String = headers
        .map(|(name, value)| format!("{name}: {}\r\n", value.as_str().unwrap()))
        .collect();
    let body = body.to_string();
    let (host, below) = address.split_once('/').unwrap_or((address, ""));
    let below = if below.is_empty() {
        String::new()
    } else {
        format!("/{below}")
    };
    let request = format!(
        "{method} {below}{path} HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut request = request.into_bytes();
    let last = request.split_off(request.len() - 1);
    let mut stream = TcpStream::connect(host).unwrap();
    stream.write_all(&request).unwrap();
    (stream, last)
}

pub fn tui(url: &str, session: Option<&str>) {
    let address = url.strip_prefix("http://").expect("a URL").to_owned();
    let own = json!({ "Authorization": authorization() });
    let (_, _, plugins) = read(&request(&address, "GET", "/api/plugin", &own, &Value::Null));
    assert_ne!(
        plugins["data"],
        json!([]),
        "it would ask the person to sign in"
    );
    let session = session.unwrap_or("new");
    let _ = writeln!(stdout(), "READY {} {session}", std::process::id());
    let (connected, is_connected) = channel();
    let listen = {
        // Or the end of the stream isn't that of the connection.
        let (address, mut own) = (address.clone(), own.clone());
        own["Connection"] = json!("close");
        move || request(&address, "GET", "/api/event", &own, &Value::Null)
    };
    std::thread::spawn({
        let (address, listen, connected) = (address.clone(), listen.clone(), connected.clone());
        move || {
            let host = address.split('/').next().unwrap();
            while TcpStream::connect(host).is_ok() && !HAS_LEFT.load(Ordering::Relaxed) {
                print_events(listen(), true, &connected);
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    });
    is_connected.recv().unwrap();
    for line in stdin().lines().map_while(Result::ok) {
        match line.as_str() {
            "join" => {
                IS_JOINED.store(true, Ordering::Relaxed);
                let (listen, connected) = (listen.clone(), connected.clone());
                std::thread::spawn(move || print_events(listen(), false, &connected));
                continue;
            }
            "leave" => {
                HAS_LEFT.store(true, Ordering::Relaxed);
                continue;
            }
            _ => {}
        }
        if let Some(code) = line.strip_prefix("exit ") {
            std::process::exit(code.parse().expect("a number"));
        }
        let ask: Value = serde_json::from_str(&line).unwrap();
        let text = |name: &str| ask[name].as_str().unwrap();
        let headers = ask.get("headers").unwrap_or(&own);
        let (method, path) = (text("method"), text("path"));
        let (mut stream, last) = begin_request(&address, method, path, headers, &ask["body"]);
        let late = ask["late"].as_u64();
        if late.is_none() {
            stream.write_all(&last).unwrap();
        }
        if let Some(after) = ask["breaks"].as_u64() {
            std::thread::sleep(Duration::from_millis(after));
            continue;
        }
        std::thread::spawn(move || {
            if let Some(late) = late {
                std::thread::sleep(Duration::from_millis(late));
                stream.write_all(&last).unwrap();
            }
            let (first, _, body) = read(&stream);
            let status = first.split(' ').nth(1).unwrap();
            let _ = writeln!(stdout(), "{}", json!({ "status": status, "body": body }));
        });
    }
}

struct Server {
    streams: Vec<Sender<Value>>,
    active: BTreeSet<String>,
    /// What to do with the next post.
    next: Value,
    /// It has no events for anybody.
    is_mute: bool,
    /// The person's command.
    is_in_shell: bool,
    /// What was answered when the tool asked for leave.
    decision: Value,
}

static SERVER: Mutex<Server> = Mutex::new(Server {
    streams: Vec::new(),
    active: BTreeSet::new(),
    next: Value::Null,
    is_mute: false,
    is_in_shell: false,
    decision: Value::Null,
});

impl Server {
    fn tell(&mut self, kind: &str, data: Value) {
        let event = json!({ "type": kind, "data": data });
        self.streams.retain(|it| it.send(event.clone()).is_ok());
    }

    fn enqueue(&mut self, session: &mut Value, item: Value) {
        let id = session["id"].clone();
        let data = json!({ "sessionID": id, "inboxID": item["id"], "item": item });
        push(session, "inbox", item);
        keep(session);
        self.tell("session.inbox.enqueued", data);
    }

    /// The turn that runs takes in all that waits, or one begins with it.
    fn run(&mut self, session: &mut Value) {
        let id = session["id"].clone();
        if self.active.insert(id.as_str().unwrap().to_owned()) {
            session["time"]["busy"] = json!(session["time"]["busy"].as_u64().unwrap_or(0) + 1);
            self.tell("session.execution.started", json!({ "sessionID": id }));
        }
        let Value::Array(items) = session["inbox"].take() else {
            return keep(session);
        };
        for item in items {
            let data = json!({ "sessionID": id, "inboxID": item["id"] });
            push(session, "messages", item);
            self.tell("session.inbox.delivered", data);
        }
        keep(session);
    }

    fn end(&mut self, session: &mut Value, how: &str) {
        let id = session["id"].clone();
        if self.active.remove(id.as_str().unwrap()) {
            session["time"]["idle"] = session["time"]["busy"].clone();
            keep(session);
            self.tell(
                &format!("session.execution.{how}"),
                json!({ "sessionID": id }),
            );
        }
    }
}

fn push(session: &mut Value, to: &str, item: Value) {
    match session[to].as_array_mut() {
        Some(items) => items.push(item),
        None => session[to] = json!([item]),
    }
}

fn lock() -> MutexGuard<'static, Server> {
    SERVER.lock().unwrap()
}

pub fn server() {
    std::thread::spawn(|| {
        let _ = stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
    let began = Instant::now();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    println!("{}", json!({ "url": url }));
    let authorization = authorization();
    for (number, stream) in listener.incoming().enumerate() {
        let (mut stream, authorization) = (stream.unwrap(), authorization.clone());
        std::thread::spawn(move || {
            let (first, headers, body) = read(&stream);
            let mut parts = first.split(' ');
            let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
            let is_known = headers.contains(&authorization);
            assert!(is_known || path.contains("ticket="), "{first}{headers}");
            if path == "/api/event" && !lock().is_mute {
                return follow(stream);
            }
            let (status, body) = match path {
                "/api/event" => (503, json!({ "message": "not now" })),
                // Its models come with them.
                "/api/plugin" if began.elapsed() < Duration::from_millis(200) => {
                    (200, json!({ "data": [] }))
                }
                "/api/plugin" => (200, json!({ "data": [{ "id": "models" }] })),
                _ => answer(method, path, &body, number),
            };
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} -\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
        });
    }
}

fn follow(mut stream: TcpStream) {
    let (sender, events) = channel();
    lock().streams.push(sender);
    let head = "HTTP/1.1 200 -\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    let connected = json!({ "type": "server.connected" });
    let _ = write!(stream, "{head}data: {connected}\n\n");
    // In two pieces, as an end may come anywhere.
    for event in events {
        let event = format!("data: {event}\n\n: heartbeat\n\n");
        let (one, other) = event.split_at(event.len() / 2);
        for piece in [one, other] {
            if stream.write_all(piece.as_bytes()).is_err() {
                return;
            }
        }
        // The rest of a test's request to end it.
        if event.contains("test.cut") {
            return;
        }
    }
}

fn file(session: &str) -> PathBuf {
    let home = std::env::var_os("MERIDIAN_NEXT_HOME").expect("a home");
    PathBuf::from(home).join(format!("{session}.session"))
}

/// In one step, as the test reads it at any time.
fn keep(session: &Value) {
    let file = file(session["id"].as_str().unwrap());
    let new = file.with_extension("new");
    std::fs::write(&new, session.to_string()).unwrap();
    std::fs::rename(new, file).unwrap();
}

/// Of one that isn't kept back.
fn kept(id: &str) -> Option<Value> {
    loop {
        let kept: Value = serde_json::from_slice(&std::fs::read(file(id)).ok()?).unwrap();
        if kept["waits"] != true {
            return Some(kept);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn answer(method: &str, path: &str, body: &Value, number: usize) -> (u16, Value) {
    let no_session = (404, json!({ "message": "no such session" }));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    if let Some(what) = path.strip_prefix("/test/") {
        return (200, json!({ "data": test(what, body) }));
    }
    let below = path
        .strip_prefix("/api/session")
        .or_else(|| path.strip_prefix("/api/experimental/session"));
    let Some(below) = below else {
        // Its jobs, of which it has none, and the built-in terminal.
        let is_jobs = path == "/api/experimental/job";
        let of = query
            .split('&')
            .find_map(|it| it.strip_prefix("sessionID="));
        return match of {
            Some(of) if is_jobs && file(of).exists() => (200, json!({ "data": [] })),
            Some(_) if is_jobs => no_session,
            _ => (400, json!({})),
        };
    };
    let parts: Vec<_> = below.split('/').skip(1).collect();
    let id = match parts.first() {
        Some(&"active") => {
            let active = lock().active.clone().into_iter();
            let active: serde_json::Map<_, _> = active.map(|id| (id, json!({}))).collect();
            return (200, json!({ "data": active }));
        }
        Some(id) => Some(*id),
        None => None,
    };
    if id.is_some_and(|id| kept(id).is_none()) {
        return no_session;
    }
    if (method, parts.get(1..)) == ("POST", Some(&["shell"])) {
        lock().is_in_shell = true;
        while lock().is_in_shell {
            std::thread::sleep(Duration::from_millis(10));
        }
        return (204, Value::Null);
    }
    let mut server = lock();
    let mut session = match id {
        Some(id) => kept(id).unwrap(),
        None => json!({ "parentID": body["parentID"], "time": {} }),
    };
    match (method, parts.get(1..).unwrap_or_default()) {
        // The latter asks the model something beside the conversation.
        ("GET", []) | ("POST", ["generate"]) => {}
        ("DELETE", []) => {
            std::fs::remove_file(file(parts[0])).unwrap();
            return (204, Value::Null);
        }
        ("POST", [] | ["fork"]) => {
            session["id"] = json!(format!("ses_{number}"));
            keep(&session);
        }
        ("PUT" | "DELETE", ["instructions", "entries", "meridian"]) => {
            session["told"] = body["value"].clone();
            keep(&session);
            return (204, Value::Null);
        }
        ("GET", ["inbox"]) => {
            let inbox = session["inbox"].as_array().cloned().unwrap_or_default();
            return (200, json!({ "data": inbox }));
        }
        ("GET", ["message", id]) => {
            let messages = session["messages"].as_array().into_iter().flatten();
            let found = messages.into_iter().find(|it| it["id"] == **id);
            return match found {
                Some(found) => (200, json!({ "data": found })),
                None => (404, json!({ "message": "no such message" })),
            };
        }
        ("POST", ["prompt"]) => {
            assert!(body["id"].as_str().unwrap().starts_with("msg_"), "{body}");
            if body["text"] == "refuse" {
                return (400, json!({ "message": "no" }));
            }
            let mut item = body.clone();
            item["type"] = json!("user");
            server.enqueue(&mut session, item.clone());
            server.run(&mut session);
            return (200, json!({ "data": item }));
        }
        ("POST", ["synthetic"]) => {
            let next = server.next.take();
            if let Some(status) = next["status"].as_u64() {
                return (u16::try_from(status).unwrap(), json!({ "message": "no" }));
            }
            if next["dies"] == "before" {
                std::process::exit(1);
            }
            let mut item = body.clone();
            item["type"] = json!("synthetic");
            server.enqueue(&mut session, item.clone());
            if next["dies"] == "saved" {
                std::process::exit(1);
            }
            // The turn begins later than that, if the answer does.
            drop(server);
            let late = next["late"].as_u64().unwrap_or(0);
            std::thread::sleep(Duration::from_millis(late));
            let mut server = lock();
            let mut session = kept(parts[0]).unwrap();
            if body["resume"] != false {
                server.run(&mut session);
            }
            if next["is_silent"] == true {
                drop(server);
                std::thread::sleep(Duration::from_secs(60));
            }
            return (200, json!({ "data": item }));
        }
        ("POST", ["interrupt"]) => {
            server.end(&mut session, "interrupted");
            return (204, Value::Null);
        }
        ("POST", ["wait"]) => return (204, Value::Null),
        ("POST", ["permission", "per_tool", "reply"]) => {
            server.decision = body["decision"].clone();
            return (204, Value::Null);
        }
        other => panic!("{other:?}"),
    }
    (200, json!({ "data": session }))
}

/// By the configuration that the server was given. With `asks`, the person's rules have it ask first.
fn call_tool(body: &Value) -> String {
    const TOOL: &str = "meridian-next-chat_meridian";
    if body["asks"] == true {
        let about = json!({ "id": "per_tool", "sessionID": body["session"], "action": TOOL });
        lock().tell("permission.asked", about);
        while lock().decision.is_null() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(lock().decision.take(), "once");
    }
    let config = std::env::var("OPENCODE_CONFIG_CONTENT").expect("a configuration");
    let config: Value = serde_json::from_str(&config).expect("JSON");
    let command = &config["mcp"]["servers"]["meridian-next-chat"]["command"];
    let mut words = command.as_array().unwrap().iter().filter_map(Value::as_str);
    let mut server = Command::new(words.next().unwrap());
    let meta = json!({ "ai.opencode/sessionID": body["session"] });
    let answer = super::call_tool(server.args(words), &json!({ "args": body["args"] }), &meta);
    let answer: Value = serde_json::from_str(&answer).expect("JSON");
    let text = answer["result"]["content"][0]["text"].as_str();
    text.expect("an answer").trim().to_owned()
}

/// What a person, a model or a fault does, by a request that says so.
fn test(what: &str, body: &Value) -> Value {
    let session = || kept(body["session"].as_str().unwrap()).unwrap();
    if what == "run" {
        assert!(std::env::var_os("OPENCODE_SESSION_ID").is_none());
        let args = body["args"].as_array().unwrap();
        let mut command = Command::new("meridian");
        command.args(args.iter().filter_map(Value::as_str));
        // The person's own commands name none.
        if body["is_persons"] != true {
            command.env("OPENCODE_SESSION_ID", body["session"].as_str().unwrap());
        }
        let output = command.output().unwrap();
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        return json!(text.trim());
    }
    if what == "tool" {
        return json!(call_tool(body));
    }
    let mut server = lock();
    match what {
        // The agent of this session begins one.
        "subagent" => {
            let parent = body["session"].as_str().unwrap();
            let id = format!("ses_of_{parent}");
            let mut session = json!({ "id": id, "parentID": parent, "time": {} });
            session["waits"] = body["waits"].clone();
            // It is there before it works.
            keep(&session);
            server.run(&mut session);
            return json!(id);
        }
        "next" => server.next = body.clone(),
        "end" => server.end(&mut session(), body["how"].as_str().unwrap()),
        // A subagent has finished, or a job.
        "begin" => {
            let mut session = session();
            let item = json!({ "id": "msg_result", "type": "synthetic" });
            server.enqueue(&mut session, item);
            server.run(&mut session);
        }
        "cut" => {
            server.is_mute = body["is_mute"] == true;
            server.tell("test.cut", Value::Null);
            server.streams.clear();
        }
        "speak" => server.is_mute = false,
        "exit_shell" => server.is_in_shell = false,
        "ask" => {
            let data = json!({ "id": "per_1", "sessionID": body["session"] });
            server.tell("permission.asked", data);
        }
        _ => panic!("{what}"),
    }
    Value::Null
}
