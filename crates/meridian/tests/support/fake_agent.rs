//! A coding CLI, with the engine's rules for messages in it, that takes the worker's own commands and
//! speaks in its log events. Each message gets one turn, `echo: <text>`. It ends when stdin closes.
//!
//! `--hold-ms N` keeps each turn open that long, using no CPU. `--alloc-mb N` holds that much memory.
//! `--permission` asks in the middle of each turn. `--run C` runs a shell command in each turn and adds
//! what it prints. `--leave-tool` starts a command that outlives this. `--background-ms N` runs work of
//! its own after the first turn, then says so in a turn of its own. `--lose-messages` never says that it
//! read one.

use meridian::wire::{CommandKind, LogEvent};
use std::collections::VecDeque;
use std::io::{Write, stdin, stdout};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

fn emit(event: &LogEvent) {
    let line = serde_json::to_string(event).expect("an event is JSON");
    writeln!(stdout(), "{line}").expect("the worker reads this");
}

fn say(text: &str) {
    emit(&LogEvent::Stream {
        text: text.to_owned(),
        reasoning: false,
    });
}

struct Options(Vec<String>);

impl Options {
    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|arg| arg == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        let at = self.0.iter().position(|arg| arg == name)?;
        Some(&self.0[at + 1])
    }

    fn number(&self, name: &str) -> u64 {
        let value = self.value(name).map(|value| value.parse());
        value.map_or(0, |value| value.expect("a number"))
    }
}

struct Message {
    id: String,
    text: String,
}

struct Agent {
    options: Options,
    commands: Receiver<(String, CommandKind)>,
    waiting: VecDeque<Message>,
}

/// Its stdin has closed.
struct Closed;

impl Agent {
    fn next(&self, until: Option<Instant>) -> Result<Option<(String, CommandKind)>, Closed> {
        let Some(until) = until else {
            return self.commands.recv().map(Some).map_err(|_| Closed);
        };
        let left = until.saturating_duration_since(Instant::now());
        match self.commands.recv_timeout(left) {
            Ok(command) => Ok(Some(command)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Closed),
        }
    }

    /// What isn't about the running turn.
    fn keep(&mut self, id: String, command: CommandKind) {
        match command {
            CommandKind::Message { text, .. } => self.waiting.push_back(Message { id, text }),
            CommandKind::Stop {
                target_message_id: Some(target),
            } => {
                if let Some(at) = self.waiting.iter().position(|it| it.id == target) {
                    self.waiting.remove(at);
                    emit(&LogEvent::MessageWithdrawn { id: target });
                }
            }
            _ => {}
        }
    }

    fn turn(&mut self, message: Option<Message>, text: &str) -> Result<(), Closed> {
        let mut text = text.to_owned();
        let mut carried: Vec<String> = message.into_iter().map(|message| message.id).collect();
        for id in carried.clone() {
            emit(&LogEvent::MessageSending { id });
        }
        if self.options.has("--lose-messages") && !carried.is_empty() {
            return Ok(());
        }
        emit(&LogEvent::TurnStarted {
            message_ids: carried.clone(),
        });
        say(&text);
        let mut asking = self.options.has("--permission").then(|| "ask-1".to_owned());
        if let Some(id) = asking.clone() {
            emit(&LogEvent::PermissionOpened {
                id,
                tool: "Write".to_owned(),
                detail: serde_json::json!({"path": "/etc/hosts"}),
            });
        }
        if let Some(command) = self.options.value("--run") {
            let output = Command::new("sh").args(["-c", command]).output();
            let output = output.expect("a shell");
            for part in [output.stdout, output.stderr] {
                let part = format!("\n{}", String::from_utf8_lossy(&part).trim());
                say(&part);
                text += &part;
            }
        }
        let end = Instant::now() + Duration::from_millis(self.options.number("--hold-ms"));
        loop {
            let until = asking.is_none().then_some(end);
            match self.next(until)? {
                None => break,
                Some((_, CommandKind::Answer { allow, .. })) if asking.is_some() => {
                    let id = asking.take().unwrap_or_default();
                    let decision = if allow { "allowed" } else { "denied" };
                    let decision = decision.to_owned();
                    let part = format!(" [{decision}]");
                    emit(&LogEvent::PermissionClosed { id, decision });
                    say(&part);
                    text += &part;
                }
                Some((id, CommandKind::Stop { target_message_id }))
                    if target_message_id
                        .as_ref()
                        .is_none_or(|it| carried.contains(it)) =>
                {
                    emit(&LogEvent::TurnCancelled {
                        stop_id: Some(id),
                        text: String::new(),
                    });
                    return Ok(());
                }
                Some((
                    id,
                    CommandKind::Message {
                        text: more,
                        may_join: true,
                    },
                )) => {
                    emit(&LogEvent::MessageSending { id: id.clone() });
                    carried.push(id.clone());
                    let message_ids = vec![id];
                    emit(&LogEvent::TurnJoined { message_ids });
                    let part = format!(" + {more}");
                    say(&part);
                    text += &part;
                }
                Some((id, command)) => self.keep(id, command),
            }
        }
        emit(&LogEvent::TurnCompleted { text });
        Ok(())
    }

    fn work(&mut self) -> Result<(), Closed> {
        let native_id = match self.options.value("--resume") {
            Some(id) => id.to_owned(),
            None => format!("fake-{}", std::process::id()),
        };
        emit(&LogEvent::NativeBound { native_id });
        let mut background = self.options.number("--background-ms");
        let mut background_until = None;
        loop {
            if let Some(message) = self.waiting.pop_front() {
                let text = format!("echo: {}", message.text);
                self.turn(Some(message), &text)?;
                if background > 0 {
                    emit(&LogEvent::NativeWorkChanged { running: true });
                    background_until = Some(Instant::now() + Duration::from_millis(background));
                    background = 0;
                }
                continue;
            }
            match self.next(background_until)? {
                Some((id, command)) => self.keep(id, command),
                None => {
                    background_until = None;
                    self.turn(None, "the background work is done")?;
                    emit(&LogEvent::NativeWorkChanged { running: false });
                }
            }
        }
    }
}

fn main() {
    let options = Options(std::env::args().collect());
    let mut balloon = vec![0_u8; options.number("--alloc-mb") as usize * 1024 * 1024];
    for page in balloon.chunks_mut(4096) {
        page[0] = 1;
    }
    let _tool = options.has("--leave-tool").then(|| {
        let mut tool = Command::new("sleep");
        tool.arg("20").stdout(Stdio::null()).stderr(Stdio::null());
        tool.spawn().expect("sleep")
    });
    let (sender, commands) = channel();
    std::thread::spawn(move || {
        for line in stdin().lines() {
            let line: serde_json::Value =
                serde_json::from_str(&line.expect("text")).expect("a command");
            let id = line["id"].as_str().expect("an ID").to_owned();
            let command = serde_json::from_value(line["command"].clone()).expect("a command");
            let _ = sender.send((id, command));
        }
    });
    let mut agent = Agent {
        options,
        commands,
        waiting: VecDeque::new(),
    };
    let _closed = agent.work();
    drop(balloon);
}
