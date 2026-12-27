//! The engine's fake CLI: it takes `FakeLine`s and prints `HarnessEvent`s. Each message gets one
//! execution, `echo: <text>`, and one that joins adds to it. It ends when stdin closes.
//!
//! `--hold-ms N` keeps each execution open that long, using no CPU. `--alloc-mb N` holds that much
//! memory. `--permission` asks in the middle of each execution. `--run C` runs a shell command in each
//! and adds what it prints. `--leave-tool` starts a command that outlives this. `--background-ms N` runs
//! work of its own after the first execution, then says so in one of its own. `--lose-messages` never
//! says that it read one. `--linger-ms N` keeps it running that long after stdin closes.
//!
//! `--tui` makes it a program for a person's terminal instead: it answers each line, and says when it
//! is interrupted or its window changes. `exit N` ends it, and `env X` shows a variable.

use meridian_engine::adapter::FakeLine;
use meridian_engine::events::HarnessEvent;
use std::collections::VecDeque;
use std::io::{Write, stdin, stdout};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

fn emit(event: &HarnessEvent) {
    let line = serde_json::to_string(event).expect("an event is JSON");
    writeln!(stdout(), "{line}").expect("the shim reads this");
}

fn say(text: &str) {
    emit(&HarnessEvent::Stream {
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
    lines: Receiver<FakeLine>,
    waiting: VecDeque<Message>,
}

/// Its stdin has closed.
struct Closed;

impl Agent {
    fn next(&self, until: Option<Instant>) -> Result<Option<FakeLine>, Closed> {
        let Some(until) = until else {
            return self.lines.recv().map(Some).map_err(|_| Closed);
        };
        let left = until.saturating_duration_since(Instant::now());
        match self.lines.recv_timeout(left) {
            Ok(line) => Ok(Some(line)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Closed),
        }
    }

    fn execute(&mut self, message: Option<Message>, background: bool) -> Result<(), Closed> {
        let mut text = match &message {
            Some(message) => format!("echo: {}", message.text),
            None => "the background work is done".to_owned(),
        };
        let message_ids = message.into_iter().map(|message| message.id).collect();
        emit(&HarnessEvent::ExecutionStarted { message_ids });
        say(&text);
        let mut asking = self.options.has("--permission").then(|| "ask-1".to_owned());
        if let Some(id) = asking.clone() {
            emit(&HarnessEvent::PermissionOpened {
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
            let part = match self.next(until)? {
                None => break,
                Some(FakeLine::Answer { allow, .. }) => {
                    let id = asking.take().unwrap_or_default();
                    let decision = if allow { "allow" } else { "deny" }.to_owned();
                    emit(&HarnessEvent::PermissionClosed { id, decision });
                    if allow { " [allowed]" } else { " [denied]" }.to_owned()
                }
                Some(FakeLine::Interrupt) => {
                    let (interrupt_id, text) = (None, String::new());
                    emit(&HarnessEvent::ExecutionCancelled { interrupt_id, text });
                    return Ok(());
                }
                Some(FakeLine::Message {
                    id,
                    text,
                    join: true,
                }) => {
                    let message_ids = vec![id];
                    emit(&HarnessEvent::ExecutionJoined { message_ids });
                    format!(" + {text}")
                }
                Some(FakeLine::Message { id, text, .. }) => {
                    self.waiting.push_back(Message { id, text });
                    continue;
                }
            };
            say(&part);
            text += &part;
        }
        if background {
            emit(&HarnessEvent::BackgroundChanged { running: true });
        }
        emit(&HarnessEvent::ExecutionCompleted { text });
        Ok(())
    }

    fn work(&mut self) -> Result<(), Closed> {
        let native_id = match self.options.value("--resume") {
            Some(id) => id.to_owned(),
            None => format!("fake-{}", std::process::id()),
        };
        emit(&HarnessEvent::NativeBound { native_id });
        let mut background = self.options.number("--background-ms");
        let mut background_until = None;
        loop {
            if let Some(message) = self.waiting.pop_front() {
                self.execute(Some(message), background > 0)?;
                if background > 0 {
                    background_until = Some(Instant::now() + Duration::from_millis(background));
                    background = 0;
                }
                continue;
            }
            match self.next(background_until)? {
                Some(FakeLine::Message { .. }) if self.options.has("--lose-messages") => {}
                Some(FakeLine::Message { id, text, .. }) => {
                    self.waiting.push_back(Message { id, text });
                }
                Some(_) => {}
                None => {
                    background_until = None;
                    self.execute(None, false)?;
                    emit(&HarnessEvent::BackgroundChanged { running: false });
                }
            }
        }
    }
}

/// Not `println!`, which panics once the terminal is gone.
fn show(line: &str) {
    let _ = writeln!(stdout(), "{line}");
}

fn tui(options: &Options) {
    #[cfg(unix)]
    show_signals();
    show(&format!(
        "READY {} {:?}",
        std::process::id(),
        &options.0[1..]
    ));
    for line in stdin().lines().map_while(Result::ok) {
        match line.split_once(' ') {
            Some(("exit", code)) => std::process::exit(code.parse().expect("a number")),
            Some(("env", name)) => show(&format!("{name} is {:?}", std::env::var(name).ok())),
            _ => show(&format!("got: {line}")),
        }
    }
}

#[cfg(unix)]
fn show_signals() {
    // SAFETY: the set and the size are plain data that outlive each call. Only this thread runs yet, so
    // every later one blocks these signals too, and one alone takes them.
    unsafe {
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGINT);
        libc::sigaddset(&mut signals, libc::SIGWINCH);
        // Without a handler macOS drops this one, even while it is blocked.
        extern "C" fn handler(_: i32) {}
        libc::signal(libc::SIGWINCH, handler as *const () as libc::sighandler_t);
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
        std::thread::spawn(move || {
            loop {
                let mut signal = 0;
                libc::sigwait(&signals, &mut signal);
                if signal == libc::SIGINT {
                    show("interrupted");
                    continue;
                }
                let mut size: libc::winsize = std::mem::zeroed();
                libc::ioctl(0, libc::TIOCGWINSZ, &mut size);
                show(&format!("window: {}x{}", size.ws_col, size.ws_row));
            }
        });
    }
}

fn main() {
    let options = Options(std::env::args().collect());
    if options.has("--tui") {
        return tui(&options);
    }
    let mut balloon = vec![0_u8; options.number("--alloc-mb") as usize * 1024 * 1024];
    for page in balloon.chunks_mut(4096) {
        page[0] = 1;
    }
    let _tool = options.has("--leave-tool").then(|| {
        let mut tool = Command::new("sleep");
        tool.arg("20").stdout(Stdio::null()).stderr(Stdio::null());
        tool.spawn().expect("sleep")
    });
    let (sender, lines) = channel();
    std::thread::spawn(move || {
        for line in stdin().lines() {
            let line = serde_json::from_str(&line.expect("text")).expect("a line of ours");
            let _ = sender.send(line);
        }
    });
    let mut agent = Agent {
        options,
        lines,
        waiting: VecDeque::new(),
    };
    let _closed = agent.work();
    let linger = agent.options.number("--linger-ms");
    std::thread::sleep(Duration::from_millis(linger));
    drop(balloon);
}
