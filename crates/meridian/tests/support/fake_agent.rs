//! A coding CLI that answers each `{id, text}` line on stdin with one turn, printed as the worker's own
//! log events. `--hold-ms N` keeps each turn open that long, using no CPU. It ends when stdin closes.

use meridian::wire::LogEvent;
use std::collections::VecDeque;
use std::io::{Write, stdin, stdout};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

fn emit(event: &LogEvent) {
    let line = serde_json::to_string(event).expect("an event is JSON");
    writeln!(stdout(), "{line}").expect("the worker reads this");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let hold = match args.iter().position(|arg| arg == "--hold-ms") {
        Some(at) => args[at + 1].parse().expect("milliseconds"),
        None => 0,
    };
    let alloc_mb: usize = match args.iter().position(|arg| arg == "--alloc-mb") {
        Some(at) => args[at + 1].parse().expect("megabytes"),
        None => 0,
    };
    let _balloon: Vec<u8> = if alloc_mb > 0 {
        let mut buf = vec![0u8; alloc_mb * 1024 * 1024];
        for i in (0..buf.len()).step_by(4096) {
            buf[i] = 1;
        }
        buf
    } else {
        Vec::new()
    };
    let (sender, lines) = channel();
    std::thread::spawn(move || {
        for line in stdin().lines() {
            let _ = sender.send(line.expect("text"));
        }
    });
    let mut waiting = VecDeque::new();
    let mut bound = false;
    while let Some(line) = waiting.pop_front().or_else(|| lines.recv().ok()) {
        let message: serde_json::Value = serde_json::from_str(&line).expect("a message");
        let field = |name: &str| message[name].as_str().expect("a text").to_owned();
        if !bound {
            let native_id = format!("fake-{}", std::process::id());
            emit(&LogEvent::NativeBound { native_id });
            bound = true;
        }
        let message_ids = vec![field("id")];
        emit(&LogEvent::TurnStarted { message_ids });
        let text = format!("echo: {}", field("text"));
        emit(&LogEvent::Stream { text: text.clone() });
        let end = Instant::now() + Duration::from_millis(hold);
        loop {
            match lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(line) => waiting.push_back(line),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        emit(&LogEvent::TurnCompleted { text });
    }
}
