//! A real CLI, launched as an adapter plans it and driven by the engine, for the live tests.

use meridian_engine::adapter::{Connection, LaunchRequest, adapter, plan_launch};
use meridian_engine::core::{Engine, EngineStep, Input};
use meridian_engine::events::HarnessEvent as Event;
use meridian_engine::{AttemptSpec, CliStdio, LaunchMode, RunningCli, http, start_cli};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

#[path = "stream_cutter.rs"]
mod stream_cutter;
pub use stream_cutter::StreamCutter;

const LIMIT: Duration = Duration::from_secs(120);

pub struct DrivenCli {
    engine: Engine,
    cli: RunningCli,
    stdin: Option<File>,
    /// Where the lines for a server go.
    requests: Option<Sender<String>>,
    /// Of a server.
    pub cutter: Option<StreamCutter>,
    stdout: Receiver<String>,
    stderr: Option<JoinHandle<String>>,
    started: Instant,
    pub events: Vec<Event>,
    /// What every request for permission is answered with. None leaves it open.
    pub grants: Option<bool>,
}

/// Read a stream to its end on a thread of its own, so that the CLI never blocks on a full pipe.
pub fn drain(stream: Option<File>) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut text);
        }
        String::from_utf8_lossy(&text).into_owned()
    })
}

/// A CLI may take a message whose ID it has seen before for one that it has read, so none comes twice.
fn message_id() -> String {
    static SENT: AtomicU64 = AtomicU64::new(0);
    let sent = SENT.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_micros() as u64;
    let id = format!("{now:016x}");
    format!("{}-{}-4000-8000-{sent:012x}", &id[4..12], &id[12..])
}

impl DrivenCli {
    pub fn start(request: &LaunchRequest, record_path: &Path) -> Self {
        let plan = plan_launch(request).unwrap();
        let mut env: Vec<_> = std::env::vars_os()
            .filter(|(name, _)| !plan.env_remove.contains(name))
            .filter(|(name, _)| !plan.env.iter().any(|(set, _)| set == name))
            .collect();
        env.extend(plan.env);
        let password = message_id();
        if let Connection::Http(server) = plan.connection {
            env.push((server.password_variable.into(), password.clone().into()));
        }
        let (cli, stdio) = start_cli(AttemptSpec {
            attempt_id: format!("live-{}", message_id()),
            record_path: record_path.to_owned(),
            program: plan.program,
            args: plan.args,
            cwd: Some(request.cwd.clone()),
            env,
            mode: LaunchMode::Contained,
            stdin_piped: true,
            stdout_piped: true,
            stderr_piped: true,
        })
        .unwrap();
        let CliStdio {
            stdin,
            stdout,
            stderr,
        } = stdio;
        let (line, lines) = channel();
        let output = stdout.unwrap();
        let (mut requests, mut cutter) = (None, None);
        match plan.connection {
            Connection::Stdio => {
                std::thread::spawn(move || {
                    for read in BufReader::new(output).lines().map_while(Result::ok) {
                        let _ = line.send(read);
                    }
                });
            }
            Connection::Http(server) => {
                let (output, new) = StreamCutter::new(output, server.events);
                cutter = Some(new);
                let (sender, receiver) = channel();
                requests = Some(sender);
                std::thread::spawn(move || {
                    http::run(server, &password, output, receiver, move |read| {
                        let _ = line.send(read);
                    });
                });
            }
        }
        let mut driven = Self {
            engine: Engine::new(adapter(request), plan.cache_lifetime_secs),
            cli,
            stdin,
            requests,
            cutter,
            stdout: lines,
            stderr: Some(drain(stderr)),
            started: Instant::now(),
            events: Vec::new(),
            grants: Some(true),
        };
        driven.input(Input::Opened);
        driven
    }

    fn take(&mut self, step: EngineStep) {
        for line in step.lines_to_write {
            match &self.requests {
                Some(requests) => requests.send(line).unwrap(),
                None => writeln!(self.stdin.as_mut().unwrap(), "{line}").unwrap(),
            }
        }
        if step.request_signal_interrupt {
            self.cli.interrupt().unwrap();
        }
        self.events.extend(step.events.iter().cloned());
        for event in step.events {
            if let Event::PermissionOpened { id, .. } = event
                && let Some(allow) = self.grants
            {
                let message = None;
                self.input(Input::Answer { id, allow, message });
            }
        }
    }

    pub fn input(&mut self, input: Input) {
        let step = self.engine.input(input);
        self.take(step);
    }

    pub fn send(&mut self, text: &str) {
        self.message(text, false);
    }

    /// The message's ID.
    pub fn message(&mut self, text: &str, may_join: bool) -> String {
        let id = message_id();
        self.input(Input::Message {
            id: id.clone(),
            text: text.into(),
            may_join,
        });
        id
    }

    /// Take in what the CLI writes in this time. False once its output has ended.
    pub fn listen(&mut self, time: Duration) -> bool {
        let until = Instant::now() + time;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.stdout.recv_timeout(left) {
                Ok(line) => {
                    let step = self.engine.stdout_line(&line);
                    self.take(step);
                }
                Err(RecvTimeoutError::Timeout) => {
                    let now_ms = self.started.elapsed().as_millis() as u64;
                    let step = self.engine.tick(now_ms);
                    self.take(step);
                    return true;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.exited();
                    return false;
                }
            }
        }
    }

    fn exited(&mut self) {
        let is_exit = |event: &Event| matches!(event, Event::HarnessExited { .. });
        if self.events.iter().any(is_exit) {
            return;
        }
        let stdin = self.stdin.take();
        let exit = self.cli.end(stdin, Duration::from_secs(10)).unwrap();
        let step = self
            .engine
            .exited(exit.code, exit.signal, exit.killed, None);
        self.take(step);
    }

    /// Go on until an event since `from` is such a one.
    pub fn until<T>(&mut self, from: usize, found: impl Fn(&Event) -> Option<T>) -> T {
        let limit = Instant::now() + LIMIT;
        let mut goes_on = true;
        loop {
            if let Some(found) = self.events[from..].iter().find_map(&found) {
                return found;
            }
            if !goes_on || Instant::now() > limit {
                let _ = self.cli.end(self.stdin.take(), Duration::from_secs(2));
                let stderr = self.stderr.take().unwrap().join().unwrap();
                panic!("ended or silent: {:#?}\nstderr: {stderr}", self.events);
            }
            goes_on = self.listen(Duration::from_millis(100));
        }
    }

    /// What a message is answered with, or why it isn't.
    pub fn ask(&mut self, text: &str) -> Result<String, String> {
        let from = self.events.len();
        self.send(text);
        self.until(from, ending)
    }

    pub fn native_id(&mut self) -> String {
        self.until(0, |event| match event {
            Event::NativeBound { native_id } => Some(native_id.clone()),
            _ => None,
        })
    }

    /// All that happened, the CLI's exit too.
    pub fn end(mut self) -> Vec<Event> {
        let stdin = self.stdin.take();
        self.cli.end(stdin, Duration::from_secs(10)).unwrap();
        // A tool that it left may hold its output open.
        self.listen(Duration::from_secs(1));
        self.exited();
        self.events
    }
}

pub fn ending(event: &Event) -> Option<Result<String, String>> {
    match event {
        Event::ExecutionCompleted { text } => Some(Ok(text.clone())),
        Event::ExecutionError { reason, detail, .. } => Some(Err(format!("{reason}: {detail:?}"))),
        Event::ExecutionCancelled { .. } => Some(Err("cancelled".into())),
        Event::MessageFailed { reason, .. } => Some(Err(reason.clone())),
        _ => None,
    }
}
