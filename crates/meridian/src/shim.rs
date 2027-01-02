//! Runs one CLI and writes what happens to its log. It outlives any daemon, as containerd's shim does
//! for a container.
//!
//! **The shim is the engine's host** (`meridian-engine`'s `core::Engine`): all it adds is the log, the pipes and the
//! connection. A step's events are in the log before its lines go to the CLI, and one step is one write. An event
//! exists once, in the engine's `events.rs`; `LogEvent` adds only what a shim alone knows.

pub mod chat;
pub mod client;
mod codex;
mod fork;
mod opencode;
mod proxy;
mod server;

pub use fork::fork_attempt;

use crate::ShimLock;
use crate::files;
use crate::policy_file::{policy_hook, policy_in};
use crate::transport::{Home, START_LIMIT, random_id};
use crate::wire::{
    BUILD, COMMANDS, CommandKind, DaemonHello, LogEvent, LogLine, LogNotice, Opening, ShimCommand,
    ShimHello, ShimLaunch, now_ms,
};
use fork::Forking;
use meridian_engine::adapter::{
    LaunchPlan, LaunchRequest, Policy, PolicyHook, SessionMode, capabilities, plan_launch,
};
use meridian_engine::core::{Engine, EngineStep, Input};
use meridian_engine::events::HarnessEvent;
use meridian_engine::setup::{policy_settings, task_dir_settings};
use meridian_engine::{
    AttemptSpec, DEFAULT_GRACE, EngineError, ExitOutcome, LaunchMode, RunningCli, own_birth,
    start_cli,
};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc as blocking};
use std::thread;
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, interval, sleep, sleep_until, timeout_at};

/// Without a daemon, how long a CLI may do nothing before it is closed. Never the server behind a person's
/// TUI, which only the end of that TUI closes.
const ALONE_LIMIT: Duration = Duration::from_secs(60);

/// Text of an execution is logged at most this long after it came.
const TEXT_INTERVAL: Duration = Duration::from_millis(100);

/// How much is kept of what the CLI wrote to stderr: its end.
const LONGEST_COMPLAINT: usize = 4 << 10;

const CLOSED_EARLY: &str = "closed before its CLI started";

pub fn run() -> io::Result<()> {
    let launch: ShimLaunch = serde_json::from_reader(io::stdin().lock())?;
    let mut log = Log::create(&launch.log_path)?;
    log.append(vec![LogEvent::ShimStarted {
        build: BUILD.to_owned(),
        pid: std::process::id(),
        birth: own_birth()?,
    }]);
    if launch.tui_server {
        return in_runtime(server::serve(launch, log));
    }
    let (plan, engine) = match plan(&launch, files::read) {
        Ok((request, plan)) => {
            let engine = Engine::new(&request, plan.cache_lifetime_secs);
            (plan, engine)
        }
        Err(error) => {
            log.append(vec![LogEvent::Harness(HarnessEvent::HarnessExited {
                code: None,
                signal: None,
                killed: 0,
                error: Some(format!("the CLI can't be started: {error}")),
            })]);
            return Ok(());
        }
    };
    in_runtime(async {
        let (sender, events, logged) = connect(&launch, COMMANDS)?;
        let shim = Shim {
            launch,
            plan,
            engine,
            begun: Instant::now(),
            log,
            text: Text::default(),
            complaint: Complaint::default(),
            open_streams: 2,
            logged,
            sender,
            taken: HashSet::new(),
            cli: Cli::NotStarted,
            alone_since: Some(Instant::now()),
        };
        shim.work(events).await;
        Ok(())
    })
}

fn in_runtime(work: impl Future<Output = io::Result<()>>) -> io::Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(work)
}

type Connected = (mpsc::Sender<Event>, mpsc::Receiver<Event>, Arc<Notify>);

/// To the daemon, for good. It is told to read the log whenever the [`Notify`] is.
fn connect(launch: &ShimLaunch, commands: &[&str]) -> io::Result<Connected> {
    let home = Home::open(&launch.home)?;
    let (sender, events) = mpsc::channel(64);
    let logged = Arc::new(Notify::new());
    let hello = Opening::Shim(ShimHello {
        thread_handle: launch.thread_handle.clone(),
        proc_num: launch.proc_num,
        shim_key: launch.shim_key.clone(),
        build: BUILD.to_owned(),
        commands: commands.iter().map(|it| (*it).to_owned()).collect(),
    });
    let image = launch.daemon_image.clone();
    tokio::spawn(stay_connected(
        home,
        image,
        hello,
        sender.clone(),
        logged.clone(),
    ));
    Ok((sender, events, logged))
}

/// The environment the daemon handed over, without what the plan takes out.
fn environment(
    given: Vec<(String, String)>,
    is_out: impl Fn(&OsString) -> bool,
) -> Vec<(OsString, OsString)> {
    let given = given
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()));
    given.filter(|(name, _)| !is_out(name)).collect()
}

fn planned_environment(
    plan: &LaunchPlan,
    given: Vec<(String, String)>,
) -> Vec<(OsString, OsString)> {
    let mut env = environment(given, |name| {
        plan.env_remove.contains(name) || plan.env.iter().any(|(set, _)| set == name)
    });
    env.extend(plan.env.iter().cloned());
    env
}

fn session_mode(launch: &ShimLaunch) -> SessionMode {
    match (&launch.resume, &launch.fork) {
        (Some(native_id), _) => SessionMode::Resume(native_id.clone()),
        (None, Some(parent)) => SessionMode::Fork(parent.clone()),
        (None, None) => SessionMode::Fresh,
    }
}

/// What the agent is held to, and the hook that decides by it.
fn policy(
    launch: &ShimLaunch,
    read: impl Fn(&Path) -> io::Result<String>,
) -> io::Result<(Policy, Option<PolicyHook>)> {
    let Some(file) = &launch.policy_file else {
        return Ok((Policy::default(), None));
    };
    let hook = policy_hook(&launch.daemon_image, file)?;
    Ok((policy_in(read(file), file)?, Some(hook)))
}

fn request(
    launch: &ShimLaunch,
    read: impl Fn(&Path) -> io::Result<String>,
) -> io::Result<LaunchRequest> {
    let system_prompt = launch.system_prompt_file.as_ref();
    // Its record is `procs/<n>.pid` in there.
    let thread_directory = launch.record_path.ancestors().nth(2);
    let (policy, policy_hook) = policy(launch, &read)?;
    Ok(LaunchRequest {
        model: launch.model.clone(),
        policy,
        policy_hook,
        task_dir: launch.task_dir.clone(),
        system_prompt: system_prompt.map(|it| read(it)).transpose()?,
        system_prompt_file: launch.system_prompt_file.clone(),
        instructions_name: launch.instructions_name.clone(),
        instructions_changed: launch.instructions_changed,
        own_dir: thread_directory.map(|it| it.join("instructions")),
        cli_path: launch.program.clone(),
        ..LaunchRequest::new(launch.harness, session_mode(launch), launch.cwd.clone())
    })
}

/// The one place where a shim plans a CLI's start. A fork that is made apart has two, and each is planned here. **What is read of
/// the user's own setup holds their logins**, so nothing of it leaves the program that plans, which is the shim, or the daemon for
/// `--dry-run` ([`LaunchPlan::shown_args`]). `read` gives a text of the launch's own, which for the daemon isn't on disk.
pub fn plan(
    launch: &ShimLaunch,
    read: impl Fn(&Path) -> io::Result<String>,
) -> io::Result<(LaunchRequest, LaunchPlan)> {
    let mut request = request(launch, read)?;
    let environment = environment(launch.env.clone(), |_| false);
    if request.task_dir.is_some() {
        // A CLI may read a file that we can't. The agent then only works there as it could without this.
        request.task_dir_settings = task_dir_settings(&request, &environment)
            .inspect_err(|error| eprintln!("the agent isn't let into its directory: {error}"))
            .unwrap_or_default();
    }
    request.policy_settings = policy_settings(&request, &environment)?;
    let plan = plan_launch(&request).map_err(io::Error::other)?;
    Ok((request, plan))
}

struct Log {
    lock: ShimLock,
    lines: u64,
}

impl Log {
    fn create(path: &Path) -> io::Result<Self> {
        let lock = ShimLock::create_exclusive(path)?;
        Ok(Self { lock, lines: 0 })
    }

    /// What happened at one moment goes in one write, so that a reader rarely sees half of it.
    fn append(&mut self, events: Vec<LogEvent>) {
        let mut bytes = Vec::new();
        for event in events {
            self.lines += 1;
            let line = LogLine {
                line: self.lines,
                ts_ms: now_ms(),
                event,
            };
            serde_json::to_writer(&mut bytes, &line).expect("an event is always JSON");
            bytes.push(b'\n');
        }
        write_or_wait(&mut self.lock.file(), &bytes);
    }
}

/// Returns once all of it is written. On a full disk that means waiting, and with it stops reading
/// from the CLI, so nothing is dropped.
fn write_or_wait(file: &mut impl Write, mut rest: &[u8]) {
    while !rest.is_empty() {
        // Nobody else writes here, so half a line is simply continued.
        match file.write(rest) {
            Ok(written @ 1..) => rest = &rest[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Ok(0) | Err(_) => thread::sleep(Duration::from_millis(500)),
        }
    }
}

enum Event {
    Connected,
    Disconnected,
    Command(ShimCommand),
    /// A line the CLI wrote.
    Output(String),
    OutputEnded,
    /// The same on stderr.
    Complaint(Vec<u8>),
    ComplaintsEnded,
    /// The fork that its CLI makes apart is there, by this ID, or why it isn't.
    Forked(Result<String, String>),
    Ended(Result<ExitOutcome, EngineError>),
}

enum Cli {
    NotStarted,
    Forking(Forking),
    Running {
        cli: Box<RunningCli>,
        /// Lines for it.
        input: blocking::Sender<String>,
        /// A second handle on its stdin, which stays open until the engine closes it.
        stdin: File,
    },
    Ending,
}

/// The end of what the CLI wrote to stderr.
#[derive(Default)]
struct Complaint(Vec<u8>);

impl Complaint {
    fn add(&mut self, line: Vec<u8>) {
        self.0.extend(line);
        let excess = self.0.len().saturating_sub(LONGEST_COMPLAINT);
        self.0.drain(..excess);
    }

    fn with(&self, what: String) -> Option<String> {
        let complaint = String::from_utf8_lossy(&self.0);
        let complaint = complaint.trim();
        (!complaint.is_empty()).then(|| format!("{what}: {complaint}"))
    }
}

/// Text that isn't in the log yet, all of one kind.
#[derive(Default)]
struct Text {
    text: String,
    reasoning: bool,
    due: Option<Instant>,
}

impl Text {
    /// In lines that the daemon can pass on as they are, however much the CLI wrote at once.
    fn take(&mut self) -> Vec<LogEvent> {
        const LONGEST: usize = 256 << 10;
        self.due = None;
        let text = std::mem::take(&mut self.text);
        let reasoning = self.reasoning;
        let mut events = Vec::new();
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let (text, after) = rest.split_at(rest.floor_char_boundary(LONGEST));
            let text = text.to_owned();
            events.push(LogEvent::Harness(HarnessEvent::Stream { text, reasoning }));
            rest = after;
        }
        events
    }
}

struct Shim {
    launch: ShimLaunch,
    plan: LaunchPlan,
    engine: Engine,
    /// The engine's clock starts here.
    begun: Instant,
    log: Log,
    text: Text,
    complaint: Complaint,
    /// Of its stdout and stderr.
    open_streams: u8,
    logged: Arc<Notify>,
    sender: mpsc::Sender<Event>,
    taken: HashSet<String>,
    cli: Cli,
    /// Since when no daemon has answered and the CLI has had nothing to do.
    alone_since: Option<Instant>,
}

/// Whether there is still something to wait for.
#[derive(PartialEq)]
enum Next {
    Continue,
    Leave,
}

impl Shim {
    async fn work(mut self, mut events: mpsc::Receiver<Event>) {
        let mut tick = interval(Duration::from_secs(1));
        loop {
            let due = self.text.due;
            let event = tokio::select! {
                Some(event) = events.recv() => event,
                () = sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                    self.write_text();
                    continue;
                }
                _ = tick.tick() => {
                    let step = self.engine.tick(self.begun.elapsed().as_millis() as u64);
                    self.carry_out(step);
                    if self.check_on_cli() == Next::Leave {
                        return;
                    }
                    continue;
                }
            };
            let next = match event {
                Event::Connected => {
                    self.alone_since = None;
                    Next::Continue
                }
                Event::Disconnected => {
                    self.alone_since = Some(Instant::now());
                    Next::Continue
                }
                Event::Command(command) => self.take(command),
                Event::Forked(forked) => self.on_forked(forked),
                Event::OutputEnded => {
                    self.open_streams -= 1;
                    self.on_cli_ended();
                    Next::Continue
                }
                Event::Ended(outcome) => {
                    self.drain(&mut events).await;
                    // One that couldn't be ended isn't said to have; the daemon's cleanup tries again.
                    if let Ok(exit) = outcome {
                        let ExitOutcome {
                            code,
                            signal,
                            killed,
                        } = exit;
                        let error = self.why_it_failed(code);
                        let step = self.engine.exited(code, signal, killed, error);
                        self.carry_out(step);
                    }
                    Next::Leave
                }
                written => {
                    self.read(written);
                    Next::Continue
                }
            };
            if next == Next::Leave {
                return;
            }
        }
    }

    /// What the CLI wrote before it ended. A tool it left may hold a pipe open and even go on writing to
    /// it, hence one limit for all of it.
    async fn drain(&mut self, events: &mut mpsc::Receiver<Event>) {
        let limit = Instant::now() + Duration::from_secs(1);
        while self.open_streams > 0
            && let Ok(Some(event)) = timeout_at(limit, events.recv()).await
        {
            self.read(event);
        }
    }

    fn read(&mut self, event: Event) {
        match event {
            Event::Output(line) => {
                let step = self.engine.stdout_line(&line);
                self.carry_out(step);
            }
            Event::Complaint(line) => self.complaint.add(line),
            Event::OutputEnded | Event::ComplaintsEnded => self.open_streams -= 1,
            _ => {}
        }
    }

    /// What the CLI said on stderr, when it failed in the middle of something and so nothing else tells why.
    fn why_it_failed(&self, code: Option<i32>) -> Option<String> {
        let code = code.filter(|code| *code != 0 && !self.engine.core.is_idle())?;
        self.complaint
            .with(format!("the CLI exited with code {code}"))
    }

    fn write_text(&mut self) {
        let text = self.text.take();
        self.record(text);
    }

    fn record(&mut self, events: Vec<LogEvent>) {
        if !events.is_empty() {
            self.log.append(events);
            self.logged.notify_one();
        }
    }

    /// Everything is in the log before the CLI hears of it, and text before the event that follows it.
    fn carry_out(&mut self, step: EngineStep) {
        let mut events = Vec::new();
        for event in step.events {
            match event {
                HarnessEvent::Stream { text, reasoning } => {
                    if reasoning != self.text.reasoning {
                        events.extend(self.text.take());
                        self.text.reasoning = reasoning;
                    }
                    self.text.text += &text;
                    let due = Instant::now() + TEXT_INTERVAL;
                    self.text.due.get_or_insert(due);
                }
                event => {
                    events.extend(self.text.take());
                    events.push(LogEvent::Harness(event));
                }
            }
        }
        if !step.lines_to_write.is_empty() {
            events.extend(self.text.take());
        }
        self.record(events);
        let Cli::Running { cli, input, .. } = &self.cli else {
            return;
        };
        for line in step.lines_to_write {
            // It fails when the CLI has closed its stdin; its end says the rest.
            let _ = input.send(line);
        }
        if step.request_signal_interrupt
            && let Err(error) = cli.interrupt()
        {
            eprintln!("can't interrupt the CLI: {error}");
        }
        if step.close_stdin {
            self.end_cli();
        }
    }

    fn check_on_cli(&mut self) -> Next {
        // Its output may not end with it, when a tool it left holds the pipe.
        let exited = match &mut self.cli {
            Cli::Running { cli, .. } => matches!(cli.try_wait(), Ok(Some(_))),
            _ => false,
        };
        // An execution may be silent for long, but one that asks waits for an answer only a daemon brings.
        let core = &self.engine.core;
        if let Some(since) = &mut self.alone_since
            && !core.is_idle()
            && core.permissions.is_empty()
        {
            *since = Instant::now();
        }
        let alone = self
            .alone_since
            .is_some_and(|since| since.elapsed() >= ALONE_LIMIT);
        if exited {
            self.on_cli_ended();
        } else if alone {
            return self.close();
        }
        Next::Continue
    }

    fn take(&mut self, command: ShimCommand) -> Next {
        if !self.taken.insert(command.id.clone()) {
            return Next::Continue;
        }
        let id = command.id;
        let taken = LogEvent::CommandTaken {
            id: id.clone(),
            seq: command.seq,
        };
        let mut events = self.text.take();
        events.push(taken);
        self.record(events);
        let input = match command.kind {
            CommandKind::Start => {
                let is_fork = matches!(session_mode(&self.launch), SessionMode::Fork(_));
                return match is_fork && capabilities(self.launch.harness).forks_apart {
                    true => self.fork(),
                    false => self.open(),
                };
            }
            CommandKind::Close => return self.close(),
            CommandKind::Message { text, may_join } => Input::Message { id, text, may_join },
            CommandKind::Answer {
                request_id,
                allow,
                message,
                ..
            } => Input::Answer {
                id: request_id,
                allow,
                message,
            },
            CommandKind::Interrupt { target_message_id } => Input::Interrupt {
                interrupt_id: id,
                target_message_id,
            },
        };
        let step = self.engine.input(input);
        self.carry_out(step);
        Next::Continue
    }

    fn open(&mut self) -> Next {
        match self.start() {
            Ok(running) => {
                self.cli = running;
                let step = self.engine.input(Input::Opened);
                self.carry_out(step);
                Next::Continue
            }
            Err(error) => self.leave_without_cli(format!("the CLI didn't start: {error}")),
        }
    }

    /// Messages wait in the engine meanwhile.
    fn fork(&mut self) -> Next {
        let sender = self.sender.clone();
        let tell = move |forked| {
            let _ = sender.blocking_send(Event::Forked(forked));
        };
        match Forking::start(&self.launch, tell) {
            Ok(forking) => {
                self.cli = Cli::Forking(forking);
                Next::Continue
            }
            Err(error) => self.leave_without_cli(format!("fork_failed: {error}")),
        }
    }

    /// Go on as with any session to be resumed.
    fn on_forked(&mut self, forked: Result<String, String>) -> Next {
        if matches!(self.cli, Cli::Ending) {
            return self.leave_without_cli(CLOSED_EARLY.to_owned());
        }
        let opened = forked.and_then(|native_id| {
            self.launch.resume = Some(native_id);
            let (request, plan) =
                plan(&self.launch, files::read).map_err(|error| error.to_string())?;
            self.engine.go_on_with(&request, plan.cache_lifetime_secs);
            self.plan = plan;
            Ok(())
        });
        match opened {
            Ok(()) => self.open(),
            Err(error) => self.leave_without_cli(format!("fork_failed: {error}")),
        }
    }

    fn leave_without_cli(&mut self, error: String) -> Next {
        let step = self.engine.exited(None, None, 0, Some(error));
        self.carry_out(step);
        Next::Leave
    }

    fn start(&mut self) -> Result<Cli, EngineError> {
        let plan = self.plan.clone();
        let own_args = std::mem::take(&mut self.launch.args);
        let own_args = own_args.into_iter().map(OsString::from);
        let mut env = planned_environment(&plan, std::mem::take(&mut self.launch.env));
        let password = random_id()?;
        env.extend(plan.connection.variable(&password));
        let (cli, stdio) = start_cli(AttemptSpec {
            attempt_id: self.launch.attempt_id.clone(),
            record_path: self.launch.record_path.clone(),
            program: plan.program,
            args: plan.args.into_iter().chain(own_args).collect(),
            cwd: Some(self.launch.cwd.clone()),
            env,
            mode: LaunchMode::Contained,
            own_files: plan.own_files,
            stdin_piped: true,
            stdout_piped: true,
            stderr_piped: true,
        })?;
        let stdin = stdio.stdin.expect("it is piped");
        let stdout = stdio.stdout.expect("it is piped");
        let stderr = stdio.stderr.expect("it is piped");
        let sender = self.sender.clone();
        let emit = move |line: Option<String>| {
            let _ = sender.blocking_send(line.map_or(Event::OutputEnded, Event::Output));
        };
        let input = plan.connection.start(password, &stdin, stdout, emit)?;
        let sender = self.sender.clone();
        thread::spawn(move || read_complaints(stderr, &sender));
        Ok(Cli::Running {
            cli: Box::new(cli),
            input,
            stdin,
        })
    }

    fn close(&mut self) -> Next {
        match &self.cli {
            Cli::NotStarted => return self.leave_without_cli(CLOSED_EARLY.to_owned()),
            Cli::Forking(forking) => {
                // It says when it is over.
                forking.stop();
                self.cli = Cli::Ending;
            }
            // The engine says when its CLI may end.
            Cli::Running { .. } => {
                let step = self.engine.input(Input::Close);
                self.carry_out(step);
            }
            Cli::Ending => {}
        }
        Next::Continue
    }

    /// By itself, or it closed its output.
    fn on_cli_ended(&mut self) {
        let step = self.engine.input(Input::Ended);
        self.carry_out(step);
        self.end_cli();
    }

    /// It is waited for on a thread of its own, since its output must be read meanwhile.
    fn end_cli(&mut self) {
        if let Cli::Running {
            mut cli,
            input,
            stdin,
        } = std::mem::replace(&mut self.cli, Cli::Ending)
        {
            drop(input);
            let sender = self.sender.clone();
            thread::spawn(move || {
                let outcome = cli.end(Some(stdin), DEFAULT_GRACE);
                let _ = sender.blocking_send(Event::Ended(outcome));
            });
        }
    }
}

fn read_complaints(stream: File, sender: &mpsc::Sender<Event>) {
    read_lines(stream, |line| {
        sender.blocking_send(Event::Complaint(line)).is_ok()
    });
    let _ = sender.blocking_send(Event::ComplaintsEnded);
}

/// Until it ends or `take` wants no more.
fn read_lines(stream: File, take: impl Fn(Vec<u8>) -> bool) {
    let mut stream = BufReader::new(stream);
    loop {
        let mut line = Vec::new();
        if !matches!(stream.read_until(b'\n', &mut line), Ok(1..)) || !take(line) {
            return;
        }
    }
}

/// Reach a daemon, starting one if need be, and pass on its commands, again and again.
async fn stay_connected(
    home: Home,
    image: PathBuf,
    hello: Opening,
    sender: mpsc::Sender<Event>,
    logged: Arc<Notify>,
) {
    // All shims lose a daemon at once. Spread over two seconds, one starts the next for all.
    let wait = Duration::from_millis(1000 + u64::from(std::process::id()) % 2000);
    let mut next_start = Instant::now() + wait;
    loop {
        match home.connect().await {
            Ok(mut connection) => {
                let greeted = connection.send(&hello).await.is_ok()
                    && matches!(connection.receive::<DaemonHello>().await, Ok(Some(_)));
                if greeted {
                    let _ = sender.send(Event::Connected).await;
                    loop {
                        tokio::select! {
                            command = connection.receive() => match command {
                                Ok(Some(command)) => {
                                    let _ = sender.send(Event::Command(command)).await;
                                }
                                _ => break,
                            },
                            () = logged.notified() => {
                                if connection.send(&LogNotice {}).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    let _ = sender.send(Event::Disconnected).await;
                }
                next_start = Instant::now() + wait;
            }
            Err(_) if Instant::now() >= next_start => {
                let until = Instant::now() + START_LIMIT;
                let started = home.start_daemon(&image, until).await;
                next_start = Instant::now() + wait;
                match started {
                    // One that leaves before it is reached was lost like any other.
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => eprintln!("can't start a daemon: {error}"),
                }
                next_start += Duration::from_secs(5);
            }
            Err(_) => {}
        }
        sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Takes a few bytes at a time, and has no room every other time.
    struct FullDisk {
        written: Vec<u8>,
        full: bool,
    }

    impl Write for FullDisk {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.full = !self.full;
            if self.full {
                return Err(io::ErrorKind::StorageFull.into());
            }
            let taken = bytes.len().min(20);
            self.written.extend(&bytes[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_full_disk_neither_drops_nor_doubles_a_byte_of_the_log() {
        let mut disk = FullDisk {
            written: Vec::new(),
            full: false,
        };
        let line = b"{\"line\":1,\"event\":{\"type\":\"stream\"}}\n";
        write_or_wait(&mut disk, line);
        assert_eq!(disk.written, line);
    }
}
