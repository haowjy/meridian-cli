//! The connection to a CLI that is a server, against made-up servers.

use meridian_engine::adapter::HttpServer;
use meridian_engine::http;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::spawn;
use std::time::Duration;

const SERVER: HttpServer = HttpServer {
    user: "opencode",
    password_variable: "PASSWORD",
    events: "/events",
};

/// A CLI that says it listens there, and runs until the sender is dropped.
struct Stdout(Receiver<Vec<u8>>, Vec<u8>);

impl Read for Stdout {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        if self.1.is_empty() {
            self.1 = self.0.recv().unwrap_or_default();
        }
        let read = self.1.len().min(into.len());
        into[..read].copy_from_slice(&self.1[..read]);
        self.1.drain(..read);
        Ok(read)
    }
}

struct Driven {
    stdout: Sender<Vec<u8>>,
    requests: Sender<String>,
    lines: Receiver<String>,
}

impl Driven {
    fn start(first: String) -> Self {
        let (stdout, output) = channel();
        let (requests, receiver) = channel();
        let (sender, lines) = channel();
        stdout.send(first.into_bytes()).unwrap();
        spawn(move || {
            let emit = move |line| {
                let _ = sender.send(line);
            };
            http::run(SERVER, "secret", Stdout(output, Vec::new()), receiver, emit);
        });
        Self {
            stdout,
            requests,
            lines,
        }
    }

    fn at(address: std::net::SocketAddr) -> Self {
        Self::start(format!("{{\"url\":\"http://{address}\"}}\n"))
    }

    fn next(&self) -> Value {
        let line = self.lines.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(!line.contains("secret"));
        serde_json::from_str(&line).unwrap_or(json!(line))
    }

    /// The reply, past what the stream says.
    fn ask(&self, path: &str, body: Value) -> Value {
        let request = json!({ "id": path, "method": "POST", "path": path, "body": body });
        self.requests.send(request.to_string()).unwrap();
        loop {
            let line = self.next();
            if line["reply"] == path {
                return line;
            }
        }
    }
}

/// Answers each connection with what `answer` gives for its path and body.
fn serve(answer: impl Fn(&str, &str, &mut TcpStream) + Send + 'static) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            while !head.ends_with("\r\n\r\n") {
                let from = head.len();
                reader.read_line(&mut head).unwrap();
                if let Some(given) = head[from..].strip_prefix("Content-Length: ") {
                    length = given.trim().parse().unwrap();
                }
            }
            assert!(head.contains("Authorization: Basic b3BlbmNvZGU6c2VjcmV0\r\n"));
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let path = head.split(' ').nth(1).unwrap();
            answer(path, std::str::from_utf8(&body).unwrap(), &mut stream);
        }
    });
    address
}

fn write(stream: &mut TcpStream, text: &str) {
    let _ = stream.write_all(text.as_bytes());
}

#[test]
fn replies_are_told_from_web_pages_and_from_silence() {
    let address = serve(|path, body, stream| match path {
        "/sized" => {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length:";
            write(stream, &format!("{head} {}\r\n\r\n{body}", body.len()));
        }
        "/chunked" => {
            write(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\n",
            );
            write(
                stream,
                "Transfer-Encoding: chunked\r\n\r\n5;x=y\r\n{\"a\":\r\n",
            );
            stream.flush().unwrap();
            std::thread::sleep(Duration::from_millis(20));
            write(stream, "3\r\n 1}\r\n0\r\n\r\n");
        }
        "/page" => write(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html>",
        ),
        "/nothing" => write(stream, "HTTP/1.1 204 No Content\r\n\r\n"),
        "/half" => write(stream, "HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}"),
        _ => {}
    });
    let cli = Driven::at(address);
    let body = json!({ "text": "zwei Wörter\n" });
    assert_eq!(cli.ask("/sized", body.clone())["body"], body);
    assert_eq!(cli.ask("/chunked", Value::Null)["body"], json!({ "a": 1 }));
    assert_eq!(cli.ask("/page", json!({}))["body"], "<html>");
    let nothing = json!({ "reply": "/nothing", "status": 204, "body": null });
    assert_eq!(cli.ask("/nothing", Value::Null), nothing);
    // The server had the whole of these.
    assert_eq!(cli.ask("/half", json!({}))["failed"], "unanswered");
    assert_eq!(cli.ask("/silent", json!({}))["failed"], "unanswered");
}

#[test]
fn a_request_that_no_server_had_is_unsent() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let cli = Driven::at(address);
    assert_eq!(cli.ask("/any", json!({}))["failed"], "unsent");

    // The password goes to nobody else.
    for first in ["it broke\n", "{\"url\":\"http://192.0.2.1:80\"}\n"] {
        let cli = Driven::start(first.into());
        let line = cli.next();
        assert_eq!(
            line,
            serde_json::from_str(first).unwrap_or(json!(first.trim()))
        );
        assert_eq!(cli.ask("/any", json!({}))["failed"], "unsent");
    }
}

#[test]
fn a_lost_stream_is_said_and_opened_again_until_the_cli_ends() {
    let times = std::sync::atomic::AtomicU32::new(0);
    let address = serve(move |_, _, stream| {
        let time = times.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if time == 1 {
            return write(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html>",
            );
        }
        write(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
        );
        write(
            stream,
            &format!(": heartbeat\n\nid: x\ndata: {{\"time\":\ndata: {time}}}\n\n"),
        );
    });
    let cli = Driven::at(address);
    let opened = json!({ "stream": "open" });
    let mut lines = vec![cli.next(), cli.next(), cli.next(), cli.next()];
    let lost = lines.remove(2);
    assert_eq!(lost["stream"], "lost");
    assert_eq!(
        lines,
        [opened.clone(), json!({ "event": { "time": 0 } }), opened]
    );

    cli.stdout.send(b"a last word\n".to_vec()).unwrap();
    while cli.next() != "a last word" {}
    drop(cli.stdout);
    drop(cli.requests);
    // Nothing keeps the engine from hearing of the end.
    while cli.lines.recv_timeout(Duration::from_secs(20)).is_ok() {}
}
