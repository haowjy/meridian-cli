//! Spawns of a fake agent through the command line, with daemons, shims and CLIs killed under them.

#[path = "support/home.rs"]
mod home;

use home::{Home, LIMIT, kill, kill_all, output_of, text};
use meridian::ShimLock;
use meridian::config::load::resolve_project_identity;
use meridian::limits::Claim;
use meridian::transport::{self, ClientStream, Connection};
use meridian::wire::{
    Accepted, ClientRequest, ClientResponse, LogEvent, LogLine, NewSpawn, SpawnFrom, SpawnRequest,
    Status, Task, ThreadState,
};
use meridian_engine::adapter::HarnessKind;
use meridian_engine::events::HarnessEvent;
use meridian_engine::{AttemptFile, CleanupOutcome, cleanup_record, read_attempt};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_fake_agent");

impl Home {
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

    fn message(&self, handle: &str, words: &str) -> Accepted {
        serde_json::from_str(&self.run(&["message", handle, words, "--json"])).unwrap()
    }

    /// Once it has begun to work.
    fn begun(&self, handle: &str) -> ThreadState {
        wait_for(|| self.log(handle).exists());
        self.wait_until(handle, |state| !state.unfinished_text.is_empty())
    }

    /// What such an agent has said by its end.
    fn report(&self, prompt: &str, agent: &[&str]) -> String {
        let mut args = spawn(prompt, agent);
        args.retain(|arg| *arg != "--bg");
        text(&self.output(&args).stdout)
    }

    /// How often this kind of fact is in its journal, whose every line has to be whole.
    fn count(&self, handle: &str, fact: &str) -> usize {
        let journal = std::fs::read_to_string(self.journal(handle)).unwrap();
        let lines = journal.lines().map(serde_json::from_str);
        let lines: Vec<serde_json::Value> = lines.map(Result::unwrap).collect();
        let facts = lines.iter().flat_map(|it| it["facts"].as_array().unwrap());
        facts.filter(|it| it["type"] == fact).count()
    }

    /// Its first one. Known by its start as well, since Windows soon gives a PID to another program.
    fn has_running_cli(&self, handle: &str) -> bool {
        let Ok(AttemptFile::Started(record)) =
            read_attempt(&self.log(handle).with_extension("pid"))
        else {
            panic!("{handle} never started one");
        };
        match cleanup_record(&record, LIMIT) {
            Ok(CleanupOutcome::Clean { cli_was_alive, .. }) => cli_was_alive,
            other => panic!("{other:?}"),
        }
    }

    fn cancel(&self, handle: &str) {
        let handle = handle.to_owned();
        let answer = self.ask(
            Claim::Owner,
            None,
            ClientRequest::Cancel {
                handle,
                give_up: false,
            },
        );
        assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
    }

    /// Only while no daemon runs. Returns where it was.
    fn delete_index(&self) -> PathBuf {
        let files = std::fs::read_dir(self.state()).unwrap();
        let mut files = files.map(|it| it.unwrap().path());
        let index = files.find(|it| it.extension().is_some_and(|it| it == "sqlite3"));
        let index = index.expect("a daemon has run");
        for suffix in ["-wal", "-shm"] {
            let mut file = index.clone().into_os_string();
            file.push(suffix);
            let _ = std::fs::remove_file(file);
        }
        std::fs::remove_file(&index).unwrap();
        index
    }
}

fn spawn<'a>(prompt: &'a str, agent: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["spawn", "--bg", "--harness", "fake", "--program", AGENT];
    args.extend(["--prompt", prompt]);
    args.extend(agent.iter().flat_map(|arg| ["--arg", arg]));
    args
}

/// The same as an agent's own command, for `--run-meridian`.
fn nested(prompt: &str, agent: &[&str]) -> String {
    json(&spawn(prompt, agent))
}

fn json(args: &[&str]) -> String {
    serde_json::to_string(args).unwrap()
}

fn is_free(log: &Path) -> bool {
    ShimLock::is_free(log).unwrap()
}

fn wait_for(mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn cli(state: &ThreadState) -> u32 {
    let native_id = state.native_id.as_ref().unwrap();
    native_id.strip_prefix("fake-").unwrap().parse().unwrap()
}

/// Nothing can be written to it meanwhile, as on a full disk.
struct Blocked {
    file: PathBuf,
    before: std::fs::Permissions,
}

impl Blocked {
    fn new(file: PathBuf) -> Self {
        let before = std::fs::metadata(&file).unwrap().permissions();
        let mut blocked = before.clone();
        blocked.set_readonly(true);
        std::fs::set_permissions(&file, blocked).unwrap();
        Self { file, before }
    }

    fn release(self) {
        std::fs::set_permissions(self.file, self.before).unwrap();
    }
}

/// The test itself as the shim of a spawn's first process, which lets it stop between any two steps.
/// It goes on with the log and conversation of a real one.
struct ShimByHand {
    place: transport::Home,
    hello: serde_json::Value,
    lock: ShimLock,
    lines: usize,
    runtime: tokio::runtime::Runtime,
    daemon: Option<Connection<ClientStream>>,
}

impl ShimByHand {
    /// Kills the daemon and the real shim. It isn't connected yet.
    fn take_over(home: &Home, handle: &str, build: &str, commands: &[&str]) -> Self {
        kill_all(&[home.daemon(), home.shim(handle)]);
        let log = home.log(handle);
        let start = Instant::now();
        let lock = loop {
            if let Some(lock) = ShimLock::try_acquire(&log).unwrap() {
                break lock;
            }
            assert!(start.elapsed() < LIMIT);
            std::thread::sleep(Duration::from_millis(20));
        };
        let place = transport::Home::open(home.root.path()).unwrap();
        let key = transport::DaemonKey::load(&place, &[]).unwrap();
        let hello = serde_json::json!({"shim": {
            "thread_handle": handle,
            "proc_num": 1,
            "shim_key": key.shim_key(handle, 1),
            "build": build,
            "commands": commands,
        }});
        let mut runtime = tokio::runtime::Builder::new_current_thread();
        Self {
            place,
            hello,
            lock,
            lines: std::fs::read_to_string(log).unwrap().lines().count(),
            runtime: runtime.enable_all().build().unwrap(),
            daemon: None,
        }
    }

    /// To the daemon that runs now.
    fn connect(&mut self) {
        let daemon = self.runtime.block_on(self.place.connect()).unwrap();
        self.daemon = Some(daemon);
        self.send(&self.hello.clone());
        assert!(self.receive()["build"].is_string());
    }

    fn send(&mut self, message: &serde_json::Value) {
        let daemon = self.daemon.as_mut().unwrap();
        self.runtime.block_on(daemon.send(message)).unwrap();
    }

    fn receive(&mut self) -> serde_json::Value {
        let daemon = self.daemon.as_mut().unwrap();
        let received = async { tokio::time::timeout(LIMIT, daemon.receive()).await };
        let received = self.runtime.block_on(received).expect("in time");
        received.unwrap().unwrap()
    }

    fn write(&mut self, event: serde_json::Value) {
        self.lines += 1;
        let line = serde_json::json!({"line": self.lines, "ts_ms": 0, "event": event});
        writeln!(self.lock.file(), "{line}").unwrap();
    }

    /// The daemon reads the log only when it is told to.
    fn notify(&mut self) {
        self.send(&serde_json::json!({"notify": "log"}));
    }

    fn write_taken(&mut self, command: &serde_json::Value) {
        self.write(serde_json::json!({
            "type": "command.taken", "id": command["id"], "seq": command["seq"],
        }));
    }

    /// The next command, once the log says that it is taken.
    fn take(&mut self) -> serde_json::Value {
        let command = self.receive();
        self.write_taken(&command);
        command["kind"].clone()
    }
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
    let state = home.wait_until(&handle, |state| !state.permissions.is_empty());
    let allow = format!("/allow {}", state.permissions[0].id);
    let mut late = Attached::new(&home, &handle);
    late.wait_for(&allow);
    home.kill_daemon();
    // The request came in the middle of the execution, after text that is saved nowhere but in the log.
    let state = home.show(&handle);
    assert_eq!(state.unfinished_text, "echo: one");
    assert_eq!(state.permissions.len(), 1);
    let mut later = Attached::new(&home, &handle);
    later.wait_for(&allow);
    late.type_line(&allow);
    for attached in [late, later] {
        let (succeeded, seen) = attached.finish();
        assert!(succeeded, "{seen}");
        for part in ["echo: one", &allow, " [allowed]"] {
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
    let request = asked["permissions"][0]["id"].as_str().unwrap();
    let allow = ClientRequest::Answer {
        handle: handle.clone(),
        request_id: request.to_owned(),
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
    wait_for(|| taken() == 3);
    let commands = ["message", "answer", "close"];
    let mut shim = ShimByHand::take_over(&home, &handle, "0.0.0-older", &commands);
    let three = queue("three");
    shim.connect();
    let command = shim.take();
    assert_eq!(command["type"], "message");
    assert_eq!(command["text"], "three", "the other was taken already");
    let state = home.show(&handle);
    assert_eq!(state.status, Status::Running);
    assert_eq!(state.permissions.len(), 1);

    let allow = ClientRequest::Answer {
        handle: handle.clone(),
        request_id: state.permissions[0].id.clone(),
        allow: true,
        message: None,
    };
    let answered = home.ask(Claim::Owner, None, allow);
    assert!(matches!(answered, ClientResponse::Done), "{answered:?}");
    let command = shim.take();
    assert_eq!(command["type"], "answer");
    assert_eq!(command["request_id"], "ask-1");
    let allowed =
        serde_json::json!({"type": "permission.closed", "id": "ask-1", "decision": "allow"});
    shim.write(allowed);
    shim.write(serde_json::json!({"type": "execution.completed", "text": "one, allowed"}));
    for (id, text) in [(&two, "the second"), (&three, "the third")] {
        shim.write(serde_json::json!({"type": "message.sending", "id": id}));
        shim.write(serde_json::json!({"type": "execution.started", "message_ids": [id]}));
        shim.write(serde_json::json!({"type": "execution.completed", "text": text}));
    }
    shim.notify();
    assert_eq!(shim.receive()["kind"]["type"], "close");
    shim.write(serde_json::json!({"type": "harness.exited", "code": 0, "killed": 0}));
    drop(shim);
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
        ClientRequest::Spawn(SpawnRequest {
            task: Task {
                prompt: prompt.to_owned(),
                ..Task::default()
            },
            from: SpawnFrom::New(NewSpawn {
                harness: Some(HarnessKind::Fake),
                program: Some(AGENT.into()),
                system_prompt: Some("Be brief.".to_owned()),
                caller_dir: Some(home.work.path().into()),
                ..NewSpawn::default()
            }),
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
    let inputs = home.project().join("inputs");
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
    kill_all(&[home.daemon(), home.shim(&handle)]);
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
    kill_all(&[home.daemon(), home.shim(&handle)]);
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
    let output = output_of(message);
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

#[test]
fn an_interrupt_stops_one_execution_though_the_daemon_or_the_shim_is_killed_during_it() {
    for kills_shim in [false, true] {
        let home = Home::new();
        let (handle, _) = home.start_execution("one", "20000", &["--interrupt-ms", "1500"]);
        let queued = home.run(&["message", &handle, "two", "--may-join=false", "--json"]);
        let queued: Accepted = serde_json::from_str(&queued).unwrap();
        let interrupt = |key| {
            let handle = handle.clone();
            let answer = home.ask(Claim::Owner, Some(key), ClientRequest::Interrupt { handle });
            assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
        };
        interrupt("first");
        // The start, both messages and the interrupt, which the CLI is slow to follow.
        let log = || std::fs::read_to_string(home.log(&handle)).unwrap();
        wait_for(|| log().matches("command.taken").count() == 4);
        assert!(!log().contains("execution.cancelled"), "too slow");
        let daemon = home.daemon();
        if kills_shim {
            kill(home.shim(&handle));
        }
        kill(daemon);
        if kills_shim {
            let state = home.end(&handle);
            assert_eq!(state.status, Status::Failed, "{state:?}");
            assert_eq!(state.unfinished_text, "echo: one");
            assert_eq!(state.undelivered.len(), 1);
            assert_eq!(state.undelivered[0].message, queued.message);
            assert!(!state.undelivered[0].unknown, "it never left the shim");
        } else {
            assert_eq!(home.show(&handle).unfinished_text, "echo: one");
            // Whoever asked may have been cut off, and asks the next daemon the same again.
            interrupt("first");
            let next = |state: &ThreadState| state.unfinished_text == "echo: two";
            home.wait_until(&handle, next);
            assert_eq!(log().matches("command.taken").count(), 4);
            assert_eq!(log().matches("execution.cancelled").count(), 1);
            interrupt("second");
            let state = home.end(&handle);
            assert_eq!(state.status, Status::Cancelled, "{state:?}");
            assert_eq!(state.reason.as_deref(), Some("interrupted"));
            let sending = format!(
                "{{\"type\":\"message.sending\",\"id\":\"{}\"}}",
                queued.message
            );
            assert_eq!(log().matches(&sending).count(), 1);
        }
        let interrupts = if kills_shim { 1 } else { 2 };
        assert_eq!(home.count(&handle, "command"), interrupts);
        assert_eq!(home.count(&handle, "process.started"), 1);
        assert_eq!(home.count(&handle, "assignment.ended"), 1);
    }
}

#[test]
fn an_interrupt_no_shim_took_is_sent_again_by_the_next_daemon() {
    let home = Home::new();
    let (handle, _) = home.start_execution("one", "20000", &[]);
    let mut shim = ShimByHand::take_over(&home, &handle, "test", meridian::wire::COMMANDS);
    home.show(&handle);
    shim.connect();
    let interrupt = ClientRequest::Interrupt {
        handle: handle.clone(),
    };
    let answer = home.ask(Claim::Owner, None, interrupt);
    assert!(matches!(answer, ClientResponse::Done), "{answer:?}");
    let sent = shim.receive();
    assert_eq!(sent["kind"]["type"], "interrupt");
    home.kill_daemon();
    assert_eq!(home.show(&handle).status, Status::Running);
    shim.connect();
    assert_eq!(shim.receive(), sent);
    shim.write_taken(&sent);
    let (id, text) = (&sent["id"], "echo: one");
    shim.write(
        serde_json::json!({"type": "execution.cancelled", "interrupt_id": id, "text": text}),
    );
    home.kill_daemon();
    home.show(&handle);
    shim.connect();
    // It has read of the interrupt, and there is nothing after it.
    assert_eq!(shim.take()["type"], "close");
    drop(shim);
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Cancelled, "{state:?}");
    assert_eq!(state.reason.as_deref(), Some("interrupted"));
    assert_eq!(home.count(&handle, "command"), 1);
}

#[test]
fn a_cancel_wins_over_a_message_sent_but_not_yet_taken() {
    for (is_taken, daemon_dies) in [(false, false), (false, true), (true, false), (true, true)] {
        let home = Home::new();
        let (handle, _) = home.start_execution("one", "20000", &[]);
        let mut shim = ShimByHand::take_over(&home, &handle, "test", meridian::wire::COMMANDS);
        let message = home.message(&handle, "two").message;
        shim.connect();
        let sent = shim.receive();
        assert_eq!(sent["kind"]["type"], "message");
        home.cancel(&handle);
        if daemon_dies {
            home.kill_daemon();
            assert_eq!(home.show(&handle).status, Status::Cancelling);
            shim.connect();
        }
        if is_taken {
            // It was on its way to the CLI when the cancel came, and the first reply ended well.
            shim.write_taken(&sent);
            shim.write(serde_json::json!({"type": "execution.completed", "text": "echo: one"}));
            shim.write(serde_json::json!({"type": "message.sending", "id": message}));
        }
        assert_eq!(
            shim.take()["type"],
            "close",
            "nothing is sent after a cancel"
        );
        drop(shim);
        let state = home.end(&handle);
        let case = format!("taken: {is_taken}, daemon killed: {daemon_dies}: {state:?}");
        assert_eq!(state.status, Status::Cancelled, "{case}");
        assert_eq!(state.report, if is_taken { "echo: one" } else { "" });
        assert_eq!(state.undelivered.len(), 1, "{case}");
        assert_eq!(state.undelivered[0].message, message);
        assert_eq!(state.undelivered[0].unknown, is_taken, "{case}");
        assert_eq!(home.count(&handle, "cancel.requested"), 1);
        assert_eq!(home.count(&handle, "cancel.completed"), 1);
        assert_eq!(home.count(&handle, "process.started"), 1);
    }
}

#[test]
fn a_daemon_killed_between_an_answer_and_the_line_that_names_it_saves_it_once() {
    for is_half in [false, true] {
        let home = Home::new();
        let (handle, _) = home.start_execution("one", "1000", &[]);
        let answers = home.threads().join(&handle).join("answers");
        let answer = answers.join("1-1.md");
        // The answer is a file of its own, so it is written, and then the daemon gets no further.
        let journal = Blocked::new(home.journal(&handle));
        wait_for(|| answer.exists());
        home.kill_daemon();
        assert_eq!(home.count(&handle, "answer.saved"), 0, "too late");
        if is_half {
            // As if it was killed a moment earlier.
            std::fs::remove_file(&answer).unwrap();
            std::fs::write(answers.join("1-1.md.tmp"), "ech").unwrap();
        }
        journal.release();
        let state = home.end(&handle);
        assert_eq!(state.status, Status::Ok, "{state:?}");
        assert_eq!(state.report, "echo: one");
        assert_eq!(home.count(&handle, "answer.saved"), 1);
        assert_eq!(home.count(&handle, "assignment.ended"), 1);
        let files = std::fs::read_dir(&answers).unwrap();
        let files: Vec<_> = files.map(|it| it.unwrap().path()).collect();
        assert_eq!(files, [answer]);
    }
}

#[test]
fn a_cancel_half_written_never_was_and_a_whole_one_is_carried_out() {
    let home = Home::new();
    let child = nested("two", &["--hold-ms", "20000"]);
    home.start("one", &["--run-meridian", &child, "--hold-ms", "20000"]);
    home.begun("p2");
    let line = serde_json::json!({
        "ts_ms": 1, "facts": [{"type": "cancel.requested", "covers": [["p1", 1], ["p2", 1]]}],
    });
    let line = format!("{line}\n");
    for length in [1, line.len() / 2, line.len() - 1, line.len()] {
        home.kill_daemon();
        let mut journal = std::fs::OpenOptions::new();
        let mut journal = journal.append(true).open(home.journal("p1")).unwrap();
        journal.write_all(&line.as_bytes()[..length]).unwrap();
        if length < line.len() {
            for handle in ["p1", "p2"] {
                assert_eq!(home.show(handle).status, Status::Running, "{length} bytes");
            }
            assert_eq!(home.count("p1", "cancel.requested"), 0);
        }
    }
    home.wait_until("p1", |state| state.status == Status::Cancelled);
    for handle in ["p1", "p2"] {
        let state = home.show(handle);
        assert_eq!(state.status, Status::Cancelled);
        assert!(state.ended && is_free(&home.log(handle)));
        assert_eq!(home.count(handle, "process.ended"), 1);
    }
    assert_eq!(home.count("p1", "cancel.requested"), 1);
    assert_eq!(home.count("p1", "cancel.completed"), 1);
}

/// Wherever the kill falls: before the request arrives, around the write, or right after it.
#[test]
fn a_cancel_asked_for_as_the_daemon_is_killed_happens_once() {
    let home = Home::new();
    for delay in [Some(0), Some(4), Some(8), Some(12), None] {
        let (handle, _) = home.start_execution("one", "20000", &[]);
        let daemon = home.daemon();
        let mut cancel = home.command(&["spawn", "cancel", &handle]);
        let cancel = cancel.spawn().unwrap();
        match delay {
            Some(delay) => std::thread::sleep(Duration::from_millis(delay)),
            None => wait_for(|| home.count(&handle, "cancel.requested") == 1),
        }
        kill(daemon);
        assert!(output_of(cancel).status.success(), "after {delay:?} ms");
        let state = home.end(&handle);
        assert_eq!(
            state.status,
            Status::Cancelled,
            "after {delay:?} ms: {state:?}"
        );
        assert_eq!(home.count(&handle, "cancel.requested"), 1);
        assert_eq!(home.count(&handle, "process.ended"), 1);
    }
}

#[test]
fn without_its_key_no_daemon_starts_while_a_thread_is_open() {
    let home = Home::new();
    let (handle, before) = home.start_execution("one", "8000", &[]);
    let key = home.root.path().join("secrets").join("daemon.key");
    let kept = home.root.path().join("kept");
    home.kill_daemon();
    std::fs::rename(&key, &kept).unwrap();
    let mut daemon = home.command(&["daemon"]);
    let mut daemon = daemon.stderr(Stdio::piped()).spawn().unwrap();
    // One that does start goes on until it is told to stop.
    wait_for(|| daemon.try_wait().unwrap().is_some());
    let refusal = output_of(daemon);
    assert_eq!(refusal.status.code(), Some(1));
    let refusal = text(&refusal.stderr);
    assert!(refusal.contains("key is missing"), "{refusal}");
    assert!(refusal.contains(&format!("runs in {handle} ")), "{refusal}");
    assert!(!key.exists(), "a new key locks the running shim out");
    std::fs::rename(&kept, &key).unwrap();
    assert_eq!(home.show(&handle).native_id, before.native_id);
    // Its shim is let in again.
    assert!(home.message(&handle, "more").joined);
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Ok, "{state:?}");
    assert_eq!(state.report, "echo: one + more");
}

/// Wherever the daemon that moves it is killed: each round begins with what such a kill leaves.
#[test]
fn a_home_of_an_earlier_build_keeps_its_key_and_what_runs() {
    let home = Home::new();
    let (handle, _) = home.start_execution("one", "600000", &[]);
    let at = |path: &str| home.root.path().join(path);
    let (before, now) = (at("run/key"), at("secrets/daemon.key"));
    let key = std::fs::read(&now).unwrap();
    for step in ["nothing", "the version", "the directory", "the move"] {
        home.kill_daemon();
        // The running shim soon starts a daemon, which waits for this.
        let lock = loop {
            if let Some(lock) = ShimLock::try_acquire(&at("run/daemon.lock")).unwrap() {
                break lock;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        if step != "the move" {
            std::fs::rename(&now, &before).unwrap();
        }
        if matches!(step, "nothing" | "the version") {
            std::fs::remove_dir(at("secrets")).unwrap();
        }
        if step == "nothing" {
            std::fs::write(at("state/state-version"), "1").unwrap();
        }
        drop(lock);
        let state = home.show(&handle);
        assert_eq!(state.status, Status::Running, "after {step}: {state:?}");
        assert!(std::fs::read(&now).unwrap() == key, "after {step}");
        assert!(!before.exists(), "after {step}");
        // An earlier build starts on nothing above its own, or it would make a second key.
        let version = std::fs::read_to_string(at("state/state-version")).unwrap();
        assert!(version.parse::<u32>().unwrap() > 1, "after {step}");
        // Only its shim can take this, once it is let in.
        let taken = || {
            let log = std::fs::read_to_string(home.log(&handle)).unwrap();
            log.matches(r#""command.taken""#).count()
        };
        let taken_before = taken();
        assert!(home.message(&handle, step).joined, "after {step}");
        wait_for(|| taken() > taken_before);
    }
    home.run(&["spawn", "cancel", &handle]);
    assert_eq!(home.end(&handle).status, Status::Cancelled);
}

#[test]
fn of_two_keys_that_differ_neither_is_lost() {
    let root = tempfile::tempdir().unwrap();
    let home = transport::Home::open(root.path()).unwrap();
    let load = || transport::DaemonKey::load(&home, &[]).map(|it| it.token("p1", 1));
    let token = load().unwrap();
    let (before, now) = (home.run("key"), home.root.join("secrets/daemon.key"));
    std::fs::copy(&now, &before).unwrap();
    assert_eq!(load().unwrap(), token);
    assert!(!before.exists(), "a copy stays where agents read it");
    std::fs::write(&before, [7; 32]).unwrap();
    let refusal = load().unwrap_err().to_string();
    assert!(refusal.contains("isn't the key in"), "{refusal}");
    assert_eq!(std::fs::read(&before).unwrap(), [7; 32]);
    std::fs::remove_file(&before).unwrap();
    assert_eq!(load().unwrap(), token);
}

#[test]
fn an_agents_own_spawns_stay_within_its_limits() {
    let home = Home::new();
    let mut args = spawn("one", &["--show-env"]);
    args.retain(|arg| *arg != "--bg");
    let mut command = home.command(&args);
    command.env("MERIDIAN_SPAWN_ID", "p99");
    command.env("_MERIDIAN_DEPTH", "0");
    command.env("MERIDIAN_SECRET_KEY", "hush");
    let env = text(&command.output().unwrap().stdout);
    let names = match cfg!(target_os = "linux") {
        true => {
            "MERIDIAN_ATTEMPT_ID MERIDIAN_NEXT_HOME MERIDIAN_NEXT_PID_NAMESPACE MERIDIAN_NEXT_TOKEN"
        }
        false => "MERIDIAN_ATTEMPT_ID MERIDIAN_NEXT_HOME MERIDIAN_NEXT_TOKEN",
    };
    assert_eq!(env, format!("echo: one\n{names}"));

    // Its own shell gets everywhere, and so may what it starts.
    let elsewhere = tempfile::tempdir().unwrap();
    let elsewhere = elsewhere.path().canonicalize().unwrap();
    let place = ["--task-dir", elsewhere.to_str().unwrap()];
    let child = [&spawn("x", &[])[..], &place].concat();
    home.report("one", &["--run-meridian", &json(&child)]);
    assert_eq!(home.end("p3").task_dir, Some(elsewhere));
    let (forged, token) = (nested("x", &[]), "MERIDIAN_NEXT_TOKEN=p1.1.00");
    let forged = home.report("one", &["--run-meridian", &forged, "--set-env", token]);
    assert!(forged.contains("token isn't one"), "{forged}");
    let other = json(&["spawn", "cancel", "p1"]);
    let other = home.report("one", &["--run-meridian", &other]);
    assert!(other.contains("isn't one of your spawns"), "{other}");

    // Three levels below a person, and no fourth.
    let third = nested("three", &["--run-meridian", &nested("four", &[])]);
    let second = nested("two", &["--run-meridian", &third]);
    home.report("one", &["--run-meridian", &second]);
    let third = home.end("p8");
    assert_eq!(third.parent.as_deref(), Some("p7"));
    assert!(third.report.contains("deepest level"), "{third:?}");
}

/// A checkout with a linked worktree beside it, and another repository.
#[cfg(unix)]
fn three_trees(home: &Home) -> [PathBuf; 3] {
    let work = home.work.path().canonicalize().unwrap();
    let [main, tree, other] = ["main", "tree", "other"].map(|it| work.join(it));
    for repository in [&main, &other] {
        std::fs::create_dir_all(repository).unwrap();
        git(repository, &["init", "-q"]);
        git(repository, &["commit", "-qm", "x", "--allow-empty"]);
    }
    git(&main, &["worktree", "add", "-q", "../tree"]);
    [main, tree, other]
}

#[cfg(unix)]
fn git(directory: &Path, args: &[&str]) {
    let who = ["-c", "user.name=a", "-c", "user.email=a@example.invalid"];
    let mut git = std::process::Command::new("git");
    let done = git.args(who).args(args).current_dir(directory).status();
    assert!(done.unwrap().success(), "{args:?}");
}

#[cfg(unix)]
#[test]
fn a_cli_starts_in_the_project_wherever_its_agent_works() {
    let home = Home::new();
    let [main, tree, other] = three_trees(&home);
    std::fs::write(tree.join("AGENTS.md"), "Say please.").unwrap();
    let places = |handle: &str| {
        let state = home.end(handle);
        assert_eq!(state.status, Status::Ok, "{state:?}");
        assert_eq!(state.project_root.as_ref(), Some(&main), "{handle}");
        assert_eq!(state.cwd.as_ref(), Some(&main), "{handle}");
        (state.task_dir.unwrap(), state.report)
    };
    let recipe = |handle: &str| {
        let mut threads = home.every_thread().into_iter();
        let thread = threads.find(|it| it.ends_with(handle)).unwrap();
        let journal = std::fs::read_to_string(thread.join("journal.jsonl")).unwrap();
        let told = journal.rsplit_once("\"system_prompt\":\"").unwrap().1;
        let hash = told.split('"').next().unwrap().to_owned();
        let inputs = thread.join("../../inputs");
        (std::fs::read_to_string(inputs.join(&hash)).unwrap(), hash)
    };

    // It says nothing of where, and its own shell stands in the main checkout.
    let child = nested("two", &["--run-shell", "pwd"]);
    let agent = ["--run-shell", "pwd", "--run-meridian", &child];
    home.run_in(&tree, &spawn("one", &agent));
    let (place, report) = places("p1");
    assert_eq!(place, tree);
    assert!(report.contains(main.to_str().unwrap()), "{report}");
    assert_eq!(places("p2").0, tree);
    let (told, hash) = recipe("p1");
    for part in [
        format!("Your task directory is {}\n", tree.display()),
        format!("They start in {}\n", main.display()),
        "`AGENTS.md` or `CLAUDE.md`".to_owned(),
    ] {
        assert!(told.contains(&part), "{told}");
    }
    assert!(!told.contains("Say please."), "{told}");

    // Who goes on with it, or forks it, stands somewhere else.
    for how in ["--continue", "--fork"] {
        let handle = home.run_in(&other, &["spawn", "--bg", how, "p1", "--prompt", "x"]);
        let handle = &*handle;
        assert_eq!(places(handle).0, tree, "{handle}");
        assert_eq!(recipe(handle).1, hash, "{handle} would lose its cache");
    }

    let there = ["--task-dir", "../other"];
    let last = home.run_in(&main, &[&spawn("last", &[])[..], &there].concat());
    assert_eq!(places(&last).0, other);
    let shown = home.run_in(&main, &["spawn", "show", &last]);
    for (label, place) in [("Works in", &other), ("Its CLI starts in", &main)] {
        let line = shown.lines().find(|it| it.contains(label));
        let line = line.unwrap_or_else(|| panic!("no {label}: {shown}"));
        assert!(line.contains(place.to_str().unwrap()), "{line}");
    }

    std::fs::write(main.join("file"), "").unwrap();
    for (name, why) in [
        ("main/file", "isn't a directory"),
        ("main/gone", "can't be found"),
    ] {
        let refusal = home.refusal(&[
            "spawn",
            "--harness",
            "fake",
            "--prompt",
            "x",
            "--task-dir",
            name,
        ]);
        assert!(refusal.contains(why) && refusal.contains(name), "{refusal}");
    }
}

/// By its parents alone the daemon knows it for an agent's, and would otherwise take it for the person.
#[test]
fn an_agents_command_without_its_token_is_refused() {
    let home = Home::new();
    let unset = match cfg!(windows) {
        true => "set MERIDIAN_NEXT_TOKEN=&",
        false => "unset MERIDIAN_NEXT_TOKEN;",
    };
    let start = format!("{unset} meridian spawn --bg --harness fake --prompt two --json");
    let refused = home.report("one", &["--run-shell", &start]);
    assert!(refused.contains("\"code\":\"token_missing\""), "{refused}");
    assert!(!home.journal("p2").exists());
    let journal = std::fs::read_to_string(home.journal("p1")).unwrap();
    assert!(journal.contains("runs inside p1"), "{journal}");
}

/// What Python Meridian says of a session that may do everything.
fn python_boundary() -> serde_json::Value {
    let namespace = std::fs::read_link("/proc/self/ns/pid").ok();
    serde_json::json!({
        "pid_namespace": namespace, "primary": false, "sandbox": "danger-full-access", "spawn": true,
    })
}

#[test]
fn a_session_of_python_meridian_is_held_to_its_limits() {
    let home = Home::new();
    let start = spawn("one", &[]);
    // One that is held to a sandbox names no program, and this is refused before the fake one is looked for.
    let plain = ["spawn", "--bg", "--harness", "fake", "--prompt", "one"];
    let run_as = |start: &[&str], boundary: &str, depth: &str| {
        let mut command = home.command(start);
        command.env("_MERIDIAN_CALLER_BOUNDARY", boundary);
        command.env("_MERIDIAN_DEPTH", depth);
        command.env("MERIDIAN_SPAWN_ID", "p7");
        command.env("MERIDIAN_PROJECT_DIR", home.work.path());
        let output = command.output().unwrap();
        text(&output.stdout) + &text(&output.stderr)
    };
    let run = |boundary: &str, depth: &str| run_as(&start, boundary, depth);
    let free = python_boundary().to_string();
    let with = |name: &str, value: serde_json::Value| {
        let mut boundary = python_boundary();
        boundary[name] = value;
        run_as(&plain, &boundary.to_string(), "1")
    };
    assert_eq!(run(&free, "1"), "p1");
    assert_eq!(home.show("p1").parent.as_deref(), Some("python/p7"));
    assert!(run(&free, "3").contains("deepest level"));
    assert!(with("spawn", false.into()).contains("may not spawn"));
    assert!(with("sandbox", "read-only".into()).contains("read-only"));
    assert!(run("{}", "1").contains("can't be read"));
    assert!(run("", "1").contains("can't be read"));
    assert!(run(&free, "deep").contains("can't be read"));
    if cfg!(target_os = "linux") {
        let elsewhere = with("pid_namespace", "pid:[1]".into());
        assert!(elsewhere.contains("inside its session's sandbox"));
    }
}

/// Its commands can run anywhere, also in another project.
#[test]
fn a_session_of_python_meridian_starts_spawns_where_it_was_told_that_it_works() {
    let home = Home::new();
    let work = home.work.path().canonicalize().unwrap();
    let [project, other] = ["project", "other"].map(|it| work.join(it));
    let task = project.join("task");
    for directory in [&task, &other] {
        std::fs::create_dir_all(directory).unwrap();
    }
    for root in [&project, &other] {
        std::fs::write(root.join("meridian.toml"), "").unwrap();
    }
    let run = |project: &Path, task: &Path| {
        let mut command = home.command(&spawn("one", &[]));
        command.env("_MERIDIAN_CALLER_BOUNDARY", python_boundary().to_string());
        command.env("MERIDIAN_SPAWN_ID", "p7");
        command.env("MERIDIAN_PROJECT_DIR", project);
        command.env("MERIDIAN_TASK_DIR", task);
        let output = command.current_dir(&other).output().unwrap();
        text(&output.stdout) + &text(&output.stderr)
    };
    assert_eq!(run(&project, &task), "p1");
    let begun = home.end("p1");
    assert_eq!(begun.project_root.as_ref(), Some(&project));
    assert_eq!(begun.task_dir.as_ref(), Some(&task));
    assert_eq!(begun.cwd.as_ref(), Some(&project));

    let gone = project.join("gone");
    for refused in [run(&project, &gone), run(&gone, &task)] {
        assert!(refused.contains("gone can't be found"), "{refused}");
    }
    assert!(!home.journal("p2").exists());
}

#[test]
fn a_session_of_python_meridian_inside_a_spawn_is_held_to_both_limits() {
    let home = Home::new();
    let child = json(&["spawn", "--bg", "--harness", "fake", "--prompt", "two"]);
    let inside = |sandbox: &str, may_spawn: bool| {
        let mut boundary = python_boundary();
        boundary["sandbox"] = sandbox.into();
        boundary["spawn"] = may_spawn.into();
        let session = [
            format!("_MERIDIAN_CALLER_BOUNDARY={boundary}"),
            format!("MERIDIAN_PROJECT_DIR={}", home.work.path().display()),
            "MERIDIAN_SPAWN_ID=p7".to_owned(),
        ];
        let mut agent = vec!["--run-meridian", &child];
        agent.extend(session.iter().flat_map(|it| ["--set-env", it]));
        home.report("one", &agent)
    };
    let refused = inside("danger-full-access", false);
    assert!(refused.contains("may not spawn"), "{refused}");
    let refused = inside("read-only", true);
    assert!(refused.contains("read-only"), "{refused}");
    inside("danger-full-access", true);
    assert_eq!(home.end("p4").parent.as_deref(), Some("p3"));
}

#[test]
fn a_spawn_cancelled_while_it_waits_to_continue_another_starts_nothing() {
    let home = Home::new();
    home.start("one", &["--linger-ms", "4000"]);
    home.wait_until("p1", |state| state.status == Status::Ok);
    // It waits for p1's CLI to close, and its own takes longer than that to be ended.
    let take_over = json(&["spawn", "--bg", "--continue", "p1", "--prompt", "again"]);
    let agent = ["--run-meridian", &take_over, "--linger-ms", "20000"];
    home.start("two", &agent);
    home.begun("p2");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!home.show("p1").ended, "too slow to show anything");
    home.run(&["spawn", "cancel", "p2"]);
    home.end("p1");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(home.count("p1", "process.started"), 1);
    assert_eq!(home.show("p1").parent, None);
}

/// Windows lets only an administrator make a link.
#[cfg(unix)]
#[test]
fn a_link_leads_no_spawn_out_of_where_it_may_work() {
    use std::os::unix::fs::symlink;
    let home = Home::new();
    let directory = home.work.path().join("sub");
    std::fs::create_dir(&directory).unwrap();
    let new = [&spawn("one", &[])[..], &["--task-dir", "sub"]].concat();
    home.run(&new);
    home.end("p1");
    std::fs::remove_dir(&directory).unwrap();
    symlink("/", &directory).unwrap();
    let again = ["spawn", "--bg", "--continue", "p1", "--prompt", "two"];
    let answer = home.report("two", &["--run-meridian", &json(&again)]);
    assert!(answer.contains("leads somewhere else"), "{answer}");
    let new = [
        "spawn",
        "--harness",
        "fake",
        "--prompt",
        "x",
        "--task-dir",
        "sub",
    ];
    let answer = home.as_limited(&new, &[]);
    assert!(
        answer.contains("outside of where this session may work"),
        "{answer}"
    );
    assert_eq!(home.count("p1", "process.started"), 1);
}

#[test]
fn an_assignment_whose_end_could_not_be_written_ends_once_it_can_be() {
    let home = Home::new();
    let child = nested("two", &["--hold-ms", "2000"]);
    home.start("one", &["--run-meridian", &child]);
    home.wait_until("p1", |state| state.status == Status::Waiting);
    let journal = Blocked::new(home.journal("p1"));
    assert_eq!(home.end("p2").status, Status::Ok);
    assert_eq!(home.show("p1").status, Status::Waiting);
    journal.release();
    assert_eq!(home.end("p1").status, Status::Ok);
}

#[test]
fn a_failed_write_after_a_process_ended_does_not_end_the_next_one() {
    let home = Home::new();
    let child = nested("two", &["--hold-ms", "20000", "--linger-ms", "2000"]);
    home.start("one", &["--run-meridian", &child, "--hold-ms", "20000"]);
    home.wait_until("p1", |state| state.unfinished_text.contains("p2"));
    home.begun("p2");
    home.cancel("p1");
    home.end("p1");
    let journal = Blocked::new(home.journal("p1"));
    assert_eq!(home.end("p2").status, Status::Cancelled);
    let again = ["spawn", "--continue", "p2", "--prompt", "again"];
    let report = home.run(&[&again[..], &["--arg", "--hold-ms", "--arg", "3000"]].concat());
    assert!(report.ends_with("again"), "{report}");
    home.end("p2");
    assert_eq!(home.count("p2", "process.ended"), 2);
    assert_eq!(home.show("p1").status, Status::Cancelling);
    journal.release();
    home.wait_until("p1", |state| state.status == Status::Cancelled);
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tree {
    /// p1 has p2, which has p3.
    Chain,
    /// p1 has both.
    Siblings,
}

/// All of them work. Those that `linger` end only when they are killed, 5 seconds after they are told
/// to, and until then no cancel is complete.
fn three_spawns(home: &Home, tree: Tree, linger: &[&str]) {
    let args = |handle| match linger.contains(&handle) {
        true => &["--hold-ms", "20000", "--linger-ms", "20000"][..],
        false => &["--hold-ms", "20000"],
    };
    let third = nested("three", args("p3"));
    let third = ["--run-meridian", &third];
    let (of_first, of_second) = match tree {
        Tree::Chain => (&[][..], &third[..]),
        Tree::Siblings => (&third[..], &[][..]),
    };
    let second = nested("two", &[args("p2"), of_second].concat());
    let second = ["--run-meridian", &second];
    home.start("one", &[args("p1"), &second, of_first].concat());
    home.begun("p2");
    home.begun("p3");
    let parent = home.show("p3").parent;
    let expected = if tree == Tree::Chain { "p2" } else { "p1" };
    assert_eq!(parent.as_deref(), Some(expected));
}

#[test]
fn a_cancel_covers_every_spawn_below_and_survives_the_daemon() {
    let home = Home::new();
    three_spawns(&home, Tree::Chain, &["p3"]);
    let state = home.show("p1");
    home.cancel("p1");
    home.kill_daemon();
    home.end("p1");
    home.end("p2");
    assert_eq!(home.show("p1").status, Status::Cancelling);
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
    // Then it was given the report of the spawn that was cancelled with it.
    let first = home.journal("p1").with_file_name("answers").join("2-1.md");
    let first = std::fs::read_to_string(first).unwrap();
    assert!(first.contains("cut off"), "{first}");
    assert!(woken.report.contains("p2: cancelled"), "{}", woken.report);
}

fn cancel_while_killing(tree: Tree) {
    let handles = ["p1", "p2", "p3"];
    for victims in [&[][..], &["p2"], &["p1", "p3"], &handles] {
        let home = Home::new();
        three_spawns(&home, tree, &handles);
        home.cancel("p1");
        home.kill_daemon();
        for victim in victims {
            kill(home.shim(victim));
        }
        let status = home.show("p1").status;
        assert!(matches!(status, Status::Cancelling | Status::Cancelled));
        home.kill_daemon();
        if *victims != handles {
            assert_eq!(home.show("p1").status, Status::Cancelling);
        }
        home.wait_until("p1", |state| state.status == Status::Cancelled);
        for handle in handles {
            let state = home.show(handle);
            let case = format!("{tree:?}, {victims:?}: {state:?}");
            assert_eq!(state.status, Status::Cancelled, "{case}");
            assert!(state.ended && is_free(&home.log(handle)), "{case}");
            assert!(!home.has_running_cli(handle), "its CLI still runs: {case}");
            assert_eq!(home.count(handle, "process.started"), 1);
            assert_eq!(home.count(handle, "process.ended"), 1);
        }
    }
}

#[test]
fn a_cancel_down_a_chain_is_completed_though_the_daemon_and_shims_are_killed_during_it() {
    cancel_while_killing(Tree::Chain);
}

#[test]
fn a_cancel_over_two_children_is_completed_though_the_daemon_and_shims_are_killed_during_it() {
    cancel_while_killing(Tree::Siblings);
}

#[test]
fn an_assignment_waits_for_its_spawns_until_it_is_told_to_finish() {
    let home = Home::new();
    let child = nested("two", &["--hold-ms", "20000"]);
    home.start("one", &["--run-meridian", &child]);
    let state = home.wait_until("p1", |state| state.status == Status::Waiting);
    assert_eq!(state.waiting_for, ["p2"]);
    home.run(&["spawn", "done", "p1"]);
    let state = home.end("p1");
    assert_eq!(state.status, Status::Ok);
    assert!(state.report.starts_with("echo: one"), "{}", state.report);
    assert_eq!(home.end("p2").status, Status::Cancelled);

    home.start("three", &["--run-meridian", &nested("four", &[])]);
    assert_eq!(home.end("p3").status, Status::Ok);
    assert_eq!(home.show("p4").status, Status::Ok);

    home.start("five", &["--background-ms", "300"]);
    let report = home.end("p5").report;
    assert_eq!(report, "echo: five\n\nthe background work is done");
}

#[test]
fn what_a_killed_cli_left_running_is_named_to_the_person_and_the_agent() {
    let home = Home::new();
    let agent = ["--leave-sleep-ms", "20000"];
    let (handle, state) = home.start_execution("one", "20000", &agent);
    kill(cli(&state));
    let state = home.end(&handle);
    assert_eq!(state.status, Status::Failed);
    let reason = state.reason.unwrap();
    let shown = home.run(&["spawn", "show", &handle]);
    let unfinished = "Unfinished, not its answer:\necho: one";
    assert!(shown.contains(unfinished), "{shown}");
    let again = ["spawn", "--continue", &handle, "--prompt", "two"];
    let report = home.run(&[&again[..], &["--arg", "--none"]].concat());
    assert!(report.contains("echo: one"), "{report}");
    if cfg!(windows) {
        // The CLI's job takes along whatever it started, so there is never anything to name.
        assert!(reason.contains("exited with code 1"), "{reason}");
        assert!(state.leftovers.is_empty() && !state.leftovers_may_be_incomplete);
        for text in [shown, report] {
            assert!(!text.contains("still run"), "{text}");
        }
        return;
    }
    assert_eq!(state.exit_signal, Some(9));
    assert!(reason.contains("out of memory"), "{reason}");
    // macOS hides the environment of its own programs, by which a command is found, so there it
    // never knows of all. This one isn't macOS's own. On Linux it depends on what else runs.
    assert!(state.leftovers_may_be_incomplete || cfg!(target_os = "linux"));
    let [tool] = &state.leftovers[..] else {
        panic!("{:?}", state.leftovers);
    };
    // Nothing of Meridian's has.
    kill(tool.pid);
    let tool = format!("{} (PID {})", tool.name, tool.pid);
    for text in [shown, report] {
        assert!(text.contains(&tool), "{text}");
    }
}

#[test]
fn a_reply_longer_than_a_line_on_the_wire_is_cut_and_says_where_all_of_it_is() {
    const LENGTH: usize = 5_000_000;
    let home = Home::new();
    let fill = LENGTH.to_string();
    let handle = home.start("one", &["--fill", &fill, "--hold-ms", "3000"]);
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

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A repository's own file must not get at the user's other clones, whatever it calls its remote.
#[test]
fn a_projects_context_reaches_no_other_clone() {
    let home = Home::new();
    let clones = home.root.path().join("git");
    write(&clones.join("me-private/work/secret/__status.json"), "{}");
    write(&clones.join("me-private/project.md"), "secret orders");
    write(&home.work.path().join("notes/own/__status.json"), "{}");
    let look = |text: &str| {
        // Each of another size, as a file is read again only once it is another.
        write(&home.work.path().join("meridian.toml"), text);
        std::fs::write(home.root.path().join("config.toml"), "").unwrap();
        home.output(&["config", "reload"]);
        let work = home.run(&["work", "list", "--json"]);
        work + &home.run(&["standing", "--json"])
    };
    for remote in [".", "...", "./", "..git"] {
        for source in ["source = 'git'\n", ""] {
            let context = |name: &str, path: &str| {
                format!("[context.{name}]\n{source}remote = '{remote}'\npath = '{path}'\n")
            };
            let text = context("work", "me-private/work") + &context("standing", "me-private");
            let seen = look(&text);
            assert!(!seen.contains("secret"), "{text}: {seen}");
        }
    }
    // A local one stays local, though it names a remote.
    let seen = look("[context.work]\nsource = 'local'\nremote = 'x'\npath = 'notes'\n");
    assert!(seen.contains("\"own\""), "{seen}");
}

#[test]
fn the_users_own_contexts_may_be_anywhere() {
    let home = Home::new();
    let elsewhere = tempfile::tempdir().unwrap();
    let person = elsewhere.path();
    let id = resolve_project_identity(home.work.path(), None).id;
    write(&person.join("work/one/__status.json"), "{}");
    write(&person.join("orders/project.md"), "be kind");
    write(
        &home
            .root
            .path()
            .join("work")
            .join(id)
            .join("two/__status.json"),
        "{}",
    );
    let look = |args: &[&str]| {
        let mut command = home.command(args);
        command.env("HOME", person).env("USERPROFILE", person);
        text(&command.output().unwrap().stdout)
    };
    let work = person.join("work");
    for (path, item) in [
        (work.to_str().unwrap(), "one"),
        ("~/work", "one"),
        ("{user_home}/work/{project}", "two"),
    ] {
        let config =
            format!("[context.work]\npath = '{path}'\n[context.standing]\npath = '~/orders'\n");
        write(&home.root.path().join("config.toml"), &config);
        look(&["config", "reload"]);
        let seen = look(&["work", "list", "--json"]);
        assert!(seen.contains(&format!("\"{item}\"")), "{path}: {seen}");
        let seen = look(&["standing"]);
        assert!(seen.contains("be kind"), "{path}: {seen}");
    }
}

impl Home {
    /// One that waits for a spawn of its own, which takes `hold`, and whose prompt cache is gone meanwhile.
    fn cold(&self, hold: &str) -> String {
        let config = "[idle]\nttl_seconds = 1\n";
        std::fs::write(self.work.path().join("meridian.toml"), config).unwrap();
        let child = nested("below", &["--hold-ms", hold]);
        let handle = self.start("one", &["--run-meridian", &child]);
        self.wait_until(&handle, |it| it.status == Status::Waiting);
        std::thread::sleep(Duration::from_millis(1100));
        handle
    }

    fn hold(&self, handle: &str, words: &str) {
        let held = self.run(&["message", handle, words, "--json"]);
        assert!(held.contains("\"held\":\"h"), "{held}");
    }
}

#[test]
fn a_held_message_goes_along_once_though_the_daemon_is_killed_around_it() {
    let home = Home::new();
    let handle = home.cold("4000");
    home.hold(&handle, "kept words");
    home.kill_daemon();
    let texts = |it: &ThreadState| it.held.iter().map(|it| it.text.clone()).collect::<Vec<_>>();
    assert_eq!(texts(&home.show(&handle)), ["kept words"]);
    let carried = || {
        let log = std::fs::read_to_string(home.log(&handle)).unwrap();
        let ends = log.lines().filter(|it| it.contains("execution.completed"));
        ends.filter(|it| it.contains("kept words")).count()
    };
    // Its next execution is for the report.
    wait_for(|| carried() == 1);
    home.kill_daemon();
    let ended = home.end(&handle);
    assert_eq!((ended.status, carried()), (Status::Ok, 1), "{ended:?}");
    assert!(
        ended.held.is_empty() && ended.undelivered.is_empty(),
        "{ended:?}"
    );
}

#[test]
fn no_unrelated_agent_sees_what_has_not_reached_another() {
    let home = Home::new();
    let holding = home.cold("60000");
    home.hold(&holding, "for its eyes");
    // Held, and then sent to one that can't be started any more.
    let gone = tempfile::tempdir().unwrap();
    let program = gone.path().join(Path::new(AGENT).file_name().unwrap());
    std::fs::copy(AGENT, &program).unwrap();
    let args = spawn("two", &[]).into_iter();
    let args = args.map(|it| {
        if it == AGENT {
            program.to_str().unwrap()
        } else {
            it
        }
    });
    let woken = home.run(&args.collect::<Vec<_>>());
    home.end(&woken);
    std::thread::sleep(Duration::from_millis(1100));
    home.output(&["message", &woken, "for its eyes"]);
    gone.close().unwrap();
    home.output(&["message", &woken, "--wake", "--held", "h1"]);
    // Sent, and lost.
    let lost = home.start("for its eyes", &["--lose-messages"]);
    wait_for(|| {
        std::fs::read_to_string(home.log(&lost)).is_ok_and(|it| it.contains("message.sending"))
    });
    kill(home.shim(&lost));
    home.end(&lost);

    let mut looks = vec![json(&["message", &holding, "of my own"])];
    for handle in [&holding, &woken, &lost] {
        looks.extend([
            json(&["spawn", "show", handle]),
            json(&["spawn", "show", handle, "--json"]),
            json(&["spawn", "wait", handle, "--timeout", "0"]),
            json(&["spawn", "wait", handle, "--timeout", "0", "--json"]),
        ]);
    }
    looks.extend([
        json(&["spawn", "list", "--json"]),
        json(&["live", "--json"]),
    ]);
    let looks = looks.iter().flat_map(|it| ["--run-meridian", it.as_str()]);
    let seen = home.report("look", &looks.collect::<Vec<_>>());
    // Of the two that are held it sees its own.
    assert!(seen.contains("of my own"), "{seen}");
    assert!(!seen.contains("for its eyes"), "{seen}");
    let texts = |handle: &str| {
        let ThreadState {
            held, undelivered, ..
        } = home.show(handle);
        let held: Vec<_> = held.into_iter().map(|it| it.text).collect();
        let sent: Vec<_> = undelivered.into_iter().map(|it| it.text).collect();
        (held.join(", "), sent.join(", "))
    };
    let is = |held: &str, sent: &str| (held.to_owned(), sent.to_owned());
    assert_eq!(texts(&holding), is("for its eyes, of my own", ""));
    assert_eq!(texts(&woken), is("for its eyes", ""));
    assert_eq!(texts(&lost), is("", "for its eyes"));
}
