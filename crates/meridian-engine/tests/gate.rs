//! The gate for starting and cleaning up one CLI, with a fake CLI: pause at each boundary, kill the
//! program, kill cleanup too, retry at once, then let the old child go. What counts is that no
//! forbidden CLI code runs at all, not how many replies come out.
//!
//! `[GATE <system>]` lines say what happened; run with `--nocapture` to see them.

#[path = "support/limit.rs"]
mod limit;

use limit::in_time;
use meridian_engine::{
    AttemptFile, AttemptSpec, BlockReason, CleanupOutcome, CliStdio, EngineError, LaunchMode,
    Leftover, RunningCli, cleanup_attempt, read_attempt, resolve_executable, start_cli,
    wait_for_exit,
};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

const FAKE_CLI: &str = env!("CARGO_BIN_EXE_fake_cli");
const LONG: Duration = Duration::from_secs(10);
const SHORT: Duration = Duration::from_millis(300);
const PAUSE_BEFORE: &str = "MERIDIAN_ENGINE_PAUSE_BEFORE_PUBLISH";
const PAUSE_AFTER: &str = "MERIDIAN_ENGINE_PAUSE_AFTER_PUBLISH";

macro_rules! report {
    ($($text:tt)*) => {
        println!("[GATE {}] {}", std::env::consts::OS, format!($($text)*))
    };
}

fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(start.elapsed() < LONG, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    // SAFETY: a handle that was opened is used and closed here only.
    unsafe {
        let process = OpenProcess(SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        running
    }
}

fn wait_gone(pid: u32) {
    wait_for(&format!("process {pid} to go"), || {
        (!alive(pid)).then_some(())
    });
}

/// Whether a child can be held still by a signal, as a system that is slow to run it would.
const CAN_FREEZE: bool = cfg!(unix);

#[cfg(unix)]
fn freeze(pid: u32, frozen: bool) {
    let signal = if frozen { libc::SIGSTOP } else { libc::SIGCONT };
    // SAFETY: the signal goes to a child of the gate's own shims.
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}

#[cfg(windows)]
fn freeze(_: u32, _: bool) {}

fn lock_is_free(path: &Path) -> bool {
    File::open(path).expect("the lock").try_lock().is_ok()
}

/// The numbers after `word` in the next line, which must start with it.
fn numbers(reader: &mut impl BufRead, word: &str) -> Vec<u32> {
    let mut line = String::new();
    in_time(word, || reader.read_line(&mut line)).expect("read a line");
    let mut words = line.split_whitespace();
    assert_eq!(words.next(), Some(word), "in {line:?}");
    words.map(|it| it.parse().expect("a number")).collect()
}

/// One conversation and everything its CLIs leave behind. Dropping it lets go every process that is
/// paused or waits for its end.
struct Scene(tempfile::TempDir);

impl Drop for Scene {
    fn drop(&mut self) {
        for pause in ["pause", "pause2"] {
            let _ = fs::remove_file(self.path(pause));
        }
        self.release_tools();
    }
}

impl Scene {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("a directory"))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn record(&self, attempt: &str) -> PathBuf {
        self.path(&format!("{attempt}.json"))
    }

    /// Never used by another scene, whose leftovers would otherwise be taken for this one's.
    fn id(&self, attempt: &str) -> String {
        let scene = self.0.path().file_name().unwrap().to_str().unwrap();
        format!("{attempt}{scene}")
    }

    fn release_tools(&self) {
        let _ = File::create(self.path("exit"));
    }

    fn lines(&self, name: &str) -> Vec<String> {
        let text = fs::read_to_string(self.path(name)).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    fn cli_env(&self) -> Vec<(OsString, OsString)> {
        let mut env: Vec<_> = ["PATH", "SystemRoot"]
            .iter()
            .filter_map(|name| Some((name.into(), std::env::var_os(name)?)))
            .collect();
        for (name, file) in [
            ("FAKE_CLI_STARTED_LOG", "started"),
            ("FAKE_CLI_ACTIVE_FILE", "active"),
            ("FAKE_CLI_CONCURRENT_FILE", "concurrent"),
        ] {
            env.push((name.into(), self.path(file).into()));
        }
        env
    }

    fn cli_args(&self, mode: &[&str]) -> Vec<OsString> {
        let mut args = vec![mode[0].into(), self.path("exit").into()];
        args.extend(mode[1..].iter().map(OsString::from));
        args
    }

    fn start(&self, attempt: &str, mode: &[&str]) -> Result<Cli, EngineError> {
        self.start_as(LaunchMode::Contained, attempt, mode)
    }

    fn start_as(
        &self,
        launch: LaunchMode,
        attempt: &str,
        mode: &[&str],
    ) -> Result<Cli, EngineError> {
        self.start_in(self.0.path().canonicalize().unwrap(), launch, attempt, mode)
    }

    fn start_in(
        &self,
        cwd: PathBuf,
        launch: LaunchMode,
        attempt: &str,
        mode: &[&str],
    ) -> Result<Cli, EngineError> {
        let (cli, mut stdio) = start_cli(AttemptSpec {
            attempt_id: self.id(attempt),
            record_path: self.record(attempt),
            program: FAKE_CLI.into(),
            args: self.cli_args(mode),
            cwd: Some(cwd),
            env: self.cli_env(),
            mode: launch,
            mount_points: Default::default(),
            own_files: None,
            stdin_piped: true,
            stdout_piped: true,
            stderr_piped: false,
        })?;
        let mut stdout = BufReader::new(stdio.stdout.take().expect("piped stdout"));
        let pids = numbers(&mut stdout, "READY");
        assert_eq!(pids[0], cli.record().pid);
        Ok(Cli {
            cli,
            stdio,
            stdout,
            pids,
        })
    }

    fn shim(&self, attempt: &str, launch: &str, mode: &[&str], pause: Option<&str>) -> Shim {
        let mut command = Command::new(FAKE_CLI);
        command
            .arg("run-shim")
            .arg(self.path("lock"))
            .arg(self.record(attempt))
            .args([&self.id(attempt), launch])
            .args(self.cli_args(mode));
        self.pass_on_cli_env(&mut command);
        if let Some(pause) = pause {
            File::create(self.path("pause")).expect("the pause file");
            command.env(pause, self.path("pause"));
        }
        let mut shim = Shim::spawn(&mut command);
        numbers(&mut shim.stdout, "LOCKED");
        shim
    }

    /// Not under the names themselves, or the shim would take itself for a CLI.
    fn pass_on_cli_env(&self, command: &mut Command) {
        for (name, value) in self.cli_env() {
            if name.to_str().is_some_and(|it| it.starts_with("FAKE_CLI_")) {
                let mut passed_on = OsString::from("CLI_");
                passed_on.push(name);
                command.env(passed_on, value);
            }
        }
    }

    /// The process whose launch is held by this pause file.
    fn paused(&self, pause: &str) -> u32 {
        let reached = self.path(&format!("{pause}.reached"));
        let pid = wait_for("the launch to pause", || {
            let text = fs::read_to_string(&reached).ok()?;
            text.strip_suffix('\n')?.parse().ok()
        });
        assert!(alive(pid));
        pid
    }

    /// Start a CLI held still at `pause`, then kill its shim. Returns the held process, which is
    /// frozen if it was to be and otherwise finds out by itself.
    fn paused_with_dead_shim(&self, attempt: &str, launch: &str, pause: &str, frozen: bool) -> u32 {
        let mut shim = self.shim(attempt, launch, &["ignore-stdin"], Some(pause));
        let pid = self.paused("pause");
        assert!(!lock_is_free(&self.path("lock")));
        if frozen {
            // By now it waits for its shim's word.
            std::thread::sleep(SHORT);
            freeze(pid, true);
        }
        shim.kill();
        if frozen {
            assert!(
                lock_is_free(&self.path("lock")),
                "a held child holds its dead shim's lock"
            );
            assert!(alive(pid));
        }
        pid
    }

    fn cleanup(&self, attempt: &str, limit: Duration) -> CleanupOutcome {
        cleanup_attempt(&self.id(attempt), &self.record(attempt), limit).expect("cleanup")
    }

    /// Nothing of the old attempt may be in the way of the next one, or run beside it.
    fn conversation_opens(&self, attempt: &str) {
        let mut next = self.start(attempt, &["normal"]).expect("the next attempt");
        let outcome = next
            .cli
            .end(next.stdio.stdin.take(), LONG)
            .expect("end the next attempt");
        assert_eq!((outcome.code, outcome.signal), (Some(0), None));
        assert_eq!(self.lines("concurrent"), [""; 0]);
    }
}

struct Cli {
    cli: RunningCli,
    stdio: CliStdio,
    stdout: BufReader<File>,
    pids: Vec<u32>,
}

/// A program that starts a CLI or cleans up after one, for the gate to kill.
struct Shim {
    child: Child,
    stdout: BufReader<ChildStdout>,
}

impl Shim {
    fn spawn(command: &mut Command) -> Self {
        let command = command.stdin(Stdio::null()).stdout(Stdio::piped());
        let mut child = command.spawn().expect("start a shim");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Self { child, stdout }
    }

    fn kill(&mut self) {
        self.child.kill().expect("kill the shim");
        self.child.wait().expect("collect the shim");
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn clean(outcome: CleanupOutcome) -> (bool, usize, Vec<Leftover>, bool) {
    match outcome {
        CleanupOutcome::Clean {
            cli_was_alive,
            killed,
            leftovers,
            leftovers_may_be_incomplete,
        } => (
            cli_was_alive,
            killed,
            leftovers,
            leftovers_may_be_incomplete,
        ),
        other => panic!("not clean: {other:?}"),
    }
}

#[test]
fn gate_waiting_for_a_recorded_process_ends_with_it() {
    let scene = Scene::new();
    let mut run = scene
        .start_as(LaunchMode::NativeTui, "a", &["normal"])
        .unwrap();
    let record = run.cli.record().clone();
    // The number alone doesn't make it the recorded process.
    let mut reused = record.clone();
    reused.birth.pop();
    wait_for_exit(&reused).expect("not wait for another process");

    let (sender, ended) = std::sync::mpsc::channel();
    let watched = record.clone();
    let watch = std::thread::spawn(move || sender.send(wait_for_exit(&watched)));
    assert!(ended.recv_timeout(SHORT).is_err(), "it still runs");
    drop(run.stdio.stdin.take());
    let waited = ended.recv_timeout(LONG).expect("the exit goes unseen");
    waited.expect("wait for it");
    watch.join().unwrap().unwrap();
    // While nobody has collected it, and once somebody has.
    wait_for_exit(&record).expect("an exited one");
    let exit = in_time("the CLI's end", || run.cli.wait()).expect("collect it");
    assert_eq!((exit.code, exit.signal), (Some(0), None));
    wait_for_exit(&record).expect("one that is gone");
    report!("a wait for a recorded process ends with it, and never begins for another");
}

#[test]
fn gate_waiting_for_a_native_tui_outlasts_its_suspension() {
    let scene = Scene::new();
    let mut run = scene
        .start_as(LaunchMode::NativeTui, "a", &["normal"])
        .unwrap();
    let (pid, stdin) = (run.pids[0], run.stdio.stdin.take());
    freeze(pid, true);
    freeze(pid, false);
    std::thread::sleep(SHORT);
    assert_eq!(run.cli.try_wait().unwrap(), None, "it only paused");
    let resumed = std::thread::spawn(move || {
        std::thread::sleep(SHORT);
        freeze(pid, true);
        std::thread::sleep(SHORT);
        freeze(pid, false);
        std::thread::sleep(SHORT);
        let before = Instant::now();
        drop(stdin);
        before
    });
    let exit = in_time("the TUI's end", || run.cli.wait()).expect("wait for the TUI");
    let ended = Instant::now();
    assert!(ended >= resumed.join().unwrap(), "the wait ended early");
    assert_eq!((exit.code, exit.signal, exit.killed), (Some(0), None, 0));
    assert_eq!(run.cli.wait().unwrap(), exit, "asked again");
}

/// Each kind of launch, one of them by a program that has closed its stdin and stdout, with a child that runs on when its shim dies and with one that is held up.
fn held_launches() -> impl Iterator<Item = (&'static str, bool)> {
    let launches: &[_] = if cfg!(unix) {
        &["contained", "native-tui", "native-tui-without-streams"]
    } else {
        &["contained", "native-tui"]
    };
    let frozen = [false, true].into_iter().filter(|it| CAN_FREEZE || !it);
    frozen.flat_map(|frozen| launches.iter().map(move |launch| (*launch, frozen)))
}

#[test]
fn gate_shim_killed_before_publish_claim_wins() {
    for (launch, frozen) in held_launches() {
        let scene = Scene::new();
        let child = scene.paused_with_dead_shim("a1", launch, PAUSE_BEFORE, frozen);
        let first = scene.cleanup("a1", LONG);
        let second = scene.cleanup("a1", LONG);
        assert_eq!(first, CleanupOutcome::ClaimedNeverRan);
        assert_eq!(second, CleanupOutcome::ClaimedNeverRan);
        // An old child may still be held, and the conversation opens already.
        scene.conversation_opens("a2");
        if frozen {
            freeze(child, false);
        }
        wait_gone(child);
        let started = scene.lines("started");
        report!("{launch}, frozen={frozen}, killed before the record: claimed; ran {started:?}");
        assert!(started.iter().all(|line| line.starts_with("a2.")));
        // The claim stays: the attempt can't be started later either.
        let refused = scene.start("a1", &["normal"]).err();
        assert!(matches!(refused, Some(EngineError::AttemptClaimed)));
        assert_eq!(scene.lines("started"), started);
    }
}

#[test]
fn gate_shim_killed_after_publish_before_go() {
    for (launch, frozen) in held_launches() {
        // A native TUI is never killed, so a frozen one would only be waited for.
        if launch != "contained" && frozen {
            continue;
        }
        let scene = Scene::new();
        let child = scene.paused_with_dead_shim("a1", launch, PAUSE_AFTER, frozen);
        let record = read_attempt(&scene.record("a1")).unwrap();
        assert!(matches!(record, AttemptFile::Started(record) if record.pid == child));
        let (was_alive, killed, leftovers, _) = clean(scene.cleanup("a1", LONG));
        assert!(leftovers.is_empty());
        if frozen {
            assert_eq!((was_alive, killed), (true, 1));
        }
        wait_gone(child);
        let started = scene.lines("started");
        report!(
            "{launch}, frozen={frozen}, killed after the record: was alive={was_alive}, killed \
             {killed}; ran {started:?}"
        );
        assert!(started.is_empty());
        scene.conversation_opens("a2");
    }
}

/// A child that inherited the writing end of another launch's go pipe would keep that launch's child
/// waiting after their shim is dead.
#[test]
fn gate_two_launches_at_once_in_one_shim() {
    let start = |scene: &Scene| {
        let mut command = Command::new(FAKE_CLI);
        command
            .arg("run-two-launches")
            .args([scene.path("pause"), scene.path("pause2")])
            .args([scene.record("a1"), scene.record("b1")])
            .args([scene.id("a1"), scene.id("b1")])
            .args(scene.cli_args(&["ignore-stdin"]));
        scene.pass_on_cli_env(&mut command);
        Shim::spawn(&mut command)
    };

    // The first is held and claimed while the second runs.
    let scene = Scene::new();
    File::create(scene.path("pause")).unwrap();
    let mut shim = start(&scene);
    let claimed = scene.paused("pause");
    let running = numbers(&mut shim.stdout, "READY")[0];
    assert_eq!(scene.cleanup("a1", LONG), CleanupOutcome::ClaimedNeverRan);
    fs::remove_file(scene.path("pause")).unwrap();
    assert_eq!(numbers(&mut shim.stdout, "CLAIMED"), [0; 0]);
    wait_gone(claimed);
    assert!(alive(running));
    shim.kill();
    let _ = clean(scene.cleanup("b1", LONG));
    let started = scene.lines("started");
    report!("two at once, first claimed: ran {started:?}");
    assert_eq!(started, [format!("{} {running}", scene.id("b1"))]);

    // Both are held when their shim dies. Each goes although the other is still there.
    for frozen in [0, 1] {
        let scene = Scene::new();
        for pause in ["pause", "pause2"] {
            File::create(scene.path(pause)).unwrap();
        }
        let mut shim = start(&scene);
        let children = [scene.paused("pause"), scene.paused("pause2")];
        std::thread::sleep(SHORT);
        freeze(children[frozen], true);
        shim.kill();
        wait_gone(children[1 - frozen]);
        if CAN_FREEZE {
            assert!(alive(children[frozen]));
            freeze(children[frozen], false);
        }
        wait_gone(children[frozen]);
        assert_eq!(scene.lines("started"), [""; 0]);
        report!("two at once, both held, one frozen: each ended with its shim, none ran");
        for attempt in ["a1", "b1"] {
            assert_eq!(
                scene.cleanup(attempt, LONG),
                CleanupOutcome::ClaimedNeverRan
            );
        }
    }
}

#[test]
fn gate_shim_killed_mid_run_cleanup_and_immediate_retry() {
    let scene = Scene::new();
    for round in 0..5 {
        let (old, new) = (format!("a{round}"), format!("b{round}"));
        let mut shim = scene.shim(&old, "contained", &["ignore-stdin"], None);
        let cli = numbers(&mut shim.stdout, "READY")[0];
        shim.kill();
        let (was_alive, killed, leftovers, _) = clean(scene.cleanup(&old, LONG));
        report!("killed mid-run: CLI was alive={was_alive}, killed {killed}");
        assert!(leftovers.is_empty());
        scene.conversation_opens(&new);
        wait_gone(cli);
        assert_eq!(scene.lines("started").len(), 2 * (round + 1));
    }
}

/// `/proc` calls a process whose first thread has exited a zombie, whatever its others do.
#[cfg(target_os = "linux")]
#[test]
fn gate_cli_whose_first_thread_exited_is_still_killed() {
    let scene = Scene::new();
    let output = scene.path("output");
    let mode = ["exit-first-thread", output.to_str().unwrap()];
    let looks_dead = |pid: u32| {
        wait_for("the first thread to exit", || {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            stat.contains(") Z ").then_some(())
        });
    };
    let size = || fs::metadata(&output).map_or(0, |it| it.len());

    let mut shim = scene.shim("a1", "contained", &mode, None);
    let cli = numbers(&mut shim.stdout, "READY")[0];
    looks_dead(cli);
    shim.kill();
    let before = size();
    wait_for("the CLI to go on writing", || {
        (size() > before).then_some(())
    });
    let (was_alive, killed, leftovers, _) = clean(scene.cleanup("a1", LONG));
    let after = size();
    std::thread::sleep(SHORT);
    report!("first thread gone: CLI was alive={was_alive}, killed {killed}");
    assert_eq!(size(), after, "the CLI still writes after its cleanup");
    assert_eq!((was_alive, killed, leftovers), (true, 1, vec![]));
    scene.conversation_opens("a2");

    let mut living = scene.start("a3", &mode).unwrap();
    looks_dead(living.pids[0]);
    let outcome = living.cli.end(living.stdio.stdin.take(), SHORT).unwrap();
    assert_eq!((outcome.signal, outcome.killed), (Some(9), 1));
}

#[test]
fn gate_cleanup_killed_midway_and_retried() {
    // `None` is as soon as the CLI is seen frozen, which is after the first look at its tools.
    let frozen = cfg!(target_os = "linux").then_some(None);
    let delays = [0, 5, 10, 15, 20, 30, 40, 60, 80, 120].map(Some);
    for delay in frozen.into_iter().chain(delays) {
        let scene = Scene::new();
        let mut shim = scene.shim("a1", "contained", &["spawn-child"], None);
        let pids = numbers(&mut shim.stdout, "READY");
        shim.kill();
        let mut command = Command::new(FAKE_CLI);
        command.arg("run-cleanup").arg(scene.record("a1"));
        let mut cleaner = Shim::spawn(command.args([&scene.id("a1"), "10000"]));
        numbers(&mut cleaner.stdout, "CLEANING");
        match delay {
            Some(delay) => std::thread::sleep(Duration::from_millis(delay)),
            None => {
                let stat = format!("/proc/{}/stat", pids[0]);
                while fs::read_to_string(&stat).is_ok_and(|it| !it.contains(") T ")) {}
            }
        }
        cleaner.kill();
        let alive_before = pids.iter().filter(|pid| alive(**pid)).count();
        let (_, killed, leftovers, _) = clean(scene.cleanup("a1", LONG));
        report!(
            "cleanup killed after {delay:?} ms with {alive_before} of 2 alive; retry killed \
             {killed}, left {}",
            leftovers.len()
        );
        assert_eq!(leftovers, []);
        pids.iter().for_each(|pid| wait_gone(*pid));
        scene.conversation_opens("a2");
        assert_eq!(clean(scene.cleanup("a1", LONG)).1, 0);
    }
}

#[test]
fn gate_ending_a_cli_ends_its_tools() {
    // It exits by itself when its stdin closes.
    let scene = Scene::new();
    let mut quiet = scene.start("a1", &["normal"]).unwrap();
    let mut stdin = quiet.stdio.stdin.take().unwrap();
    stdin.write_all(b"hello\n").unwrap();
    let mut echo = String::new();
    in_time("an echo", || quiet.stdout.read_line(&mut echo)).unwrap();
    assert_eq!(echo.trim_end(), "hello");
    assert_eq!(quiet.cli.try_wait().unwrap(), None);
    let outcome = quiet.cli.end(Some(stdin), LONG).unwrap();
    assert_eq!((outcome.code, outcome.signal), (Some(0), None));
    assert_eq!(quiet.cli.try_wait().unwrap(), Some(outcome));
    wait_gone(quiet.pids[0]);

    // The cost of looking for tools: ending a CLI that has exited does it twice, and little else.
    #[cfg(unix)]
    {
        let scene = Scene::new();
        let mut exited = scene.start("a1", &["normal"]).unwrap();
        drop(exited.stdio.stdin.take());
        wait_for("the CLI to exit", || exited.cli.try_wait().unwrap());
        let start = Instant::now();
        exited.cli.end(None, Duration::ZERO).unwrap();
        report!("one look at every process took {:?}", start.elapsed() / 2);
    }

    // It doesn't, and it has a tool, in a session of its own on Unix.
    for mode in ["spawn-child", "spawn-cleared-child"] {
        let scene = Scene::new();
        let mut busy = scene.start("a1", &[mode]).unwrap();
        let start = Instant::now();
        let outcome = busy.cli.end(busy.stdio.stdin.take(), SHORT).unwrap();
        report!(
            "{mode}: outlasted its grace: {outcome:?} in {:?}",
            start.elapsed()
        );
        assert!(start.elapsed() >= SHORT);
        assert!(outcome.killed >= 2);
        busy.pids.iter().for_each(|pid| wait_gone(*pid));
        let (was_alive, killed, leftovers, _) = clean(scene.cleanup("a1", LONG));
        assert_eq!((was_alive, killed, leftovers), (false, 0, vec![]));
        scene.conversation_opens("a2");
    }

    // It starts a tool within its grace, and may exit before the grace is over.
    for mode in [
        &["spawn-late-child"][..],
        &["spawn-late-child", "--exit-leader"],
    ] {
        let scene = Scene::new();
        let mut late = scene.start("a1", mode).unwrap();
        let stdin = late.stdio.stdin.take();
        let outcome = late.cli.end(stdin, Duration::from_secs(1)).unwrap();
        let tool = numbers(&mut late.stdout, "LATE")[0];
        let left = alive(tool).then(|| clean(scene.cleanup("a1", LONG)).2);
        report!("{mode:?}: {outcome:?}, tool still listed: {left:?}");
        if mode.len() == 1 || cfg!(windows) {
            wait_gone(tool);
        } else if alive(tool) {
            // Its parent may have gone between two looks. Then the marker still finds it.
            assert!(left.unwrap().iter().any(|it| it.pid == tool));
        }
    }

    // Dropping it without a word ends it too.
    let scene = Scene::new();
    let dropped = scene.start("a1", &["spawn-child"]).unwrap().pids;
    dropped.iter().for_each(|pid| wait_gone(*pid));
}

#[test]
fn gate_interrupt_signals_the_cli() {
    let scene = Scene::new();
    let mut cli = scene.start("a1", &["ignore-stdin"]).unwrap();
    cli.cli.interrupt().unwrap();
    let outcome = wait_for("the CLI to stop", || cli.cli.try_wait().unwrap());
    report!("interrupted: {outcome:?}");
    assert_eq!(cfg!(unix), outcome.signal == Some(2));
    cli.cli.end(None, LONG).unwrap();
}

/// A tool outlives a CLI that was already gone: listed where its environment can be read, never
/// killed, and never in the way.
#[test]
fn gate_leftover_tools_are_listed_and_not_killed() {
    let (mut survivors, mut listed, mut maybe_missed) = (0, 0, 0);
    let mut modes = vec!["spawn-child", "spawn-cleared-child"];
    if cfg!(target_os = "macos") {
        modes.push("spawn-sip-child");
    }
    for mode in modes {
        let scene = Scene::new();
        let mut shim = scene.shim("a1", "contained", &[mode, "--exit-leader"], None);
        let pids = numbers(&mut shim.stdout, "READY");
        // The live shim hasn't collected it, but it runs nothing any more.
        shim.kill();
        wait_gone(pids[0]);
        let tool = pids[1];
        let (was_alive, killed, leftovers, incomplete) = clean(scene.cleanup("a1", LONG));
        report!(
            "{mode}: CLI gone first; tool alive={}, listed {leftovers:?}, may be incomplete={incomplete}",
            alive(tool)
        );
        assert_eq!((was_alive, killed), (false, 0));
        if cfg!(windows) {
            // The job took it along.
            wait_gone(tool);
            assert!(leftovers.is_empty() && !incomplete);
            continue;
        }
        assert!(alive(tool), "cleanup killed a leftover");
        survivors += 1;
        listed += leftovers.len();
        maybe_missed += usize::from(incomplete);
        let found: Vec<u32> = leftovers.iter().map(|it| it.pid).collect();
        if mode == "spawn-sip-child" {
            // SIP hides `/bin/sleep`'s environment on normal Macs; CI runners with SIP off show it.
            assert!(
                found == vec![tool] || (found.is_empty() && incomplete),
                "unexpected SIP leftover result: found={found:?}, incomplete={incomplete}"
            );
        } else {
            assert_eq!(
                found,
                if mode == "spawn-child" {
                    vec![tool]
                } else {
                    vec![]
                }
            );
        }
        assert!(incomplete || (mode == "spawn-child" && !cfg!(target_os = "macos")));
        scene.conversation_opens("a2");
        assert!(alive(tool));
        scene.release_tools();
        wait_gone(tool);
        assert!(clean(scene.cleanup("a1", LONG)).2.is_empty());
    }
    report!(
        "survivors={survivors} listed={listed} list-may-be-incomplete={maybe_missed} blocked=0"
    );
}

#[test]
fn gate_native_tui_survives_launcher_death_and_cleanup_waits_without_killing() {
    let scene = Scene::new();
    let mut launcher = scene.shim("a1", "native-tui", &["ignore-stdin"], None);
    let tui = numbers(&mut launcher.stdout, "READY")[0];
    // On Windows the native TUI is let go just after it starts running.
    std::thread::sleep(SHORT);
    launcher.kill();
    std::thread::sleep(SHORT);
    assert!(alive(tui), "the native TUI died with its launcher");
    let CleanupOutcome::Blocked(blocked) = scene.cleanup("a1", SHORT) else {
        panic!("cleanup didn't wait for the native TUI");
    };
    report!("native TUI outlived its launcher; cleanup says {blocked:?}");
    assert_eq!((blocked.pid, blocked.attempt_id), (tui, scene.id("a1")));
    assert_eq!(blocked.reason, BlockReason::NativeTuiStillRunning);
    assert!(alive(tui), "cleanup killed the native TUI");
    scene.release_tools();
    let (was_alive, killed, leftovers, _) = clean(scene.cleanup("a1", LONG));
    report!("native TUI exited: was alive={was_alive}, killed {killed}");
    assert_eq!((killed, leftovers), (0, vec![]));
    wait_gone(tui);
    fs::remove_file(scene.path("exit")).unwrap();
    #[cfg(windows)]
    {
        let (mut cli, stdio) = start_cli(AttemptSpec {
            attempt_id: scene.id("a1b"),
            record_path: scene.record("a1b"),
            program: FAKE_CLI.into(),
            args: scene.cli_args(&["ignore-stdin"]),
            cwd: None,
            env: scene.cli_env(),
            mode: LaunchMode::NativeTui,
            mount_points: Default::default(),
            own_files: None,
            stdin_piped: false,
            stdout_piped: true,
            stderr_piped: false,
        })
        .unwrap();
        let mut stdout = BufReader::new(stdio.stdout.unwrap());
        let pid = numbers(&mut stdout, "READY")[0];
        assert!(matches!(
            cli.interrupt(),
            Err(EngineError::NativeTuiNotInterruptible)
        ));
        assert!(alive(pid), "interrupt() killed a native TUI on Windows");
        scene.release_tools();
        let _ = cli.end(None, LONG).unwrap();
        wait_gone(pid);
        fs::remove_file(scene.path("exit")).unwrap();
    }
    scene.conversation_opens("a2");
}

#[test]
fn gate_arguments_environment_and_failures_reach_the_cli() {
    let scene = Scene::new();
    let args = [
        "",
        "two words",
        r#"a"quote"#,
        r"back\slash\",
        r#"\"both\\"#,
        "é",
    ];
    let mut spec = AttemptSpec {
        attempt_id: "a \"1\"".to_owned(),
        record_path: scene.path("odd name.json"),
        program: FAKE_CLI.into(),
        args: ["print-args"]
            .iter()
            .chain(&args)
            .map(OsString::from)
            .collect(),
        cwd: None,
        env: scene.cli_env(),
        mode: LaunchMode::Contained,
        mount_points: Default::default(),
        own_files: None,
        stdin_piped: false,
        stdout_piped: true,
        stderr_piped: false,
    };
    // Inherited from an outer attempt: it must be replaced.
    spec.env
        .push(("MERIDIAN_ATTEMPT_ID".into(), "outer".into()));
    let (mut cli, stdio) = start_cli(spec.clone()).unwrap();
    let stdout = BufReader::new(stdio.stdout.unwrap());
    let printed: Vec<String> = stdout.lines().map(Result::unwrap).collect();
    assert_eq!(printed, args.map(|arg| format!("{arg:?}")));
    assert_eq!(cli.end(None, LONG).unwrap().code, Some(0));
    assert!(scene.lines("started")[0].starts_with("a \"1\" "));

    // It is recorded and then can't run: nothing is left, and cleanup agrees.
    let broken = scene.path(&format!("broken{}", std::env::consts::EXE_SUFFIX));
    fs::write(&broken, [0u8; 16]).unwrap();
    make_executable(&broken);
    spec.attempt_id = scene.id("a2");
    spec.record_path = scene.record("a2");
    spec.program = broken;
    let error = start_cli(spec).err();
    report!("a file that is no program: {error:?}");
    assert!(matches!(error, Some(EngineError::Start { .. })));
    match scene.cleanup("a2", LONG) {
        CleanupOutcome::ClaimedNeverRan => {}
        outcome => assert_eq!(clean(outcome).1, 0),
    }
    assert!(cleanup_attempt("other", &scene.record("a2"), LONG).is_err());
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(windows)]
fn make_executable(_: &Path) {}

/// npm's shim since cmd-shim 4.
const SHIM: &str = r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0

IF EXIST "%dp0%\node.exe" (
  SET "_prog=%dp0%\node.exe"
) ELSE (
  SET "_prog=node"
  SET PATHEXT=%PATHEXT:;.JS;=;%
)

endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%" FLAGS "%dp0%\node_modules\SCRIPT" %*
"#;

const OLD_SHIM: &str = r#"@IF EXIST "%~dp0\node.exe" (
  "%~dp0\node.exe"  "%~dp0\node_modules\SCRIPT" %*
) ELSE (
  @SETLOCAL
  @SET PATHEXT=%PATHEXT:;.JS;=;%
  node  "%~dp0\node_modules\SCRIPT" %*
)
"#;

const NATIVE_SHIM: &str = "@ECHO off\r\n\"%dp0%\\node_modules\\tool\\tool.exe\"   %*\r\n";

#[test]
fn gate_launcher_resolution_codex_and_cmd_shims() {
    let directory = tempfile::tempdir().unwrap();
    // As the engine reports paths: absolute, links resolved, without Windows's `\\?\`.
    let root = fs::canonicalize(directory.path()).unwrap();
    let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
    let put = |path: &Path, text: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        make_executable(path);
    };
    let (platform, triple) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => ("linux-x64", "x86_64-unknown-linux-musl"),
        ("linux", _) => ("linux-arm64", "aarch64-unknown-linux-musl"),
        ("macos", "x86_64") => ("darwin-x64", "x86_64-apple-darwin"),
        ("macos", _) => ("darwin-arm64", "aarch64-apple-darwin"),
        (_, "x86_64") => ("win32-x64", "x86_64-pc-windows-msvc"),
        _ => ("win32-arm64", "aarch64-pc-windows-msvc"),
    };
    let binary = format!("vendor/{triple}/bin/codex{}", std::env::consts::EXE_SUFFIX);
    let modules = root.join("node_modules");
    let package = modules.join("@openai/codex");
    let script = package.join("bin/codex.js");
    put(&script, "#!/usr/bin/env node\n");
    let shim = root.join("cli.cmd");
    let codex_shim = SHIM
        .replace("FLAGS", "")
        .replace("SCRIPT", r"@openai\codex\bin\codex.js");
    put(&shim, &codex_shim);
    put(&root.join("node.exe"), "");
    let launchers = [&script, &shim];

    for launcher in launchers {
        let refused = resolve_executable(launcher, None).expect_err("no native program");
        report!("refused: {refused}");
        assert!(matches!(refused, EngineError::UnresolvableLauncher { .. }));
    }
    // Inside the launcher's package, beside it, and under it, each found before the one before.
    for native in [
        package.join(&binary),
        modules
            .join(format!("@openai/codex-{platform}"))
            .join(&binary),
        package
            .join(format!("node_modules/@openai/codex-{platform}"))
            .join(&binary),
    ] {
        put(&native, "");
        for launcher in launchers {
            let command = resolve_executable(launcher, None).unwrap();
            assert_eq!((command.program, command.args), (native.clone(), vec![]));
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&script, root.join("codex")).unwrap();
        let command = resolve_executable(&root.join("codex"), None).unwrap();
        assert!(command.program.ends_with(&binary));
        // A wrapper stays itself: it becomes the program it runs.
        let wrapper = root.join("wrapper");
        put(&wrapper, "#!/bin/sh\nexec true \"$@\"\n");
        assert_eq!(resolve_executable(&wrapper, None).unwrap().program, wrapper);
    }
    let native = resolve_executable(Path::new(FAKE_CLI), None).unwrap();
    assert_eq!((native.program, native.args), (FAKE_CLI.into(), vec![]));
    assert!(resolve_executable(&root.join("absent"), None).is_err());

    let tool = modules.join("tool").join("cli.js");
    put(&tool, "");
    let native_tool = modules.join("tool").join("tool.exe");
    put(&native_tool, "");
    let node = root.join("node.exe");
    let script_arg = |flags: &[&str]| -> Vec<OsString> {
        let flags = flags.iter().map(OsString::from);
        flags.chain([tool.clone().into()]).collect()
    };
    for (text, program, args) in [
        (SHIM.replace("FLAGS", ""), &node, script_arg(&[])),
        (
            SHIM.replace("FLAGS", " --no-warnings --x=1 "),
            &node,
            script_arg(&["--no-warnings", "--x=1"]),
        ),
        (OLD_SHIM.to_owned(), &node, script_arg(&[])),
        (
            "@\"%node%\" \"%~dp0\\node_modules\\SCRIPT\" %*\r\n".to_owned(),
            &node,
            script_arg(&[]),
        ),
        (NATIVE_SHIM.to_owned(), &native_tool, vec![]),
    ] {
        put(&shim, &text.replace("SCRIPT", r"tool\cli.js"));
        let command = resolve_executable(&shim, None).unwrap();
        assert_eq!((&command.program, command.args), (program, args));
    }
    for unknown in [
        "@echo off\r\nstart something\r\n",
        "@other.exe %*\r\n",
        "@\"%OTHER%\\cli.js\" %*\r\n",
        "@python \"%~dp0\\node_modules\\tool\\cli.js\" %*\r\n",
        "@my_node \"%~dp0\\node_modules\\tool\\cli.js\" %*\r\n",
        "\"%~dp0\\fake-node.exe\" \"%~dp0\\node_modules\\tool\\cli.js\" %*\r\n",
        "@node \"%~dp0\\node_modules\\absent.js\" %*\r\n",
        "@node \"%~dp0\\node_modules\\tool\\cli.js\" %*\r\n\"%~dp0\\node_modules\\tool\\tool.exe\" %*\r\n",
    ] {
        put(&shim, unknown);
        let refused = resolve_executable(&shim, None).expect_err("an unknown shim");
        assert!(matches!(refused, EngineError::UnresolvableLauncher { .. }));
    }
}

/// Whoever may write around the directory that was checked could put a link in its place.
#[test]
#[cfg(unix)]
fn no_cli_starts_through_a_link() {
    let scene = Scene::new();
    let root = scene.0.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("elsewhere/in")).unwrap();
    std::os::unix::fs::symlink(root.join("elsewhere"), root.join("own")).unwrap();
    for cwd in [root.join("own"), root.join("own/in")] {
        let refused = scene.start_in(cwd, LaunchMode::Contained, "a", &["normal"]);
        println!("{}", refused.err().unwrap());
        assert!(!scene.path("started").exists());
    }
}
