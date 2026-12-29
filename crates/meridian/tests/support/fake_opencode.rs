//! What an OpenCode TUI and its server do that Meridian sees, as `opencode --server` and `opencode serve --stdio`.
//!
//! The TUI sends each line typed at it, `{"method", "path", "body", "headers"}`, as a request with its password, or with
//! `"headers"` for all that says who asks, and prints each answer with its status as it comes. The server answers a prompt by
//! running Meridian with the prompt's `args`, as the agent of that session would, and with what the session's instructions
//! are. It keeps those in Meridian's home, as OpenCode keeps them. While a session's file says `waits`, it answers nothing about it.

use data_encoding::BASE64;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write, stdin, stdout};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::Command;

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

pub fn tui(url: &str, session: Option<&str>) {
    let address = url.strip_prefix("http://").expect("a URL").to_owned();
    let own = json!({ "Authorization": authorization() });
    let _ = writeln!(
        stdout(),
        "READY {} {}",
        std::process::id(),
        session.unwrap_or("new")
    );
    for line in stdin().lines().map_while(Result::ok) {
        if let Some(code) = line.strip_prefix("exit ") {
            std::process::exit(code.parse().expect("a number"));
        }
        let ask: Value = serde_json::from_str(&line).unwrap();
        let text = |name: &str| ask[name].as_str().unwrap();
        let headers = ask.get("headers").unwrap_or(&own).as_object().unwrap();
        let headers = headers.iter();
        let headers: String = headers
            .map(|(name, value)| format!("{name}: {}\r\n", value.as_str().unwrap()))
            .collect();
        let body = ask["body"].to_string();
        let mut stream = TcpStream::connect(&address).unwrap();
        write!(
            stream,
            "{} {} HTTP/1.1\r\nHost: {address}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            text("method"),
            text("path"),
            body.len()
        )
        .unwrap();
        std::thread::spawn(move || {
            let (first, _, body) = read(&stream);
            let status = first.split(' ').nth(1).unwrap();
            let _ = writeln!(stdout(), "{}", json!({ "status": status, "body": body }));
        });
    }
}

pub fn server() {
    std::thread::spawn(|| {
        let _ = stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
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
            let (status, body) = answer(method, path, &body, number);
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} -\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
        });
    }
}

fn file(session: &str) -> PathBuf {
    let home = std::env::var_os("MERIDIAN_NEXT_HOME").expect("a home");
    PathBuf::from(home).join(format!("{session}.session"))
}

fn keep(session: &Value) {
    let file = file(session["id"].as_str().unwrap());
    std::fs::write(file, session.to_string()).unwrap();
}

fn answer(method: &str, path: &str, body: &Value, number: usize) -> (u16, Value) {
    let no_session = (404, json!({ "message": "no such session" }));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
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
    let mut session = match parts.first() {
        Some(&"active") => return (200, json!({ "data": {} })),
        Some(id) => loop {
            let Ok(kept) = std::fs::read(file(id)) else {
                return no_session;
            };
            let kept = serde_json::from_slice(&kept).unwrap_or(json!({ "waits": true }));
            if kept["waits"] != true {
                break kept;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        },
        None => json!({ "parentID": body["parentID"] }),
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
        ("POST", ["prompt"]) => {
            assert!(std::env::var_os("OPENCODE_SESSION_ID").is_none());
            let args = body["args"].as_array().unwrap();
            let mut command = Command::new("meridian");
            command.args(args.iter().filter_map(Value::as_str));
            // The person's own commands name none.
            if body["is_persons"] != true {
                command.env("OPENCODE_SESSION_ID", parts[0]);
            }
            let output = command.output().unwrap();
            let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
            session["said"] = json!(text.trim());
        }
        other => panic!("{other:?}"),
    }
    (200, json!({ "data": session }))
}
