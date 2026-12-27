//! Spawns of a fake agent through the command line, with daemons, shims and CLIs killed under them.

use meridian::ShimLock;
use meridian::limits::Claim;
use meridian::transport;
use meridian::wire::{
    Accepted, ClientHello, ClientRequest, ClientResponse, LogEvent, LogLine, Opening, Status,
    ThreadState,
};
use meridian_engine::adapter::HarnessKind;
use meridian_engine::events::HarnessEvent;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(30);
const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

/// A home of its own. At the end nothing of it still runs, even after a failure.
struct Home {
    root: tempfile::TempDir,
    /// Where commands run.
    work: tempfile::TempDir,
    program: PathBuf,
}

impl Home {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        std::fs::create_dir(work.path().join(".git")).unwrap();
        let program = env!("CARGO_BIN_EXE_meridian-next").into();
        Self {
            root,
            work,
            program,
        }
    }

    /// As a person at a shell runs it, though an agent may run these tests.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().contains("MERIDIAN_") {
                command.env_remove(name);
            }
        }
        command
            .args(args)
            .env("MERIDIAN_NEXT_HOME", self.root.path())
            .current_dir(self.work.path())
            .stdin(Stdio::null());
        command
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.output(args);
        let problem = text(&output.stderr);
        assert!(output.status.success(), "{args:?}: {problem}");
        text(&output.stdout)
    }

    fn refusal(&self, args: &[&str]) -> String {
        let output = self.output(args);
        let answer = text(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {answer}");
        text(&output.stderr)
    }

    fn start(&self, prompt: &str, agent: &[&str]) -> String {
        self.run(&spawn(prompt, agent))
    }

    /// Start an agent whose execution takes `hold`, and wait until it runs.
    fn start_execution(&self, prompt: &str, hold: &str, agent: &[&str]) -> (String, ThreadState) {
        let handle = self.start(prompt, &[&["--hold-ms", hold], agent].concat());
        let state = self.wait_until(&handle, |state| !state.unfinished_text.is_empty());
        assert_eq!(state.status, Status::Running);
        (handle, state)
    }

    fn show(&self, handle: &str) -> ThreadState {
        serde_json::from_str(&self.run(&["spawn", "show", handle, "--json"])).unwrap()
    }

    fn wait_until(&self, handle: &str, check: impl Fn(&ThreadState) -> bool) -> ThreadState {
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

    fn end(&self, handle: &str) -> ThreadState {
        self.wait_until(handle, |state| state.ended)
    }

    fn message(&self, handle: &str, words: &str) -> Accepted {
        serde_json::from_str(&self.run(&["message", handle, words, "--json"])).unwrap()
    }

    fn state(&self) -> PathBuf {
        self.root.path().join("state")
    }

    fn threads(&self) -> PathBuf {
        self.state().join("projects/default/threads")
    }

    fn log(&self, handle: &str) -> PathBuf {
        self.threads().join(handle).join("procs").join("1.log")
    }

    fn shim(&self, handle: &str) -> u32 {
        let log = std::fs::read_to_string(self.log(handle)).unwrap();
        let first: LogLine = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        match first.event {
            LogEvent::ShimStarted { pid, .. } => pid,
            event => panic!("the log begins with {event:?}"),
        }
    }

    fn ask(&self, claim: Claim, key: Option<&str>, request: ClientRequest) -> ClientResponse {
        in_runtime(async {
            let home = transport::Home::open(self.root.path()).unwrap();
            let mut daemon = home.connect().await.unwrap();
            let hello = ClientHello {
                build: "test".to_owned(),
                claim,
                key: key.map(str::to_owned),
                request,
            };
            let opening = Opening::Client(Box::new(hello));
            daemon.send(&opening).await.unwrap();
            daemon.receive().await.unwrap().unwrap()
        })
    }

    fn daemon(&self) -> u32 {
        match self.ask(Claim::Owner, None, ClientRequest::Ping) {
            ClientResponse::Pong { pid, .. } => pid,
            other => panic!("{other:?}"),
        }
    }

    fn kill_daemon(&self) {
        kill(self.daemon());
    }

    /// Only while no daemon runs. Returns where it was.
    fn delete_index(&self) -> PathBuf {
        let index = self.state().join("index-v1.sqlite3");
        for suffix in ["-wal", "-shm"] {
            let mut file = index.clone().into_os_string();
            file.push(suffix);
            let _ = std::fs::remove_file(file);
        }
        std::fs::remove_file(&index).unwrap();
        index
    }

    fn journal(&self, handle: &str) -> PathBuf {
        self.threads().join(handle).join("journal.jsonl")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // A living shim, even one only just starting, would start the daemon again.
        for thread in std::fs::read_dir(self.threads()).into_iter().flatten() {
            let handle = thread.unwrap().file_name().into_string().unwrap();
            let _ = self.output(&["spawn", "cancel", &handle]);
        }
        let _ = self.output(&["daemon", "stop"]);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

fn in_runtime<T>(what: impl Future<Output = T>) -> T {
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    runtime.enable_all().build().unwrap().block_on(what)
}

fn spawn<'a>(prompt: &'a str, agent: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", prompt]);
    args.extend(agent.iter().flat_map(|arg| ["--arg", arg]));
    args
}

fn kill(pid: u32) {
    let pid = pid.to_string();
    let killed = if cfg!(windows) {
        Command::new("taskkill").args(["/F", "/PID", &pid]).status()
    } else {
        Command::new("kill").args(["-9", &pid]).status()
    };
    assert!(killed.unwrap().success());
}

fn is_free(log: &Path) -> bool {
    ShimLock::is_free(log).unwrap()
}

/// An `attach` whose lines can be waited for.
struct Attached {
    child: Child,
    lines: std::sync::mpsc::Receiver<String>,
    seen: String,
}

impl Attached {
    fn new(home: &Home, handle: &str) -> Self {
        let mut command = home.command(&["attach", handle]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
        let (sender, lines) = std::sync::mpsc::channel();
        let errors = sender.clone();
        let (mut out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(read @ 1..) = std::io::Read::read(&mut out, &mut bytes) {
                let _ = sender.send(String::from_utf8_lossy(&bytes[..read]).into_owned());
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = errors.send(line);
            }
        });
        Self {
            child,
            lines,
            seen: String::new(),
        }
    }

    fn type_line(&mut self, line: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    fn wait_for(&mut self, wanted: &str) {
        while !self.seen.contains(wanted) {
            let more = self.lines.recv_timeout(LIMIT);
            self.seen += &more.unwrap_or_else(|_| panic!("no {wanted:?} in {:?}", self.seen));
        }
    }

    /// Closes its input, and waits until it ends with the spawn.
    fn finish(mut self) -> (bool, String) {
        drop(self.child.stdin.take());
        let status = self.child.wait().unwrap();
        self.seen.extend(self.lines.iter());
        (status.success(), self.seen)
    }
}

#[test]
fn a_spawn_outlives_its_daemon_and_a_dead_shim_is_cleaned_up_after() {
    let home = Home::new();
    let (handle, before) = home.start_execution("one", "3000", &[]);
    assert_eq!(handle, "p1");
    assert_eq!(home.run(&["daemon", "stop"]), "stopped");
    assert!(!is_free(&home.log(&handle)), "the shim died with it");
    // This starts the next daemon, which reads the execution back from the log.
    let after = home.show(&handle);
    assert_eq!(after.status, Status::Running);
    assert_eq!(after.native_id, before.native_id);
    assert_eq!(after.unfinished_text, "echo: one");
    home.kill_daemon();
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Ok);
    assert_eq!(state.report, "echo: one");
    assert_eq!(state.exit_code, Some(0));

    let (handle, _) = home.start_execution("two", "10000", &[]);
    assert_eq!(handle, "p2", "the new daemon counts on from the old one");
    kill(home.shim(&handle));
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Failed);
    assert_eq!(state.reason.as_deref(), Some("process_exited"));
    assert_eq!(state.report, "");
    assert_eq!(
        state.unfinished_text, "echo: two",
        "its text so far is kept"
    );
    assert!(is_free(&home.log(&handle)));
}

#[test]
fn attach_shows_a_reply_with_a_permission_request_in_it_late_and_across_a_daemon_restart() {
    let home = Home::new();
    let handle = home.start("one", &["--permission", "--hold-ms", "500"]);
    home.wait_until(&handle, |state| !state.permissions.is_empty());
    let mut late = Attached::new(&home, &handle);
    late.wait_for("/allow ask-1");
    home.kill_daemon();
    // The request came in the middle of the execution, after text that is saved nowhere but in the log.
    let state = home.show(&handle);
    assert_eq!(state.unfinished_text, "echo: one");
    assert_eq!(state.permissions.len(), 1);
    let mut later = Attached::new(&home, &handle);
    later.wait_for("/allow ask-1");
    late.type_line("/allow ask-1");
    for attached in [late, later] {
        let (succeeded, seen) = attached.finish();
        assert!(succeeded, "{seen}");
        for part in ["echo: one", "/allow ask-1", " [allowed]"] {
            assert_eq!(seen.matches(part).count(), 1, "{part:?} in {seen}");
        }
    }
    assert_eq!(home.show(&handle).report, "echo: one [allowed]");
}

#[test]
fn wait_takes_nothing_and_stays_with_its_assignment() {
    let home = Home::new();
    let handle = home.start("one", &["--permission", "--hold-ms", "300"]);
    let wait = ["spawn", "wait", &handle, "--json"];
    let output = home.output(&wait);
    assert_eq!(output.status.code(), Some(3));
    let asked: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(asked["wait"], "permission");
    let allow = ClientRequest::Answer {
        handle: handle.clone(),
        request_id: "ask-1".to_owned(),
        allow: false,
        message: Some("no".to_owned()),
    };
    let first = home.ask(Claim::Owner, Some("a key"), allow.clone());
    assert!(matches!(first, ClientResponse::Done), "{first:?}");
    let again = home.ask(Claim::Owner, Some("a key"), allow);
    assert!(matches!(again, ClientResponse::Done), "{again:?}");
    for _ in 0..2 {
        let output = home.output(&wait);
        assert!(output.status.success());
        let done: ThreadState = serde_json::from_slice(&output.stdout).unwrap();
        let report = "echo: one [denied]\n\n(Permission declined: Write (no))";
        assert_eq!(done.report, report);
    }

    let (handle, _) = home.start_execution("slow", "4000", &[]);
    let output = home.output(&["spawn", "wait", &handle, "--timeout", "0", "--json"]);
    assert_eq!(output.status.code(), Some(3));
    let state = home.show(&handle);
    assert_eq!(state.status, Status::Running, "a timeout cancels nothing");
    let accepted = home.message(&handle, "more");
    assert!(accepted.joined);
    assert_eq!(accepted.assignment, state.assignment);
    let ended = home.run(&["spawn", "wait", &handle]);
    assert_eq!(ended, "echo: slow + more", "one report covers both");
    let next = home.message(&handle, "again");
    assert!(!next.joined && next.assignment != accepted.assignment);
    let old = ClientRequest::Show {
        handle: handle.clone(),
        assignment: Some(accepted.assignment),
    };
    match home.ask(Claim::Owner, None, old) {
        ClientResponse::Thread(state) => assert_eq!(state.report, ended),
        other => panic!("{other:?}"),
    }
    assert_eq!(home.end(&handle).native_id, state.native_id, "resumed");
}

#[test]
fn starting_reads_open_threads_only_and_a_lost_index_is_built_again() {
    let home = Home::new();
    home.start("closed", &[]);
    home.end("p1");
    let (running, _) = home.start_execution("open", "5000", &[]);
    let journal = home.threads().join("p1/journal.jsonl");
    let whole = std::fs::read(&journal).unwrap();
    home.kill_daemon();
    // A start that read this one would cut the last half line off.
    std::fs::write(&journal, [&whole[..], b"{half"].concat()).unwrap();
    assert_eq!(home.show(&running).unfinished_text, "echo: open");
    assert_eq!(std::fs::read(&journal).unwrap().len(), whole.len() + 5);
    home.end(&running);

    for damage in [None, Some("not a database")] {
        home.kill_daemon();
        let index = home.delete_index();
        if let Some(text) = damage {
            std::fs::write(&index, text).unwrap();
        }
        assert_eq!(home.show("p1").report, "echo: closed");
        assert_eq!(home.show(&running).report, "echo: open");
    }
    assert_eq!(home.start("next", &[]), "p3", "no number is used twice");
    home.end("p3");
}

#[test]
fn a_saved_report_needs_neither_the_index_nor_the_log() {
    let home = Home::new();
    home.start("finished", &[]);
    home.end("p1");
    for (handle, prompt) in [("p2", "killed"), ("p3", "recovered")] {
        home.start_execution(prompt, "20000", &[]);
        kill(home.shim(handle));
        assert_eq!(home.end(handle).status, Status::Failed);
    }
    let again = ["spawn", "--continue", "p3", "--prompt", "again"];
    home.run(&[&again[..], &["--arg", "--none"]].concat());
    home.end("p3");

    let handles = ["p1", "p2", "p3"];
    let answers = || {
        handles.map(|handle| {
            let wait = home.output(&["spawn", "wait", handle, "--json"]);
            let show = home.run(&["spawn", "show", handle, "--json"]);
            (wait.status.code(), text(&wait.stdout), show)
        })
    };
    let before = answers();
    home.kill_daemon();
    home.delete_index();
    for handle in handles {
        for file in std::fs::read_dir(home.log(handle).parent().unwrap()).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_some_and(|it| it == "log") {
                std::fs::remove_file(file).unwrap();
            }
        }
        assert!(!home.log(handle).exists());
    }
    assert_eq!(answers(), before);
    assert_eq!(home.show("p1").report, "echo: finished");
    assert_eq!(home.show("p2").unfinished_text, "echo: killed");
    assert!(home.show("p3").report.ends_with("again"));
}

/// This test is the shim, of a build that names fewer commands and writes its lines by hand. It takes
/// over from a real one, whose log and conversation it goes on with.
#[test]
fn an_older_shim_with_a_question_and_a_message_open_finishes_both_with_a_new_daemon() {
    let home = Home::new();
    let handle = home.start("one", &["--permission"]);
    home.wait_until(&handle, |state| !state.permissions.is_empty());
    let queue = |words: &str| -> String {
        let sent = home.run(&["message", &handle, words, "--may-join=false", "--json"]);
        serde_json::from_str::<Accepted>(&sent).unwrap().message
    };
    let taken = || {
        let log = std::fs::read_to_string(home.log(&handle)).unwrap();
        log.matches("command.taken").count()
    };
    // One message waits in the shim, and later another in the daemon.
    let two = queue("two");
    let start = Instant::now();
    while taken() < 3 {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(20));
    }
    let real = home.shim(&handle);
    home.kill_daemon();
    kill(real);
    let lock = loop {
        if let Some(lock) = ShimLock::try_acquire(&home.log(&handle)).unwrap() {
            break lock;
        }
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(20));
    };
    let three = queue("three");

    let mut line = std::fs::read_to_string(home.log(&handle))
        .unwrap()
        .lines()
        .count();
    let mut write = |event: serde_json::Value| {
        line += 1;
        let entry = serde_json::json!({"line": line, "ts_ms": 0, "event": event});
        writeln!(lock.file(), "{entry}").unwrap();
    };
    let place = transport::Home::open(home.root.path()).unwrap();
    let key = transport::DaemonKey::load(&place).unwrap();
    let hello = serde_json::json!({"shim": {
        "thread_handle": handle,
        "proc_num": 1,
        "shim_key": key.shim_key(&handle, 1),
        "build": "0.0.0-older",
        "commands": ["message", "answer", "close"],
    }});
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut daemon = runtime.block_on(place.connect()).unwrap();
    runtime.block_on(daemon.send(&hello)).unwrap();
    let mut receive = || -> serde_json::Value {
        let received =
            runtime.block_on(async { tokio::time::timeout(LIMIT, daemon.receive()).await });
        received.expect("in time").unwrap().unwrap()
    };
    assert!(receive()["build"].is_string());
    let mut take = |write: &mut dyn FnMut(serde_json::Value)| {
        let command = receive();
        write(serde_json::json!({
            "type": "command.taken", "id": command["id"], "seq": command["seq"],
        }));
        command["kind"].clone()
    };
    let command = take(&mut write);
    assert_eq!(command["type"], "message");
    assert_eq!(command["text"], "three", "the other was taken already");
    let state = home.show(&handle);
    assert_eq!(state.status, Status::Running);
    assert_eq!(state.permissions.len(), 1);

    let allow = ClientRequest::Answer {
        handle: handle.clone(),
        request_id: "ask-1".to_owned(),
        allow: true,
        message: None,
    };
    let answered = home.ask(Claim::Owner, None, allow);
    assert!(matches!(answered, ClientResponse::Done), "{answered:?}");
    let command = take(&mut write);
    assert_eq!(command["type"], "answer");
    assert_eq!(command["request_id"], "ask-1");
    write(serde_json::json!({"type": "permission.closed", "id": "ask-1", "decision": "allow"}));
    write(serde_json::json!({"type": "execution.completed", "text": "one, allowed"}));
    for (id, text) in [(&two, "the second"), (&three, "the third")] {
        write(serde_json::json!({"type": "message.sending", "id": id}));
        write(serde_json::json!({"type": "execution.started", "message_ids": [id]}));
        write(serde_json::json!({"type": "execution.completed", "text": text}));
    }
    drop(take);
    drop(receive);
    let notice = serde_json::json!({"notify": "log"});
    runtime.block_on(daemon.send(&notice)).unwrap();
    let close: serde_json::Value = runtime.block_on(daemon.receive()).unwrap().unwrap();
    assert_eq!(close["kind"]["type"], "close");
    write(serde_json::json!({"type": "harness.exited", "code": 0, "killed": 0}));
    drop(lock);
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Ok, "{state:?}");
    assert!(state.report.starts_with("the third"), "{}", state.report);
    assert!(state.permissions.is_empty() && state.undelivered.is_empty());
}

#[test]
fn a_home_that_is_python_meridians_is_refused_and_left_alone() {
    let user = tempfile::tempdir().unwrap();
    let python = match cfg!(windows) {
        true => user.path().join("local/meridian"),
        false => user.path().join(".meridian"),
    };
    let other = user.path().join("other");
    std::fs::create_dir(user.path().join("sub")).unwrap();
    let refused = |next: &Path| {
        let mut command = Home::new().command(&["spawn", "show", "p1"]);
        command
            .env("HOME", user.path())
            .env("USERPROFILE", user.path())
            .env("LOCALAPPDATA", user.path().join("local"))
            .env("MERIDIAN_HOME", &other)
            .env("MERIDIAN_NEXT_HOME", next);
        let output = command.current_dir(user.path()).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let problem = text(&output.stderr);
        assert!(problem.contains("Python Meridian's home"), "{problem}");
    };
    // Before it exists, and then by another name.
    refused(&python);
    refused(&other);
    assert!(!python.exists() && !other.exists());
    std::fs::create_dir_all(&python).unwrap();
    refused(&python);
    refused(
        &user
            .path()
            .join("sub/..")
            .join(python.strip_prefix(user.path()).unwrap()),
    );
    assert_eq!(std::fs::read_dir(&python).unwrap().count(), 0);
}

#[test]
fn a_repeated_request_does_nothing_more() {
    let home = Home::new();
    home.start("one", &[]);
    let request = |prompt: &str| {
        ClientRequest::Spawn(meridian::wire::SpawnRequest {
            prompt: prompt.to_owned(),
            resume: None,
            harness: Some(HarnessKind::Fake),
            program: Some(AGENT.into()),
            args: Vec::new(),
            model: None,
            system_prompt: Some("Be brief.".to_owned()),
            cwd: home.work.path().into(),
            env: vec![("PATH".to_owned(), String::new())],
        })
    };
    let handle = |response| match response {
        ClientResponse::Accepted(accepted) => accepted.handle,
        other => panic!("{other:?}"),
    };
    let first = handle(home.ask(Claim::Owner, Some("key"), request("two")));
    home.kill_daemon();
    home.show(&first);
    let again = handle(home.ask(Claim::Owner, Some("key"), request("two")));
    assert_eq!(first, again);
    let other = home.ask(Claim::Owner, Some("key"), request("three"));
    assert!(matches!(other, ClientResponse::Error { .. }), "{other:?}");
    let inputs = home.state().join("projects/default/inputs");
    let inputs: Vec<_> = std::fs::read_dir(inputs).unwrap().collect();
    assert_eq!(inputs.len(), 1);
}

#[test]
fn a_cli_that_cannot_start_fails_the_assignment_and_returns_the_message() {
    let home = Home::new();
    let args = ["spawn", "--harness", "fake", "--prompt", "one"];
    let output = home.output(&[&args[..], &["--program", "no-such-program", "--json"]].concat());
    assert_eq!(output.status.code(), Some(1));
    let state: ThreadState = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(state.status, Status::Failed);
    let reason = state.reason.unwrap();
    assert!(reason.contains("no-such-program"), "{reason}");
    assert!(!state.undelivered[0].unknown);
    let log = std::fs::read_to_string(home.log("p1")).unwrap();
    let last: LogLine = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    let failed = matches!(
        last.event,
        LogEvent::Harness(HarnessEvent::HarnessExited { error: Some(_), .. })
    );
    assert!(failed && !log.contains("execution."), "{log}");
    let refusal = home.refusal(&["message", "p1", "again"]);
    assert!(refusal.contains("nothing to continue"), "{refusal}");
}

#[test]
fn a_message_that_may_have_been_read_is_never_ok_and_never_sent_again() {
    let home = Home::new();
    let handle = home.start("one", &["--lose-messages"]);
    let sending = || std::fs::read_to_string(home.log(&handle)).unwrap_or_default();
    let start = Instant::now();
    while !sending().contains("message.sending") {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(20));
    }
    kill(home.shim(&handle));
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Failed);
    assert!(state.undelivered[0].unknown, "{state:?}");
    let sends = std::fs::read_to_string(home.threads().join(&handle).join("journal.jsonl"));
    assert_eq!(sends.unwrap().matches("process.started").count(), 1);
}

#[test]
fn an_interrupt_ends_the_reply_and_what_waits_runs_next() {
    let home = Home::new();
    let (handle, _) = home.start_execution("one", "20000", &[]);
    home.run(&["message", &handle, "two", "--may-join=false"]);
    let mut attached = Attached::new(&home, &handle);
    attached.type_line("/interrupt");
    attached.wait_for("echo: two");
    attached.type_line("/interrupt");
    let (succeeded, seen) = attached.finish();
    assert!(!succeeded, "{seen}");
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Cancelled);
    assert_eq!(state.reason.as_deref(), Some("interrupted"));
    assert_eq!(
        home.message(&handle, "three").handle,
        handle,
        "still usable"
    );
}

#[test]
fn an_event_from_a_newer_build_is_skipped_in_the_middle_of_an_execution() {
    let home = Home::new();
    let (handle, _) = home.start_execution("one", "20000", &[]);
    let shim = home.shim(&handle);
    home.kill_daemon();
    kill(shim);
    // What a newer shim would have written on.
    let written = std::fs::read_to_string(home.log(&handle)).unwrap();
    let mut log = std::fs::OpenOptions::new();
    let mut log = log.append(true).open(home.log(&handle)).unwrap();
    let events = [
        serde_json::json!({"type": "from.the.future", "outcome": "failed"}),
        serde_json::json!({"type": "stream", "text": " and more"}),
        serde_json::json!({"type": "execution.completed", "text": ""}),
    ];
    for (line, event) in (written.lines().count() + 1..).zip(events) {
        let line = serde_json::json!({"line": line, "ts_ms": 0, "new": true, "event": event});
        writeln!(log, "{line}").unwrap();
    }
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Ok, "{state:?}");
    assert_eq!(state.report, "echo: one and more");
}

#[test]
fn an_install_mid_execution_replaces_the_daemon_and_nothing_else() {
    let mut home = Home::new();
    let installed = home.work.path().join("installed.exe");
    let next = home.work.path().join("next.exe");
    std::fs::copy(&home.program, &installed).unwrap();
    std::fs::copy(&home.program, &next).unwrap();
    home.program = installed.clone();
    let (handle, before) = home.start_execution("one", "9000", &[]);
    let queued = home.run(&["message", &handle, "two", "--may-join=false", "--json"]);
    let queued: Accepted = serde_json::from_str(&queued).unwrap();
    let (shim, old) = (home.shim(&handle), home.daemon());
    // A program that runs can be moved on every system, though not replaced on Windows.
    std::fs::rename(&installed, home.work.path().join("old.exe")).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(home.daemon(), old, "it goes on while nothing is installed");
    std::fs::rename(&next, &installed).unwrap();
    // Asked once more, it leaves instead of answering, and the command starts the next.
    let joined = home.message(&handle, "three");
    assert_ne!(home.daemon(), old);
    let after = home.show(&handle);
    assert_eq!(after.status, Status::Running);
    assert_eq!(after.native_id, before.native_id);
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Ok);
    assert!(state.report.starts_with("echo: two"), "{state:?}");
    assert_eq!(home.shim(&handle), shim);
    let log = std::fs::read_to_string(home.log(&handle)).unwrap();
    assert!(log.contains("echo: one + three"), "{log}");
    for id in [&queued.assignment, &queued.message, &joined.message] {
        let sending = format!("{{\"type\":\"message.sending\",\"id\":\"{id}\"}}");
        assert_eq!(log.matches(&sending).count(), 1, "{log}");
    }
}

#[test]
fn half_a_line_in_the_log_and_in_the_journal_is_no_line() {
    let home = Home::new();
    let (handle, _) = home.start_execution("one", "20000", &[]);
    let shim = home.shim(&handle);
    home.kill_daemon();
    kill(shim);
    for file in [home.log(&handle), home.journal(&handle)] {
        let mut file = std::fs::OpenOptions::new().append(true).open(file).unwrap();
        file.write_all(br#"{"line":99,"ts_ms":1,"ev"#).unwrap();
    }
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Failed);
    assert_eq!(state.reason.as_deref(), Some("process_exited"));
    assert_eq!(state.unfinished_text, "echo: one");
    let again = ["spawn", "--continue", &handle, "--prompt", "two"];
    let report = home.run(&[&again[..], &["--arg", "--none"]].concat());
    assert!(report.ends_with("two"), "{report}");
    let journal = std::fs::read_to_string(home.journal(&handle)).unwrap();
    for line in journal.lines() {
        serde_json::from_str::<serde_json::Value>(line).unwrap();
    }
    home.kill_daemon();
    assert_eq!(home.show(&handle).report, report);
}

#[test]
fn a_message_to_a_closing_cli_starts_the_next_even_across_a_daemon_restart() {
    let home = Home::new();
    let handle = home.start("one", &["--linger-ms", "3000"]);
    let state = home.wait_until(&handle, |state| state.status == Status::Ok);
    assert!(!state.ended, "it is only closing");
    let mut message = home.command(&["message", &handle, "two", "--json"]);
    let message = message.stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    home.kill_daemon();
    let output = message.wait_with_output().unwrap();
    let accepted: Accepted = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!accepted.joined);
    assert_eq!(home.run(&["spawn", "wait", &handle]), "echo: two");
    let line = |file: PathBuf, last: bool| -> LogLine {
        let log = std::fs::read_to_string(file).unwrap();
        let line = if last {
            log.lines().last()
        } else {
            log.lines().next()
        };
        serde_json::from_str(line.unwrap()).unwrap()
    };
    let ended = line(home.log(&handle), true);
    assert!(matches!(
        ended.event,
        LogEvent::Harness(HarnessEvent::HarnessExited { error: None, .. })
    ));
    let begun = line(home.log(&handle).with_file_name("2.log"), false);
    assert!(begun.ts_ms >= ended.ts_ms, "two CLIs at once");
}

/// The rest needs a shell or signals.
#[cfg(unix)]
mod unix {
    use super::*;

    /// The agent's own command line, through the `meridian` it finds on its `PATH`.
    fn nested(prompt: &str, agent: &str) -> String {
        format!("meridian spawn --bg --harness fake --program {AGENT} --prompt {prompt} {agent}")
    }

    #[test]
    fn an_agents_own_spawns_stay_within_its_limits() {
        let home = Home::new();
        let shown = |run: &str| {
            let mut args = spawn("one", &["--run", run]);
            args.remove(1);
            let mut command = home.command(&args);
            command.env("MERIDIAN_SPAWN_ID", "p99");
            command.env("_MERIDIAN_DEPTH", "0");
            command.env("MERIDIAN_SECRET_KEY", "hush");
            text(&command.output().unwrap().stdout)
        };
        let env = shown("env | grep MERIDIAN | cut -d= -f1 | sort | tr '\\n' ' '");
        let names = "MERIDIAN_ATTEMPT_ID MERIDIAN_NEXT_HOME MERIDIAN_NEXT_TOKEN";
        assert_eq!(env, format!("echo: one\n{names}"));

        let outside = shown(&nested("x", "--cwd /"));
        assert!(
            outside.contains("outside this session's workspace"),
            "{outside}"
        );
        let link = home.work.path().join("link");
        std::os::unix::fs::symlink("/", &link).unwrap();
        let outside = shown(&nested("x", "--cwd link"));
        assert!(
            outside.contains("outside this session's workspace"),
            "{outside}"
        );
        let forged = shown(&format!("MERIDIAN_NEXT_TOKEN=p1.1.00 {}", nested("x", "")));
        assert!(forged.contains("token isn't one"), "{forged}");
        let other = shown("meridian spawn cancel p1");
        assert!(other.contains("isn't one of your spawns"), "{other}");

        // Three levels below a person, and no fourth.
        let agent = |run: &str| format!("--arg --run --arg \"{run}\"");
        let deepest = home.work.path().join("deepest.sh");
        std::fs::write(&deepest, nested("four", "") + " > deepest 2>&1").unwrap();
        let third = home.work.path().join("third.sh");
        std::fs::write(&third, nested("three", &agent("sh deepest.sh"))).unwrap();
        shown(&nested("two", &agent("sh third.sh")));
        let answer = home.work.path().join("deepest");
        let start = Instant::now();
        while std::fs::read(&answer).unwrap_or_default().is_empty() {
            assert!(start.elapsed() < LIMIT);
            std::thread::sleep(Duration::from_millis(20));
        }
        let answer = std::fs::read_to_string(answer).unwrap();
        assert!(answer.contains("deepest level"), "{answer}");
    }

    #[test]
    fn a_session_of_python_meridian_is_held_to_its_limits() {
        let home = Home::new();
        let namespace = std::fs::read_link("/proc/self/ns/pid").ok();
        let namespace = serde_json::json!(namespace);
        let run = |boundary: &str, depth: &str| {
            let boundary = boundary.replace("NS", &namespace.to_string());
            let mut command = home.command(&spawn("one", &[]));
            command.env("_MERIDIAN_CALLER_BOUNDARY", boundary);
            command.env("_MERIDIAN_DEPTH", depth);
            command.env("MERIDIAN_SPAWN_ID", "p7");
            command.env("MERIDIAN_PROJECT_DIR", home.work.path());
            let output = command.output().unwrap();
            text(&output.stdout) + &text(&output.stderr)
        };
        let free =
            r#"{"pid_namespace":NS,"primary":false,"sandbox":"danger-full-access","spawn":true}"#;
        assert_eq!(run(free, "1"), "p1");
        assert_eq!(home.show("p1").parent.as_deref(), Some("python/p7"));
        assert!(run(free, "3").contains("deepest level"));
        assert!(run(&free.replace("true", "false"), "1").contains("may not spawn"));
        assert!(run(&free.replace("danger-full-access", "read-only"), "1").contains("read-only"));
        assert!(run("{}", "1").contains("can't be read"));
        assert!(run("", "1").contains("can't be read"));
        assert!(run(free, "deep").contains("can't be read"));
        if cfg!(target_os = "linux") {
            let elsewhere = free.replace("NS", "\"pid:[1]\"");
            assert!(run(&elsewhere, "1").contains("inside its session's sandbox"));
        }
    }

    #[test]
    fn a_session_of_python_meridian_inside_a_spawn_is_held_to_both_limits() {
        let home = Home::new();
        let namespace = std::fs::read_link("/proc/self/ns/pid").ok();
        let inside = |sandbox: &str, may_spawn: bool| {
            let boundary = serde_json::json!({
                "pid_namespace": namespace, "primary": false, "sandbox": sandbox, "spawn": may_spawn,
            });
            let project = home.work.path().display();
            let session = format!(
                "_MERIDIAN_CALLER_BOUNDARY='{boundary}' MERIDIAN_SPAWN_ID=p7 MERIDIAN_PROJECT_DIR='{project}'"
            );
            let run = format!("{session} {}", nested("two", ""));
            let mut args = spawn("one", &["--run", &run]);
            args.remove(1);
            text(&home.output(&args).stdout)
        };
        let refused = inside("danger-full-access", false);
        assert!(refused.contains("may not spawn"), "{refused}");
        let refused = inside("read-only", true);
        assert!(refused.contains("read-only"), "{refused}");
        assert_eq!(inside("danger-full-access", true), "echo: one\np4");
        assert_eq!(home.end("p4").parent.as_deref(), Some("p3"));
    }

    fn count(home: &Home, handle: &str, fact: &str) -> usize {
        let journal = std::fs::read_to_string(home.journal(handle)).unwrap();
        journal.matches(&format!("\"type\":\"{fact}\"")).count()
    }

    #[test]
    fn a_spawn_cancelled_while_it_waits_to_continue_another_starts_nothing() {
        let home = Home::new();
        home.start("one", &["--linger-ms", "4000"]);
        home.wait_until("p1", |state| state.status == Status::Ok);
        // It waits for p1's CLI to close, and its own takes longer than that to be ended.
        let take_over = "meridian spawn --bg --continue p1 --prompt again; sleep 20";
        home.start("two", &["--run", take_over]);
        home.wait_until("p2", |state| !state.unfinished_text.is_empty());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!home.show("p1").ended, "too slow to show anything");
        home.run(&["spawn", "cancel", "p2"]);
        home.end("p1");
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(count(&home, "p1", "process.started"), 1);
        assert_eq!(home.show("p1").parent, None);
    }

    #[test]
    fn a_continued_spawn_cannot_leave_its_workspace_through_a_link() {
        let home = Home::new();
        let directory = home.work.path().join("sub");
        std::fs::create_dir(&directory).unwrap();
        let mut args = spawn("one", &[]);
        args.extend(["--cwd", "sub"]);
        home.run(&args);
        home.end("p1");
        std::fs::remove_dir(&directory).unwrap();
        std::os::unix::fs::symlink("/", &directory).unwrap();
        let again = ["spawn", "--bg", "--continue", "p1", "--prompt", "two"];
        let refusal = home.refusal(&again);
        assert!(refusal.contains("outside"), "{refusal}");
        let agents = "meridian spawn --bg --continue p1 --prompt two";
        let mut args = spawn("two", &["--run", agents]);
        args.remove(1);
        let answer = text(&home.output(&args).stdout);
        assert!(answer.contains("outside"), "{answer}");
        assert_eq!(count(&home, "p1", "process.started"), 1);
    }

    /// As on a full disk: nothing can be added to it.
    fn block(journal: &Path, blocked: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if blocked { 0o400 } else { 0o600 };
        std::fs::set_permissions(journal, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn an_assignment_whose_end_could_not_be_written_ends_once_it_can_be() {
        let home = Home::new();
        let child = nested("two", "--arg --hold-ms --arg 2000");
        home.start("one", &["--run", &child]);
        home.wait_until("p1", |state| state.status == Status::Waiting);
        block(&home.journal("p1"), true);
        assert_eq!(home.end("p2").status, Status::Ok);
        assert_eq!(home.show("p1").status, Status::Waiting);
        block(&home.journal("p1"), false);
        assert_eq!(home.end("p1").status, Status::Ok);
    }

    #[test]
    fn a_failed_write_after_a_process_ended_does_not_end_the_next_one() {
        let home = Home::new();
        let child = nested(
            "two",
            "--arg --hold-ms --arg 20000 --arg --linger-ms --arg 2000",
        );
        home.start("one", &["--run", &child, "--hold-ms", "20000"]);
        home.wait_until("p1", |state| state.unfinished_text.contains("p2"));
        home.wait_until("p2", |state| !state.unfinished_text.is_empty());
        let handle = "p1".to_owned();
        home.ask(Claim::Owner, None, ClientRequest::Cancel { handle });
        home.end("p1");
        block(&home.journal("p1"), true);
        assert_eq!(home.end("p2").status, Status::Cancelled);
        let again = ["spawn", "--continue", "p2", "--prompt", "again"];
        let report = home.run(&[&again[..], &["--arg", "--hold-ms", "--arg", "3000"]].concat());
        assert!(report.ends_with("again"), "{report}");
        home.end("p2");
        assert_eq!(count(&home, "p2", "process.ended"), 2);
        assert_eq!(home.show("p1").status, Status::Cancelling);
        block(&home.journal("p1"), false);
        home.wait_until("p1", |state| state.status == Status::Cancelled);
    }

    /// p1 has p2, which has p3, and all of them work.
    fn three_levels(home: &Home) {
        let agent = "--arg --hold-ms --arg 20000";
        let inner = home.work.path().join("inner.sh");
        std::fs::write(&inner, nested("three", agent)).unwrap();
        let second = nested("two", &format!("{agent} --arg --run --arg 'sh inner.sh'"));
        home.start("one", &["--hold-ms", "20000", "--run", &second]);
        let start = Instant::now();
        while !home.log("p3").exists() {
            assert!(start.elapsed() < LIMIT);
            std::thread::sleep(Duration::from_millis(20));
        }
        home.wait_until("p3", |state| !state.unfinished_text.is_empty());
    }

    #[test]
    fn a_cancel_covers_every_spawn_below_and_survives_the_daemon() {
        let home = Home::new();
        three_levels(&home);
        let state = home.show("p1");
        let cancel = ClientRequest::Cancel {
            handle: "p1".to_owned(),
        };
        // One CLI can't end yet, so the cancel can't be complete.
        signal("-STOP", home.shim("p3"));
        let answer = home.ask(Claim::Owner, None, cancel);
        assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
        home.kill_daemon();
        home.end("p1");
        home.end("p2");
        assert_eq!(home.show("p1").status, Status::Cancelling);
        signal("-CONT", home.shim("p3"));
        home.wait_until("p1", |state| state.status == Status::Cancelled);
        for handle in ["p1", "p2", "p3"] {
            let state = home.show(handle);
            assert_eq!(state.status, Status::Cancelled);
            assert!(state.ended && is_free(&home.log(handle)));
        }
        let refusal = home.refusal(&["message", "p1", "again"]);
        assert!(refusal.contains("was cancelled"), "{refusal}");
        let program = ["spawn", "--continue", "p1", "--prompt", "again"];
        home.run(&[&program[..], &["--arg", "--none", "--bg"]].concat());
        let woken = home.end("p1");
        assert_eq!(woken.status, Status::Ok);
        assert_eq!(woken.native_id, state.native_id);
        assert!(woken.report.contains("cut off"), "{}", woken.report);
    }

    #[test]
    fn a_cancel_is_completed_though_the_daemon_and_shims_are_killed_during_it() {
        let handles = ["p1", "p2", "p3"];
        for victims in [&["p2"][..], &["p1", "p3"], &handles] {
            let home = Home::new();
            three_levels(&home);
            let clis = handles.map(|handle| cli(&home.show(handle)));
            // Until it goes on, or is dead, the cancel can't be complete.
            let last = home.shim("p3");
            signal("-STOP", last);
            let handle = "p1".to_owned();
            let answer = home.ask(Claim::Owner, None, ClientRequest::Cancel { handle });
            assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
            home.kill_daemon();
            for victim in victims {
                // The cancel may have ended it already.
                let pid = home.shim(victim).to_string();
                Command::new("kill").args(["-9", &pid]).status().unwrap();
            }
            let status = home.show("p1").status;
            assert!(matches!(status, Status::Cancelling | Status::Cancelled));
            home.kill_daemon();
            if !victims.contains(&"p3") {
                assert_eq!(home.show("p1").status, Status::Cancelling);
                signal("-CONT", last);
            }
            home.wait_until("p1", |state| state.status == Status::Cancelled);
            for (handle, cli) in handles.into_iter().zip(clis) {
                let state = home.show(handle);
                assert_eq!(state.status, Status::Cancelled, "{victims:?}: {state:?}");
                assert!(state.ended && is_free(&home.log(handle)));
                assert!(!is_alive(cli), "{victims:?}: {handle}'s CLI still runs");
                assert_eq!(count(&home, handle, "process.started"), 1);
                assert_eq!(count(&home, handle, "process.ended"), 1);
            }
        }
    }

    #[test]
    fn an_assignment_waits_for_its_spawns_until_it_is_told_to_finish() {
        let home = Home::new();
        let child = nested("two", "--arg --hold-ms --arg 20000");
        home.start("one", &["--run", &child]);
        let state = home.wait_until("p1", |state| state.status == Status::Waiting);
        assert_eq!(state.waiting_for, ["p2"]);
        home.run(&["spawn", "done", "p1"]);
        let state = home.end("p1");
        assert_eq!(state.status, Status::Ok);
        assert!(state.report.starts_with("echo: one"), "{}", state.report);
        assert_eq!(home.end("p2").status, Status::Cancelled);

        let quick = nested("four", "");
        home.start("three", &["--run", &quick]);
        assert_eq!(home.end("p3").status, Status::Ok);
        assert_eq!(home.show("p4").status, Status::Ok);

        home.start("five", &["--background-ms", "300"]);
        let report = home.end("p5").report;
        assert_eq!(report, "echo: five\n\nthe background work is done");
    }

    #[test]
    fn what_a_killed_cli_left_running_is_named_to_the_person_and_the_agent() {
        let home = Home::new();
        let (handle, state) = home.start_execution("one", "20000", &["--leave-tool"]);
        kill(cli(&state));
        let state = home.end(&handle);
        assert_eq!(state.status, Status::Failed);
        assert_eq!(state.exit_signal, Some(9));
        assert!(state.reason.unwrap().contains("out of memory"));
        let tool = match &state.leftovers[..] {
            [tool] => format!("{} (PID {})", tool.name, tool.pid),
            // macOS hides the environment of its own programs, by which a tool is found.
            [] if cfg!(target_os = "macos") => {
                assert!(state.leftovers_may_be_incomplete);
                "may still run".to_owned()
            }
            other => panic!("{other:?}"),
        };
        let shown = home.run(&["spawn", "show", &handle]);
        assert!(shown.contains(&tool), "{shown}");
        assert!(
            shown.contains("Unfinished, not its answer:\necho: one"),
            "{shown}"
        );
        let again = [
            "spawn",
            "--continue",
            &handle,
            "--prompt",
            "two",
            "--arg",
            "--none",
        ];
        let report = home.run(&again);
        assert!(
            report.contains(&tool) && report.contains("echo: one"),
            "{report}"
        );
        if let [tool] = &state.leftovers[..] {
            kill(tool.pid);
        }
    }

    fn cli(state: &ThreadState) -> u32 {
        let native_id = state.native_id.as_ref().unwrap();
        native_id.strip_prefix("fake-").unwrap().parse().unwrap()
    }

    fn is_alive(pid: u32) -> bool {
        let asked = Command::new("kill").args(["-0", &pid.to_string()]).output();
        asked.unwrap().status.success()
    }

    fn signal(name: &str, pid: u32) {
        let sent = Command::new("kill").args([name, &pid.to_string()]).status();
        assert!(sent.unwrap().success());
    }

    #[test]
    fn a_reply_longer_than_a_line_on_the_wire_is_cut_and_says_where_all_of_it_is() {
        const LENGTH: usize = 5_000_000;
        let home = Home::new();
        let write = format!("head -c {LENGTH} /dev/zero | tr '\\0' a");
        let handle = home.start("one", &["--run", &write, "--hold-ms", "3000"]);
        let long = |state: &ThreadState| state.unfinished_text.len() > 1 << 20;
        let state = home.wait_until(&handle, long);
        assert_eq!(state.status, Status::Running);
        assert!(state.unfinished_text.contains("[Cut here."));
        // It gets the end of the execution as well, which has all of the text once more.
        let (succeeded, seen) = Attached::new(&home, &handle).finish();
        assert!(succeeded && seen.contains("aaaa"), "{} bytes", seen.len());

        let report = home.run(&["spawn", "wait", &handle]);
        let (_, whole) = report.rsplit_once("bytes are in ").unwrap();
        let whole = std::fs::read(whole.trim_end_matches(']')).unwrap();
        assert_eq!(whole.iter().filter(|it| **it == b'a').count(), LENGTH);
        assert!(report.len() < 2 << 20);
    }
}
