//! Runs one CLI and writes what happens to its log. It outlives any daemon.

use crate::WorkerLock;
use crate::transport::Home;
use crate::wire::{
    BUILD, COMMANDS, CommandKind, DaemonHello, LogEvent, LogLine, LogNotice, Opening,
    WorkerCommand, WorkerHello, WorkerLaunch, now_ms,
};
use meridian_engine::{
    AttemptSpec, DEFAULT_GRACE, EngineError, ExitOutcome, LaunchMode, RunningCli, own_birth,
    start_cli,
};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc as blocking};
use std::thread;
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, interval, sleep, sleep_until, timeout};

/// Without a daemon, how long a CLI may do nothing before it is closed.
const ALONE_LIMIT: Duration = Duration::from_secs(60);

/// Text of a turn is logged at most this long after it came.
const TEXT_INTERVAL: Duration = Duration::from_millis(100);

pub fn run() -> io::Result<()> {
    let launch: WorkerLaunch = serde_json::from_reader(io::stdin().lock())?;
    let mut log = Log::create(&launch.log_path)?;
    log.append(LogEvent::WorkerStarted {
        build: BUILD.to_owned(),
        pid: std::process::id(),
        birth: own_birth()?,
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let home = Home::open(&launch.home)?;
        let driver = Driver::for_harness(&launch.harness, launch.program.is_some())?;
        let (sender, events) = mpsc::channel(64);
        let logged = Arc::new(Notify::new());
        let hello = Opening::Worker(WorkerHello {
            thread_handle: launch.thread_handle.clone(),
            proc_num: launch.proc_num,
            worker_key: launch.worker_key.clone(),
            build: BUILD.to_owned(),
            commands: COMMANDS.map(str::to_owned).into(),
        });
        let image = launch.daemon_image.clone();
        tokio::spawn(stay_connected(
            home,
            image,
            hello,
            sender.clone(),
            logged.clone(),
        ));
        let worker = Worker {
            launch,
            driver,
            log,
            text: Text::default(),
            logged,
            sender,
            taken: HashSet::new(),
            cli: Cli::NotStarted,
            alone_since: Some(Instant::now()),
        };
        worker.work(events).await;
        Ok(())
    })
}

struct Log {
    lock: WorkerLock,
    lines: u64,
}

impl Log {
    fn create(path: &Path) -> io::Result<Self> {
        let lock = WorkerLock::create_exclusive(path)?;
        Ok(Self { lock, lines: 0 })
    }

    /// Returns once the line is written. On a full disk that means waiting, and with it stops
    /// reading from the CLI, so nothing is dropped.
    fn append(&mut self, event: LogEvent) {
        self.lines += 1;
        let line = LogLine {
            line: self.lines,
            ts_ms: now_ms(),
            required: event.is_required(),
            event,
        };
        let mut bytes = serde_json::to_vec(&line).expect("an event is always JSON");
        bytes.push(b'\n');
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            // Nobody else writes here, so half a line is simply continued.
            match self.lock.file().write(rest) {
                Ok(written) => rest = &rest[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => thread::sleep(Duration::from_millis(500)),
            }
        }
    }
}

enum Event {
    Connected,
    Disconnected,
    Command(WorkerCommand),
    /// A line the CLI wrote.
    Output(Vec<u8>),
    OutputEnded,
    Ended(Result<ExitOutcome, EngineError>),
}

enum Cli {
    NotStarted,
    Running {
        cli: RunningCli,
        /// Lines for its stdin, written by a thread of their own: it may be slow to read them.
        input: blocking::Sender<String>,
        /// A second handle on its stdin, which stays open until the engine closes it.
        stdin: File,
    },
    Ending,
}

/// Text that isn't in the log yet, all of one kind.
#[derive(Default)]
struct Text {
    text: String,
    reasoning: bool,
    due: Option<Instant>,
}

struct Worker {
    launch: WorkerLaunch,
    driver: Driver,
    log: Log,
    text: Text,
    logged: Arc<Notify>,
    sender: mpsc::Sender<Event>,
    taken: HashSet<String>,
    cli: Cli,
    /// Since when no daemon has answered and the CLI has done nothing.
    alone_since: Option<Instant>,
}

/// Whether there is still something to wait for.
#[derive(PartialEq)]
enum Next {
    Continue,
    Leave,
}

impl Worker {
    async fn work(mut self, mut events: mpsc::Receiver<Event>) {
        let mut tick = interval(Duration::from_secs(1));
        let mut output_ended = false;
        loop {
            let due = self.text.due;
            let event = tokio::select! {
                Some(event) = events.recv() => event,
                () = sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {
                    self.write_text();
                    continue;
                }
                _ = tick.tick() => {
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
                Event::Output(line) => {
                    self.read_output(&line);
                    Next::Continue
                }
                Event::OutputEnded => {
                    output_ended = true;
                    self.close()
                }
                Event::Ended(outcome) => {
                    if !output_ended {
                        self.drain(&mut events).await;
                    }
                    // One that couldn't be ended isn't said to have; the daemon's cleanup tries again.
                    if let Ok(exit) = outcome {
                        self.record(LogEvent::HarnessExited {
                            code: exit.code,
                            signal: exit.signal,
                            killed: exit.killed,
                            error: None,
                        });
                    }
                    Next::Leave
                }
            };
            if next == Next::Leave {
                return;
            }
        }
    }

    /// What the CLI wrote before it ended. A tool it left may hold the pipe open, hence the limit.
    async fn drain(&mut self, events: &mut mpsc::Receiver<Event>) {
        const LIMIT: Duration = Duration::from_secs(1);
        while let Ok(Some(event)) = timeout(LIMIT, events.recv()).await {
            match event {
                Event::Output(line) => self.read_output(&line),
                Event::OutputEnded => return,
                _ => {}
            }
        }
    }

    /// All text that came before an event is in the log before it.
    fn record(&mut self, event: LogEvent) {
        self.write_text();
        self.log.append(event);
        self.logged.notify_one();
    }

    fn write_text(&mut self) {
        let Text {
            text, reasoning, ..
        } = std::mem::take(&mut self.text);
        if !text.is_empty() {
            self.log.append(LogEvent::Stream { text, reasoning });
            self.logged.notify_one();
        }
    }

    fn read_output(&mut self, line: &[u8]) {
        if let Some(since) = &mut self.alone_since {
            *since = Instant::now();
        }
        let step = self.driver.read(line);
        self.carry_out(step);
    }

    fn carry_out(&mut self, step: Step) {
        for event in step.events {
            match event {
                LogEvent::Stream { text, reasoning } => {
                    if reasoning != self.text.reasoning {
                        self.write_text();
                        self.text.reasoning = reasoning;
                    }
                    self.text.text += &text;
                    let due = Instant::now() + TEXT_INTERVAL;
                    self.text.due.get_or_insert(due);
                }
                event => self.record(event),
            }
        }
        if let Cli::Running { input, .. } = &self.cli {
            for line in step.lines {
                // It fails when the CLI has closed its stdin; its end says the rest.
                let _ = input.send(line);
            }
        }
    }

    fn check_on_cli(&mut self) -> Next {
        // Its output may not end with it, when a tool it left holds the pipe.
        let exited = match &mut self.cli {
            Cli::Running { cli, .. } => matches!(cli.try_wait(), Ok(Some(_))),
            _ => false,
        };
        let alone = self
            .alone_since
            .is_some_and(|since| since.elapsed() >= ALONE_LIMIT);
        if exited || alone {
            self.close()
        } else {
            Next::Continue
        }
    }

    fn take(&mut self, command: WorkerCommand) -> Next {
        if !self.taken.insert(command.id.clone()) {
            return Next::Continue;
        }
        self.record(LogEvent::CommandTaken {
            id: command.id.clone(),
            seq: command.seq,
        });
        match command.kind {
            CommandKind::Start => self.start(),
            CommandKind::Close => self.close(),
            kind => {
                let step = self.driver.command(&command.id, &kind);
                self.carry_out(step);
                Next::Continue
            }
        }
    }

    fn start(&mut self) -> Next {
        match self.try_start() {
            Ok(running) => {
                self.cli = running;
                Next::Continue
            }
            Err(error) => self.leave_without_cli(format!("the CLI didn't start: {error}")),
        }
    }

    fn leave_without_cli(&mut self, error: String) -> Next {
        self.record(LogEvent::HarnessExited {
            code: None,
            signal: None,
            killed: 0,
            error: Some(error),
        });
        Next::Leave
    }

    fn try_start(&mut self) -> Result<Cli, EngineError> {
        let env = std::mem::take(&mut self.launch.env);
        let (program, args) = self.driver.plan(&self.launch);
        let (cli, stdio) = start_cli(AttemptSpec {
            attempt_id: self.launch.attempt_id.clone(),
            record_path: self.launch.record_path.clone(),
            program,
            args: args.into_iter().map(Into::into).collect(),
            cwd: Some(self.launch.cwd.clone()),
            env: env.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            mode: LaunchMode::Contained,
            stdin_piped: true,
            stdout_piped: true,
            stderr_piped: false,
        })?;
        let stdin = stdio.stdin.expect("it is piped");
        let stdout = stdio.stdout.expect("it is piped");
        let mut writer = stdin.try_clone()?;
        let (input, lines) = blocking::channel::<String>();
        thread::spawn(move || {
            for line in lines {
                if writer.write_all(line.as_bytes()).is_err() {
                    return;
                }
            }
        });
        let sender = self.sender.clone();
        thread::spawn(move || read_output(stdout, &sender));
        Ok(Cli::Running { cli, input, stdin })
    }

    /// The engine waits for the CLI on a thread of its own, since its output must be read meanwhile.
    fn close(&mut self) -> Next {
        match std::mem::replace(&mut self.cli, Cli::Ending) {
            Cli::NotStarted => self.leave_without_cli("closed before its CLI started".to_owned()),
            Cli::Ending => Next::Continue,
            Cli::Running {
                mut cli,
                input,
                stdin,
            } => {
                drop(input);
                let sender = self.sender.clone();
                thread::spawn(move || {
                    let outcome = cli.end(Some(stdin), DEFAULT_GRACE);
                    let _ = sender.blocking_send(Event::Ended(outcome));
                });
                Next::Continue
            }
        }
    }
}

fn read_output(stdout: File, sender: &mpsc::Sender<Event>) {
    let mut stdout = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        if !matches!(stdout.read_until(b'\n', &mut line), Ok(1..)) {
            break;
        }
        if sender.blocking_send(Event::Output(line)).is_err() {
            return;
        }
    }
    let _ = sender.blocking_send(Event::OutputEnded);
}

/// Speaks one harness's protocol, without I/O: commands and the CLI's lines go in, lines for the CLI
/// and events for the log come out. The engine's Claude and Codex adapters each become a variant.
pub enum Driver {
    Fake,
}

#[derive(Default)]
struct Step {
    lines: Vec<String>,
    events: Vec<LogEvent>,
}

impl Driver {
    pub fn for_harness(harness: &str, has_program: bool) -> io::Result<Self> {
        let problem = match harness {
            "fake" if has_program => return Ok(Self::Fake),
            "fake" => "the fake harness needs --program".to_owned(),
            other => format!("this build can't run {other} yet"),
        };
        Err(io::Error::new(io::ErrorKind::Unsupported, problem))
    }

    fn plan(&self, launch: &WorkerLaunch) -> (PathBuf, Vec<String>) {
        match self {
            Self::Fake => {
                let mut args = launch.args.clone();
                if let Some(native_id) = &launch.resume {
                    args.extend(["--resume".to_owned(), native_id.clone()]);
                }
                (launch.program.clone().unwrap_or_default(), args)
            }
        }
    }

    fn command(&mut self, id: &str, command: &CommandKind) -> Step {
        match self {
            // The fake CLI takes the worker's own commands and decides itself when each is due.
            Self::Fake => {
                let line = serde_json::json!({"id": id, "command": command});
                Step {
                    lines: vec![format!("{line}\n")],
                    ..Step::default()
                }
            }
        }
    }

    fn read(&mut self, line: &[u8]) -> Step {
        match self {
            // It speaks in log events, but must not say what only a worker can know.
            Self::Fake => {
                let event = serde_json::from_slice(line).ok().filter(|event| {
                    !matches!(
                        event,
                        LogEvent::WorkerStarted { .. }
                            | LogEvent::CommandTaken { .. }
                            | LogEvent::HarnessExited { .. }
                            | LogEvent::Unknown
                    )
                });
                Step {
                    events: event.into_iter().collect(),
                    ..Step::default()
                }
            }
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
    // All workers lose a daemon at once. Spread over two seconds, one starts the next for all.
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
                if let Err(error) = home.start_daemon(&image).await {
                    eprintln!("can't start a daemon: {error}");
                }
                next_start = Instant::now() + Duration::from_secs(5) + wait;
            }
            Err(_) => {}
        }
        sleep(Duration::from_millis(250)).await;
    }
}
