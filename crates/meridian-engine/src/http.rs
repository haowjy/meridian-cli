//! Carries an engine's lines to a CLI that is a server on this machine, as HTTP/1.1 and one stream of events.
//!
//! No crate does it: a caller has to know whether a request that failed may have been read, and nothing may be
//! sent a second time by itself.

use crate::contract::{HttpFailure, HttpLine, HttpRequest, HttpServer, StreamLine, StreamState};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::thread;
use std::time::Duration;

const CONNECT_LIMIT: Duration = Duration::from_secs(5);
/// Longer than an adapter waits for anything, since a reply given up here leaves unknown what became of a message.
const REPLY_LIMIT: Duration = Duration::from_secs(300);
/// OpenCode sends something at least every 15 seconds.
const SILENCE_LIMIT: Duration = Duration::from_secs(45);
const FIRST_RETRY: Duration = Duration::from_millis(100);
const LAST_RETRY: Duration = Duration::from_secs(2);

/// The type of a body that is events.
const EVENTS: &str = "text/event-stream";

/// Enough of a web page to know it by.
const PAGE_CHARS: usize = 200;

/// Runs until the CLI's standard output ends, which its events may do sooner. `requests` go out in their
/// order, each once the one before is answered. `emit` takes the lines for the engine.
pub fn run(
    server: HttpServer,
    password: &str,
    stdout: impl Read,
    requests: Receiver<String>,
    emit: impl Fn(String) + Clone + Send + 'static,
) {
    let mut stdout = BufReader::new(stdout).lines().map_while(Result::ok);
    let first = stdout.next();
    let peer = first.as_deref().and_then(address).map(|address| Peer {
        address,
        authorization: format!(
            "Basic {}",
            base64(format!("{}:{password}", server.user).as_bytes())
        ),
    });
    if let (None, Some(line)) = (&peer, first) {
        emit(line);
    }
    let ended = Arc::new(AtomicBool::new(false));
    if let Some(peer) = peer.clone() {
        let (ended, emit) = (ended.clone(), emit.clone());
        thread::spawn(move || follow_events(&peer, server.events, &ended, &emit));
    }
    let answer = emit.clone();
    thread::spawn(move || {
        for line in requests {
            let request = serde_json::from_str(&line).expect("an adapter writes only requests");
            let reply = match &peer {
                Some(peer) => peer.answer(request),
                None => HttpLine::Failed {
                    reply: request.id,
                    failed: HttpFailure::Unsent,
                    detail: "it didn't say where it listens".into(),
                },
            };
            send(&answer, &reply);
        }
    });
    stdout.for_each(emit);
    ended.store(true, Ordering::Relaxed);
}

fn send(emit: &impl Fn(String), line: &HttpLine) {
    emit(serde_json::to_string(line).expect("it is always JSON"));
}

/// Where it listens, by the line that says so.
pub(crate) fn address(line: &str) -> Option<SocketAddr> {
    let line: Value = serde_json::from_str(line).ok()?;
    let address = line["url"].as_str()?.strip_prefix("http://")?;
    let address: SocketAddr = address.trim_end_matches('/').parse().ok()?;
    // The password goes there.
    address.ip().is_loopback().then_some(address)
}

fn follow_events(peer: &Peer, path: &str, ended: &AtomicBool, emit: &impl Fn(String)) {
    let mut wait = FIRST_RETRY;
    let mut told_lost = false;
    while !ended.load(Ordering::Relaxed) {
        let mut opened = false;
        let end = peer.read_events(path, |line| {
            opened = true;
            send(emit, &line);
        });
        if opened {
            (wait, told_lost) = (FIRST_RETRY, false);
        }
        if !told_lost {
            let detail = match end {
                Ok(()) => "it ended".into(),
                Err(error) => error.to_string(),
            };
            let (stream, detail) = (StreamState::Lost, Some(detail));
            send(emit, &HttpLine::Stream(StreamLine { stream, detail }));
            told_lost = true;
        }
        thread::sleep(wait);
        wait = (wait * 2).min(LAST_RETRY);
    }
}

#[derive(Clone)]
struct Peer {
    address: SocketAddr,
    authorization: String,
}

struct Response {
    status: u16,
    content_type: String,
    body: Box<dyn Read>,
}

impl Peer {
    fn answer(&self, request: HttpRequest) -> HttpLine {
        let failed = |failed, error: io::Error| HttpLine::Failed {
            reply: request.id.clone(),
            failed,
            detail: error.to_string(),
        };
        let body = request.body.as_ref().map(Value::to_string);
        let sent = self.send(&request.method, &request.path, body.as_deref(), REPLY_LIMIT);
        let stream = match sent {
            Ok(stream) => stream,
            Err(error) => return failed(HttpFailure::Unsent, error),
        };
        match Response::read(stream).and_then(Response::value) {
            Ok((status, body)) => HttpLine::Reply {
                reply: request.id,
                status,
                body,
            },
            Err(error) => failed(HttpFailure::Unanswered, error),
        }
    }

    /// An error means that the server can't have the whole request, and so doesn't act on it.
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
        silence: Duration,
    ) -> io::Result<TcpStream> {
        let mut stream = TcpStream::connect_timeout(&self.address, CONNECT_LIMIT)?;
        stream.set_read_timeout(Some(silence))?;
        stream.set_write_timeout(Some(silence))?;
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nConnection: close\r\n",
            self.address, self.authorization
        );
        if let Some(body) = body {
            request += &format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            );
        }
        request += "\r\n";
        request += body.unwrap_or_default();
        stream.write_all(request.as_bytes())?;
        Ok(stream)
    }

    fn read_events(&self, path: &str, mut take: impl FnMut(HttpLine)) -> io::Result<()> {
        let response = Response::read(self.send("GET", path, None, SILENCE_LIMIT)?)?;
        if response.status != 200 || !response.content_type.starts_with(EVENTS) {
            return Err(invalid(&format!(
                "its events are {} {}",
                response.status, response.content_type
            )));
        }
        let (stream, detail) = (StreamState::Open, None);
        take(HttpLine::Stream(StreamLine { stream, detail }));
        each_event(response.body, |event| take(HttpLine::Event { event }))
    }
}

fn each_event(body: impl Read, mut take: impl FnMut(Value)) -> io::Result<()> {
    let mut data = String::new();
    for line in BufReader::new(body).lines() {
        let line = line?;
        if let Some(more) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data += more.strip_prefix(' ').unwrap_or(more);
        } else if line.is_empty() && !data.is_empty() {
            let broken = |_| format!("{} bytes of broken JSON", data.len()).into();
            take(serde_json::from_str(&data).unwrap_or_else(broken));
            data.clear();
        }
    }
    Ok(())
}

impl Response {
    fn read(stream: TcpStream) -> io::Result<Self> {
        let mut stream = BufReader::new(stream);
        let first = read_line(&mut stream)?;
        let status = first
            .strip_prefix("HTTP/1.")
            .and_then(|rest| rest.split(' ').nth(1)?.parse().ok())
            .ok_or_else(|| invalid("the answer isn't HTTP"))?;
        let (mut length, mut chunked, mut content_type) = (None, false, String::new());
        loop {
            let line = read_line(&mut stream)?;
            if line.is_empty() {
                break;
            }
            let (name, value) = line
                .split_once(':')
                .ok_or_else(|| invalid("a broken header"))?;
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "content-length" => {
                    let parsed = value.parse::<u64>();
                    length = Some(parsed.map_err(|_| invalid("a broken length"))?);
                }
                "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
                "content-type" => content_type = value.to_ascii_lowercase(),
                _ => {}
            }
        }
        let body: Box<dyn Read> = match length {
            _ if matches!(status, 204 | 304) => Box::new(io::empty()),
            _ if chunked => Box::new(Pieces {
                stream,
                left: 0,
                kind: PieceKind::Chunk,
            }),
            Some(left) => Box::new(Pieces {
                stream,
                left,
                kind: PieceKind::Last,
            }),
            None => Box::new(stream),
        };
        Ok(Self {
            status,
            content_type,
            body,
        })
    }

    fn value(mut self) -> io::Result<(u16, Value)> {
        if self.content_type.starts_with(EVENTS) {
            let mut events = Vec::new();
            each_event(self.body, |event| events.push(event))?;
            return Ok((self.status, events.into()));
        }
        let mut body = Vec::new();
        self.body.read_to_end(&mut body)?;
        let value = if body.is_empty() {
            Value::Null
        } else if self.content_type.starts_with("application/json") {
            serde_json::from_slice(&body)?
        } else {
            let page = String::from_utf8_lossy(&body);
            page.chars().take(PAGE_CHARS).collect::<String>().into()
        };
        Ok((self.status, value))
    }
}

/// A body of known length, whole or in chunks. That it ends too soon is an error.
struct Pieces {
    stream: BufReader<TcpStream>,
    /// Of the present piece.
    left: u64,
    kind: PieceKind,
}

#[derive(PartialEq)]
enum PieceKind {
    /// Another may follow.
    Chunk,
    Last,
}

impl Read for Pieces {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 && self.kind == PieceKind::Chunk {
            let line = read_line(&mut self.stream)?;
            let size = line.split(';').next().unwrap_or_default().trim();
            self.left = u64::from_str_radix(size, 16).map_err(|_| invalid("a broken chunk"))?;
            if self.left == 0 {
                self.kind = PieceKind::Last;
            }
        }
        if self.left == 0 || into.is_empty() {
            return Ok(0);
        }
        let read = (&mut self.stream).take(self.left).read(into)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= read as u64;
        if self.left == 0 && self.kind == PieceKind::Chunk {
            read_line(&mut self.stream)?;
        }
        Ok(read)
    }
}

fn read_line(stream: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    stream.read_line(&mut line)?;
    match line.strip_suffix('\n') {
        Some(line) => Ok(line.trim_end_matches('\r').to_owned()),
        None => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let bits = (0..3).fold(0, |bits, at| {
            bits << 8 | usize::from(group.get(at).copied().unwrap_or(0))
        });
        for at in 0..4 {
            text.push(match at <= group.len() {
                true => DIGITS[bits >> (18 - 6 * at) & 63].into(),
                false => '=',
            });
        }
    }
    text
}
