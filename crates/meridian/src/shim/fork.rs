//! A fork that its CLI makes only when it is run in another way (`HarnessCapabilities::forks_apart`). That run calls no
//! model and is over before the CLI itself is started on what it made.

use super::{Complaint, planned_environment, read_lines, request, session_mode};
use crate::wire::ShimLaunch;
use meridian_engine::adapter::{
    AdapterStep, CliAdapter, Connection, LaunchPlan, Readiness, adapter, plan_launch,
};
use meridian_engine::events::HarnessEvent;
use meridian_engine::{AttemptSpec, CliStdio, DEFAULT_GRACE, LaunchMode, RunningCli, start_cli};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

/// How often it looks at the clock and whether it is to stop.
const LOOK: Duration = Duration::from_millis(250);
/// How long what it wrote to stderr may take to arrive once it is gone.
const LAST_WORDS: Duration = Duration::from_secs(1);

/// The attempt and record of that run, beside those of its thread's process.
pub fn fork_attempt(attempt_id: &str, record_path: &Path) -> (String, PathBuf) {
    let id = format!("{attempt_id}-fork");
    (id, record_path.with_extension("fork.pid"))
}

/// One that is being made, on a thread of its own.
pub struct Forking {
    stop: Arc<AtomicBool>,
}

impl Forking {
    /// `tell` is called once, when that run is over and gone.
    pub fn start(
        launch: &ShimLaunch,
        tell: impl FnOnce(Result<String, String>) + Send + 'static,
    ) -> io::Result<Self> {
        let request = request(launch, session_mode(launch))?;
        let plan = plan_launch(&request).map_err(io::Error::other)?;
        let (run, input, lines) = start(launch, plan)?;
        let stop = Arc::new(AtomicBool::new(false));
        let maker = Maker {
            adapter: adapter(&request),
            input,
            lines,
            stop: stop.clone(),
        };
        thread::spawn(move || tell(run.end_after(maker)));
        Ok(Self { stop })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Run {
    cli: RunningCli,
    stdin: File,
    complaints: Receiver<Vec<u8>>,
}

fn start(
    launch: &ShimLaunch,
    plan: LaunchPlan,
) -> io::Result<(Run, Sender<String>, Receiver<Option<String>>)> {
    let (attempt_id, record_path) = fork_attempt(&launch.attempt_id, &launch.record_path);
    let env = planned_environment(&plan, launch.env.clone());
    let (cli, stdio) = start_cli(AttemptSpec {
        attempt_id,
        record_path,
        program: plan.program,
        args: plan.args,
        cwd: Some(launch.cwd.clone()),
        env,
        mode: LaunchMode::Contained,
        stdin_piped: true,
        stdout_piped: true,
        stderr_piped: true,
    })
    .map_err(io::Error::other)?;
    let CliStdio {
        stdin,
        stdout,
        stderr,
    } = stdio;
    let stdin = stdin.expect("it is piped");
    let (sender, lines) = channel();
    let emit = move |line| {
        let _ = sender.send(line);
    };
    let stdout = stdout.expect("it is piped");
    let input = Connection::Stdio.start(String::new(), &stdin, stdout, emit)?;
    let stderr = stderr.expect("it is piped");
    let (sender, complaints) = channel();
    thread::spawn(move || read_lines(stderr, |line| sender.send(line).is_ok()));
    let run = Run {
        cli,
        stdin,
        complaints,
    };
    Ok((run, input, lines))
}

impl Run {
    /// Nothing may open the fork while this process could still write to it.
    fn end_after(mut self, maker: Maker) -> Result<String, String> {
        let made = maker.make();
        let ended = self.cli.end(Some(self.stdin), DEFAULT_GRACE);
        let ended = ended.map_err(|error| error.to_string())?;
        if let Some(native_id) = made? {
            return Ok(native_id);
        }
        let mut complaint = Complaint::default();
        while let Ok(line) = self.complaints.recv_timeout(LAST_WORDS) {
            complaint.add(line);
        }
        let code = ended
            .code
            .map_or(String::new(), |code| format!(" with code {code}"));
        let what = format!("the CLI ended{code} before it had made one");
        Err(complaint.with(what.clone()).unwrap_or(what))
    }
}

struct Maker {
    adapter: Box<dyn CliAdapter>,
    input: Sender<String>,
    lines: Receiver<Option<String>>,
    stop: Arc<AtomicBool>,
}

impl Maker {
    /// The new session's ID, or `None` where the CLI ended without one.
    fn make(mut self) -> Result<Option<String>, String> {
        let begun = Instant::now();
        // Which has it open the conversation, though none is ever sent.
        let mut step = self.adapter.on_message_waiting("");
        loop {
            if let Some(native_id) = self.carry_out(step)? {
                return Ok(Some(native_id));
            }
            // After each line too: its time runs out however much it prints.
            let tick = self.adapter.on_tick(begun.elapsed().as_millis() as u64);
            self.carry_out(tick)?;
            if self.stop.load(Ordering::Relaxed) {
                return Err("it was stopped".to_owned());
            }
            step = match self.lines.recv_timeout(LOOK) {
                Ok(Some(line)) => self.adapter.on_stdout_line(&line),
                Err(RecvTimeoutError::Timeout) => AdapterStep::default(),
                Ok(None) | Err(RecvTimeoutError::Disconnected) => return Ok(None),
            };
        }
    }

    /// The new session's ID, once it is there.
    fn carry_out(&self, step: AdapterStep) -> Result<Option<String>, String> {
        for line in step.lines_to_write {
            let _ = self.input.send(line);
        }
        if let Readiness::Never(why) = self.adapter.readiness() {
            return Err(why);
        }
        Ok(step.events.into_iter().find_map(|event| match event {
            HarnessEvent::NativeBound { native_id } => Some(native_id),
            _ => None,
        }))
    }
}
