//! A real CLI, launched as an adapter plans it and driven by the engine, for the live tests.

use meridian_engine::adapter::{Connection, LaunchPlan, LaunchRequest, plan_launch};
use meridian_engine::core::{Engine, EngineStep, Input};
use meridian_engine::events::HarnessEvent as Event;
use meridian_engine::{AttemptSpec, CliStdio, ExitOutcome, LaunchMode, RunningCli, start_cli};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

#[path = "stream_cutter.rs"]
mod stream_cutter;
pub use stream_cutter::StreamCutter;

const LIMIT: Duration = Duration::from_secs(120);

pub struct DrivenCli {
    engine: Engine,
    cli: RunningCli,
    /// Its stdin, and where the lines for it go. The CLI ends once both are dropped.
    input: Option<(File, Sender<String>)>,
    /// Of a server.
    pub cutter: Option<StreamCutter>,
    /// None is its end.
    stdout: Receiver<Option<String>>,
    stderr: Option<JoinHandle<String>>,
    started: Instant,
    pub events: Vec<Event>,
    /// All that went to it and came from it, with the milliseconds since its start. Shown when a test fails.
    lines: Vec<String>,
    /// What every request for permission is answered with. None leaves it open.
    pub grants: Option<bool>,
    may_end: bool,
}

/// For a sandbox's `temp_dir`, whose path has to be short.
pub fn temp_place() -> TempDir {
    let directory = match cfg!(windows) {
        true => std::env::temp_dir(),
        false => "/tmp".into(),
    };
    let place = tempfile::Builder::new().prefix("mlt").tempdir_in(directory);
    place.unwrap()
}

pub fn real(directory: &TempDir) -> PathBuf {
    directory.path().canonicalize().unwrap()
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
        Self::start_plan(request, plan_launch(request).unwrap(), record_path)
    }

    pub fn start_plan(request: &LaunchRequest, plan: LaunchPlan, record_path: &Path) -> Self {
        let engine = Engine::new(request, plan.cache_lifetime_secs);
        let mut env: Vec<_> = std::env::vars_os()
            .filter(|(name, _)| !plan.env_remove.contains(name))
            .filter(|(name, _)| !plan.env.iter().any(|(set, _)| set == name))
            .collect();
        env.extend(plan.env);
        let password = message_id();
        env.extend(plan.connection.variable(&password));
        let (cli, stdio) = start_cli(AttemptSpec {
            attempt_id: format!("live-{}", message_id()),
            record_path: record_path.to_owned(),
            program: plan.program,
            args: plan.args,
            cwd: Some(request.cwd.clone()),
            env,
            mode: LaunchMode::Contained,
            mount_points: plan.mount_points,
            own_files: plan.own_files,
            stdin_piped: true,
            stdout_piped: true,
            stderr_piped: true,
        })
        .unwrap();
        assert_eq!(cli.warning(), None);
        let CliStdio {
            stdin,
            stdout,
            stderr,
        } = stdio;
        let (line, lines) = channel();
        let emit = move |read| {
            let _ = line.send(read);
        };
        let (stdin, stdout) = (stdin.unwrap(), stdout.unwrap());
        let start = plan.connection;
        let (requests, cutter) = match start {
            Connection::Stdio => (start.start(password, &stdin, stdout, emit), None),
            Connection::Http(server) => {
                let (stdout, cutter) = StreamCutter::new(stdout, server.events);
                (start.start(password, &stdin, stdout, emit), Some(cutter))
            }
        };
        let mut driven = Self {
            engine,
            cli,
            input: Some((stdin, requests.unwrap())),
            cutter,
            stdout: lines,
            stderr: Some(drain(stderr)),
            started: Instant::now(),
            events: Vec::new(),
            lines: Vec::new(),
            grants: Some(true),
            may_end: false,
        };
        driven.input(Input::Opened);
        driven
    }

    fn note(&mut self, way: char, line: &str) {
        let line: String = line.chars().take(600).collect();
        let at = self.started.elapsed().as_millis();
        self.lines.push(format!("{at} {way} {line}"));
    }

    fn take(&mut self, step: EngineStep) {
        for line in step.lines_to_write {
            self.note('>', &line);
            // Its end says why it takes no more.
            if let Some((_, lines)) = &self.input {
                let _ = lines.send(line);
            }
        }
        if step.request_signal_interrupt {
            self.cli.interrupt().unwrap();
        }
        self.may_end |= step.close_stdin;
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

    /// Opens the conversation without a message.
    pub fn open(&mut self) {
        let step = self.engine.open_conversation();
        self.take(step);
    }

    fn has_sent(&self, method: &str) -> bool {
        self.lines
            .iter()
            .any(|it| it.contains(" > ") && it.contains(method))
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
        self.listen_until(time, |_| false)
    }

    /// Up to the very line after which this went out. The CLI may answer it at once, and the next would go out then.
    pub fn until_sent(&mut self, method: &str) {
        let is_sent = |it: &Self| it.has_sent(method);
        while !is_sent(self) {
            assert!(self.listen_until(Duration::from_millis(50), is_sent));
        }
    }

    fn listen_until(&mut self, time: Duration, is_enough: impl Fn(&Self) -> bool) -> bool {
        let until = Instant::now() + time;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.stdout.recv_timeout(left) {
                Ok(Some(line)) => {
                    self.note('<', &line);
                    let step = self.engine.stdout_line(&line);
                    self.take(step);
                    if is_enough(self) {
                        return true;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    let now_ms = self.started.elapsed().as_millis() as u64;
                    let step = self.engine.tick(now_ms);
                    self.take(step);
                    return true;
                }
                Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                    self.exited();
                    return false;
                }
            }
        }
    }

    /// As a host does it: when the engine says that the CLI may end.
    fn close(&mut self) {
        self.input(Input::Close);
        let limit = Instant::now() + Duration::from_secs(10);
        while !self.may_end && Instant::now() < limit && self.listen(Duration::from_millis(50)) {}
        assert!(self.may_end || self.has_exited(), "it never let go");
    }

    fn end_cli(&mut self, grace: Duration) -> ExitOutcome {
        let stdin = self.input.take().map(|(stdin, _)| stdin);
        self.cli.end(stdin, grace).unwrap()
    }

    fn has_exited(&self) -> bool {
        let is_exit = |event: &Event| matches!(event, Event::HarnessExited { .. });
        self.events.iter().any(is_exit)
    }

    fn exited(&mut self) {
        if self.has_exited() {
            return;
        }
        let exit = self.end_cli(Duration::from_secs(10));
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
                self.end_cli(Duration::from_secs(2));
                let stderr = self.stderr.take().unwrap().join().unwrap();
                let (events, lines) = (&self.events, self.lines.join("\n"));
                panic!("ended or silent: {events:#?}\nlines:\n{lines}\nstderr: {stderr}");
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
        self.close();
        self.end_cli(Duration::from_secs(10));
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
