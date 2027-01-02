//! A Meridian home for one test, and commands run in it as a person at a shell runs them.

#[path = "process.rs"]
mod process;
#[path = "temp.rs"]
mod temp;

#[allow(unused_imports, reason = "not every test asks")]
pub use process::alive;
pub use temp::TestDir;
use temp::cleanup_failed;

use meridian::config::load::resolve_project_identity;
use meridian::limits::{Claim, Origin};
use meridian::transport;
use meridian::wire::{
    ClientHello, ClientRequest, ClientResponse, LogEvent, LogLine, Opening, ThreadState,
};
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// Only what hangs takes so long. On a loaded machine every process that writes a file can stand still for many seconds.
pub const LIMIT: Duration = Duration::from_secs(120);

/// A home of its own. At the end nothing of it still runs, even after a failure.
pub struct Home {
    pub root: TestDir,
    /// Where commands run.
    pub work: TestDir,
    pub program: PathBuf,
}

/// A program of these tests under another name. Not as a copy where a link does: a process that another test starts meanwhile holds
/// the copy open for writing for a moment, and nothing can run it then.
#[allow(dead_code, reason = "not every test needs one")]
pub fn put_program(program: &Path, at: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(program, at).unwrap();
    // It is large, and may be on another disk.
    #[cfg(windows)]
    if std::fs::hard_link(program, at).is_err() {
        std::fs::copy(program, at).unwrap();
    }
}

impl Home {
    pub fn new() -> Self {
        let root = TestDir::new("mn-home-");
        let work = TestDir::new("mn-work-");
        // A repository, so that it is a project.
        let git = work.path().join(".git");
        for name in ["objects", "refs"] {
            std::fs::create_dir_all(git.join(name)).unwrap();
        }
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let program = env!("CARGO_BIN_EXE_meridian-next").into();
        Self {
            root,
            work,
            program,
        }
    }

    /// As a person at a shell runs it, though an agent may run these tests.
    pub fn command(&self, args: &[&str]) -> Command {
        self.command_of(&self.program, args)
    }

    pub fn command_of(&self, program: impl AsRef<OsStr>, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        for (name, _) in std::env::vars_os() {
            let text = name.to_string_lossy();
            if text.contains("MERIDIAN_") || text.ends_with("_SESSION_ID") {
                command.env_remove(name);
            }
        }
        // Where `fake_agent` is found, as a harness's own program is.
        let programs = Path::new(env!("CARGO_BIN_EXE_fake_agent"))
            .parent()
            .unwrap();
        // A start by a plain name must not reach a real CLI, with the accounts of whoever runs these tests.
        let is_live = env!("CARGO_CRATE_NAME").starts_with("live_");
        let has_real_one = |directory: &PathBuf| {
            let mut names = ["claude", "codex", "opencode", "agy", "pi"].iter();
            let suffix = std::env::consts::EXE_SUFFIX;
            names.any(|it| {
                directory.join(it).exists() || directory.join(format!("{it}{suffix}")).exists()
            })
        };
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = [self.mars(), programs.to_owned()]
            .into_iter()
            .chain(std::env::split_paths(&path).filter(|it| is_live || !has_real_one(it)));
        command
            .env("PATH", std::env::join_paths(path).unwrap())
            .args(args)
            .env("MERIDIAN_NEXT_HOME", self.root.path())
            .current_dir(self.work.path())
            .stdin(Stdio::null());
        command
    }

    /// A stand-in for Mars is found there, once [`Home::define_agent`] put it there.
    fn mars(&self) -> PathBuf {
        self.root.path().join("mars")
    }

    /// Every agent in the project with this root is told this, whatever its name.
    #[allow(dead_code, reason = "not every test needs one")]
    pub fn define_agent(&self, root: &Path, instructions: &str) {
        std::fs::write(root.join("agent.md"), instructions).unwrap();
        let program = Path::new(env!("CARGO_BIN_EXE_fake_agent"));
        let mars = self
            .mars()
            .join(format!("mars{}", std::env::consts::EXE_SUFFIX));
        if !mars.exists() {
            std::fs::create_dir(self.mars()).unwrap();
            put_program(program, &mars);
        }
    }

    /// As a session that Python Meridian holds to its workspace runs it, with variables of its own.
    #[allow(dead_code, reason = "not every test needs one")]
    #[track_caller]
    pub fn as_limited(&self, args: &[&str], own: &[(&str, &OsStr)]) -> String {
        let namespace = std::fs::read_link("/proc/self/ns/pid").ok();
        let boundary = serde_json::json!({
            "pid_namespace": namespace, "primary": false, "sandbox": "workspace-write", "spawn": true,
        });
        let mut command = self.command(args);
        command
            .env("_MERIDIAN_CALLER_BOUNDARY", boundary.to_string())
            .env("MERIDIAN_SPAWN_ID", "p99")
            .env("MERIDIAN_PROJECT_DIR", self.work.path())
            .envs(own.iter().copied())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = output_of(command.spawn().unwrap());
        text(&output.stdout) + &text(&output.stderr)
    }

    #[track_caller]
    pub fn output(&self, args: &[&str]) -> Output {
        self.output_in(self.work.path(), args)
    }

    #[track_caller]
    pub fn output_in(&self, directory: &Path, args: &[&str]) -> Output {
        // In a closure the panic would name this line.
        match self.output_within(directory, args) {
            Ok(output) => output,
            Err(error) => panic!("{args:?}: {error}"),
        }
    }

    fn output_within(&self, directory: &Path, args: &[&str]) -> io::Result<Output> {
        let mut command = self.command(args);
        command.current_dir(directory);
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        within_limit(command.spawn()?)
    }

    #[track_caller]
    pub fn run(&self, args: &[&str]) -> String {
        self.run_in(self.work.path(), args)
    }

    /// `run` from another directory than `work`.
    #[track_caller]
    pub fn run_in(&self, directory: &Path, args: &[&str]) -> String {
        let output = self.output_in(directory, args);
        let (answer, problem) = (text(&output.stdout), text(&output.stderr));
        assert!(output.status.success(), "{args:?}: {problem}{answer}");
        answer
    }

    #[allow(dead_code, reason = "not every test is refused something")]
    #[track_caller]
    pub fn refusal(&self, args: &[&str]) -> String {
        let output = self.output(args);
        let answer = text(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {answer}");
        text(&output.stderr)
    }

    #[track_caller]
    pub fn show(&self, handle: &str) -> ThreadState {
        serde_json::from_str(&self.run(&["spawn", "show", handle, "--json"])).unwrap()
    }

    pub fn wait_until(&self, handle: &str, check: impl Fn(&ThreadState) -> bool) -> ThreadState {
        let start = Instant::now();
        loop {
            let state = self.show(handle);
            if check(&state) {
                return state;
            }
            assert!(start.elapsed() < LIMIT, "timed out at {state:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn end(&self, handle: &str) -> ThreadState {
        self.wait_until(handle, |state| state.ended)
    }

    pub fn state(&self) -> PathBuf {
        self.root.path().join("state")
    }

    /// Of the directory where commands run.
    pub fn project(&self) -> PathBuf {
        let id = resolve_project_identity(self.work.path(), None).id;
        self.state().join("projects").join(id)
    }

    pub fn threads(&self) -> PathBuf {
        self.project().join("threads")
    }

    #[allow(dead_code, reason = "not every test reads one")]
    pub fn journal(&self, handle: &str) -> PathBuf {
        self.threads().join(handle).join("journal.jsonl")
    }

    #[allow(dead_code, reason = "not every test reads one")]
    pub fn log(&self, handle: &str) -> PathBuf {
        first_log(&self.threads().join(handle))
    }

    /// The directory of each, whichever project it is in.
    pub fn every_thread(&self) -> Vec<PathBuf> {
        let entries = |of: PathBuf| std::fs::read_dir(of).into_iter().flatten();
        let projects = entries(self.state().join("projects"));
        let threads = projects.flat_map(|it| entries(it.unwrap().path().join("threads")));
        threads.map(|it| it.unwrap().path()).collect()
    }

    #[allow(dead_code, reason = "not every test needs one")]
    pub fn shim(&self, handle: &str) -> u32 {
        shim_of(&self.log(handle))
    }

    pub fn ask(&self, claim: Claim, key: Option<&str>, request: ClientRequest) -> ClientResponse {
        let origin = Origin {
            claim,
            conversations: Vec::new(),
            tool_use_id: None,
            from_mcp: false,
        };
        self.ask_as(origin, key, request)
    }

    pub fn ask_as(
        &self,
        origin: Origin,
        key: Option<&str>,
        request: ClientRequest,
    ) -> ClientResponse {
        self.ask_of(None, origin, key, request)
    }

    pub fn ask_of(
        &self,
        machine: Option<&str>,
        origin: Origin,
        key: Option<&str>,
        request: ClientRequest,
    ) -> ClientResponse {
        in_runtime(async {
            let home = transport::Home::open(self.root.path()).unwrap();
            let mut daemon = home.connect().await.unwrap();
            let hello = ClientHello {
                build: "test".to_owned(),
                machine: machine.map(str::to_owned),
                origin,
                key: key.map(str::to_owned),
                asks_person: false,
                directory: None,
                request,
            };
            let opening = Opening::Client(Box::new(hello));
            daemon.send(&opening).await.unwrap();
            let answer = tokio::time::timeout(LIMIT, daemon.receive()).await;
            answer.expect("the daemon answers").unwrap().unwrap()
        })
    }

    /// Their owner's answer to the variables of this directory's project. Without a terminal, which `terminal.rs` is for.
    #[allow(dead_code, reason = "not every test needs one")]
    #[track_caller]
    pub fn confirm(&self, directory: &Path, counts: bool) {
        let project_root = Some(directory.to_owned());
        let review = ClientRequest::ConfigReview { project_root };
        let ClientResponse::ConfigReview(Some(it)) = self.ask(Claim::Owner, None, review) else {
            panic!("there is nothing to look at");
        };
        let confirm = ClientRequest::ConfigConfirm {
            place: it.place,
            seen: it.seen,
            counts,
        };
        let answer = self.ask(Claim::Owner, None, confirm);
        assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
    }

    pub fn daemon(&self) -> u32 {
        match self.ask(Claim::Owner, None, ClientRequest::Ping) {
            ClientResponse::Pong { pid, .. } => pid,
            other => panic!("{other:?}"),
        }
    }

    /// Returns once it has closed its files, which Windows' `taskkill` doesn't wait for.
    pub fn kill_daemon(&self) {
        self.kill_daemon_with(&[]);
    }

    /// These shims go with it, before one can start another daemon.
    pub fn kill_daemon_with(&self, shims: &[u32]) {
        let daemon = self.daemon();
        kill_all(&[&[daemon], shims].concat());
        wait_until_dead(daemon).unwrap();
    }

    fn cleanup_command(&self, args: &[&str]) -> io::Result<Vec<u8>> {
        let output = self
            .output_within(self.work.path(), args)
            .map_err(|error| io::Error::other(format!("{args:?}: {error}")))?;
        if !output.status.success() {
            let why = text(&output.stdout) + &text(&output.stderr);
            return Err(io::Error::other(format!(
                "{args:?}: {}: {why}",
                output.status
            )));
        }
        Ok(output.stdout)
    }

    fn cleanup_thread(&self, handle: &str) -> io::Result<()> {
        let state = || -> io::Result<ThreadState> {
            let json = self.cleanup_command(&["spawn", "show", handle, "--json"])?;
            Ok(serde_json::from_slice(&json)?)
        };
        let first = state()?;
        if first.ended {
            return Ok(());
        }
        if first.runs_on.is_some() {
            // The home of the other machine waits for its own processes.
            self.cleanup_command(&["spawn", "cancel", handle, "--give-up"])?;
            return Ok(());
        }
        if !handle.starts_with('c') {
            self.cleanup_command(&["spawn", "cancel", handle])?;
        }
        // A chat ends when its TUI goes away. For a spawn the cancellation command waits on the
        // assignment, which can be over before the shim and CLI leave.
        let start = Instant::now();
        while !state()?.ended {
            if start.elapsed() >= LIMIT {
                return Err(io::Error::other(format!(
                    "{handle} still runs after {LIMIT:?}"
                )));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn running_daemon(&self) -> Option<u32> {
        let root = self.root.path();
        let ask = || {
            in_runtime(async {
                let home = transport::Home::find(root).ok()?;
                let mut daemon = home.connect().await.ok()?;
                let ping = Opening::client(Origin::owner(), None, ClientRequest::Ping);
                daemon.send(&ping).await.ok()?;
                match tokio::time::timeout(LIMIT, daemon.receive())
                    .await
                    .ok()?
                    .ok()??
                {
                    ClientResponse::Pong { pid, .. } => Some(pid),
                    _ => None,
                }
            })
        };
        // Some tests drop Home inside a Tokio runtime of their own.
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| scope.spawn(ask).join().ok().flatten())
        } else {
            ask()
        }
    }

    fn stop_daemon(&self) -> io::Result<()> {
        let daemon = self.running_daemon();
        self.cleanup_command(&["daemon", "stop"])?;
        if let Some(pid) = daemon {
            wait_until_dead(pid)?;
        }
        Ok(())
    }
}

fn wait_until_dead(pid: u32) -> io::Result<()> {
    let start = Instant::now();
    while process::alive(pid) {
        if start.elapsed() >= LIMIT {
            return Err(io::Error::other(format!("the daemon {pid} won't end")));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

/// A person who watches a thread in a terminal and could answer it, across daemons, until this is dropped.
pub struct Attending {
    leave: Option<tokio::sync::oneshot::Sender<()>>,
    watches: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Attending {
    fn drop(&mut self) {
        drop(self.leave.take());
        let _ = self.watches.take().unwrap().join();
    }
}

#[allow(dead_code, reason = "not every test needs one")]
impl Home {
    /// Returns once the daemon counts them. A `fake_agent --permission` of this home asks only from then on.
    #[track_caller]
    pub fn attend(&self, handle: &str) -> Attending {
        self.attend_on(handle, self)
    }

    /// To a spawn that the other machine runs.
    #[track_caller]
    pub fn attend_on(&self, handle: &str, other: &Self) -> Attending {
        let (root, handle) = (self.root.path().to_owned(), handle.to_owned());
        let (leave, mut left) = tokio::sync::oneshot::channel();
        let (say, counted) = channel();
        let watches = std::thread::spawn(move || {
            in_runtime(async {
                loop {
                    tokio::select! {
                        _ = &mut left => return,
                        _ = watch(&root, &handle, &say) => {}
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            });
        });
        let attending = Attending {
            leave: Some(leave),
            watches: Some(watches),
        };
        counted.recv_timeout(LIMIT).expect("the thread is there");
        std::fs::write(other.root.path().join("attended"), "").unwrap();
        attending
    }
}

/// Until the daemon breaks off.
async fn watch(root: &Path, handle: &str, counted: &Sender<()>) -> io::Result<()> {
    let mut daemon = transport::Home::open(root)?.connect().await?;
    let hello = ClientHello {
        build: "test".to_owned(),
        machine: None,
        origin: Origin {
            claim: Claim::Owner,
            conversations: Vec::new(),
            tool_use_id: None,
            from_mcp: false,
        },
        key: None,
        asks_person: false,
        directory: None,
        request: ClientRequest::Attach {
            handle: handle.to_owned(),
            after: None,
            can_answer: true,
        },
    };
    daemon.send(&Opening::Client(Box::new(hello))).await?;
    while let Some(answer) = daemon.receive::<ClientResponse>().await? {
        if matches!(answer, ClientResponse::Thread(_)) {
            let _ = counted.send(());
        }
    }
    Ok(())
}

impl Drop for Home {
    fn drop(&mut self) {
        // A living shim, even one only just starting, would start the daemon again.
        let mut failures = Vec::new();
        for thread in self.every_thread() {
            if let Err(error) = self.cleanup_thread(&handle_in(&thread)) {
                failures.push(error.to_string());
            }
        }
        if let Err(error) = self.stop_daemon() {
            failures.push(error.to_string());
        }
        if !failures.is_empty() {
            cleanup_failed(format_args!(
                "{}: {}",
                self.root.path().display(),
                failures.join("; ")
            ));
        }
    }
}

/// What it said, once it has ended. One that hangs fails its test, at the caller's line.
#[allow(dead_code, reason = "not every test needs one")]
#[track_caller]
pub fn output_of(child: Child) -> Output {
    match within_limit(child) {
        Ok(output) => output,
        Err(error) => panic!("{error}"),
    }
}

/// What a command says, once it has ended. In the place of `Command::output`, which waits for ever.
#[allow(dead_code, reason = "not every test needs one")]
#[track_caller]
pub fn said_by(command: &mut Command) -> Output {
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    match within_limit(child.unwrap()) {
        Ok(output) => output,
        Err(error) => panic!("{:?}: {error}", command.get_args()),
    }
}

/// How it ended. In the place of `Child::wait`, which waits for ever. `after` is what should have ended it.
#[allow(dead_code, reason = "not every test needs one")]
#[track_caller]
pub fn end_of(child: &mut Child, after: &str) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > LIMIT {
            let pid = child.id();
            let _ = child.kill();
            panic!("the process {pid} still runs {LIMIT:?} after {after}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The lines that a program says, each of which has to come in time.
pub struct Lines(Receiver<io::Result<String>>);

#[allow(dead_code, reason = "not every test reads some")]
impl Lines {
    pub fn of(program: impl Read + Send + 'static) -> Self {
        let (say, lines) = channel();
        std::thread::spawn(move || {
            let mut lines = BufReader::new(program).lines();
            while lines.next().is_some_and(|it| say.send(it).is_ok()) {}
        });
        Self(lines)
    }

    /// `None` at the end of all. `after` is what the line should answer.
    #[track_caller]
    pub fn next(&self, after: &str) -> Option<String> {
        match self.0.recv_timeout(LIMIT) {
            Ok(line) => Some(line.unwrap()),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => panic!("no line within {LIMIT:?} after {after}"),
        }
    }
}

/// Or what it had said when it was killed for taking longer than anything may, unless something else holds its pipes.
fn within_limit(child: Child) -> io::Result<Output> {
    let pid = child.id();
    let (say, ended) = channel();
    std::thread::spawn(move || say.send(child.wait_with_output()));
    if let Ok(output) = ended.recv_timeout(LIMIT) {
        return output;
    }
    // It is gone when something that it started has kept its pipes open.
    try_kill(&[pid]);
    let said = ended.recv_timeout(Duration::from_secs(5));
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("process {pid} hangs: {said:?}"),
    ))
}

/// Of a thread's directory.
pub fn handle_in(thread: &Path) -> String {
    thread.file_name().unwrap().to_str().unwrap().to_owned()
}

/// The log of a thread's first process.
pub fn first_log(thread: &Path) -> PathBuf {
    thread.join("procs").join("1.log")
}

/// Whose log this is.
#[allow(dead_code, reason = "not every test needs one")]
pub fn shim_of(log: &Path) -> u32 {
    let log = std::fs::read_to_string(log).unwrap();
    let first: LogLine = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    match first.event {
        LogEvent::ShimStarted { pid, .. } => pid,
        event => panic!("the log begins with {event:?}"),
    }
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

/// A daemon that never answers fails the test here. Without a limit, CI stops the whole job, which doesn't say where it waited.
#[track_caller]
pub fn in_runtime<T>(what: impl Future<Output = T>) -> T {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    let limit = Duration::from_secs(300);
    let done = runtime.block_on(async { tokio::time::timeout(limit, what).await });
    // To drop it would wait for what still blocks.
    runtime.shutdown_background();
    done.expect("nothing came within 5 minutes")
}

#[allow(dead_code, reason = "not every test needs it")]
pub fn kill(pid: u32) {
    kill_all(&[pid]);
}

/// With one command: a shim that is left without its daemon for a moment starts another.
pub fn kill_all(pids: &[u32]) {
    assert!(try_kill(pids), "one of {pids:?} is gone already");
}

fn try_kill(pids: &[u32]) -> bool {
    let mut command = Command::new(if cfg!(windows) { "taskkill" } else { "kill" });
    command.arg(if cfg!(windows) { "/F" } else { "-9" });
    for pid in pids {
        if cfg!(windows) {
            command.arg("/PID");
        }
        command.arg(pid.to_string());
    }
    command.output().is_ok_and(|it| it.status.success())
}
