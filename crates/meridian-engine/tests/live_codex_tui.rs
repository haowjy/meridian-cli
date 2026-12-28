//! The engine beside a real Codex TUI, on a second connection to its server. The person types in a tmux of the
//! test's own, with an account directory of its own.
//!
//! `cargo test --locked -p meridian-engine --test live_codex_tui -- --ignored --nocapture`

#![cfg(unix)]

use meridian_engine::adapter::{HarnessKind, StreamState, attach_to_tui, tui_server_port};
use meridian_engine::core::{Engine, EngineStep, Input};
use meridian_engine::events::HarnessEvent as Event;
use meridian_engine::{AttemptSpec, LaunchMode, RunningCli, start_cli};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::thread::sleep;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket, client};

const LIMIT: Duration = Duration::from_secs(180);
const SECRET: &str = "only-for-this-test";

/// Codex's server and a TUI on it.
struct Person {
    account: TempDir,
    work: TempDir,
    server: RunningCli,
    port: u16,
    tmux: String,
}

impl Person {
    fn new() -> Self {
        let [account, work] = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let own = std::env::var_os("CODEX_HOME").map(PathBuf::from);
        let own = own.unwrap_or_else(|| std::env::home_dir().unwrap().join(".codex"));
        // A link, so that a renewed sign-in reaches the person's own account.
        let sign_in = account.path().join("auth.json");
        std::os::unix::fs::symlink(own.join("auth.json"), sign_in).unwrap();
        let directory = work.path().canonicalize().unwrap();
        let config = format!(
            "model = \"gpt-5.6-luna\"\nmodel_reasoning_effort = \"low\"\n\
             approval_policy = \"on-request\"\napprovals_reviewer = \"user\"\n\
             sandbox_mode = \"workspace-write\"\ncheck_for_update_on_startup = false\n\
             [projects.{directory:?}]\ntrust_level = \"trusted\"\n"
        );
        fs::write(account.path().join("config.toml"), config).unwrap();
        fs::create_dir(account.path().join("rules")).unwrap();
        let rule = "prefix_rule(pattern=[\"touch\"], decision=\"prompt\")\n";
        fs::write(account.path().join("rules/default.rules"), rule).unwrap();
        let token = account.path().join("token");
        fs::write(&token, SECRET).unwrap();

        let mut env: Vec<_> = std::env::vars_os().collect();
        env.retain(|(name, _)| name != "CODEX_HOME");
        env.push(("CODEX_HOME".into(), account.path().into()));
        let mut args = ["app-server", "--listen", "ws://127.0.0.1:0"]
            .map(Into::into)
            .to_vec();
        args.extend(["--ws-auth", "capability-token", "--ws-token-file"].map(Into::into));
        args.push(token.into());
        let (server, stdio) = start_cli(AttemptSpec {
            attempt_id: format!("live-{}", std::process::id()),
            record_path: account.path().join("record"),
            program: "codex".into(),
            args,
            cwd: Some(directory.clone()),
            env,
            mode: LaunchMode::Contained,
            stdin_piped: false,
            stdout_piped: false,
            stderr_piped: true,
        })
        .unwrap();
        let (sender, port) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdio.stderr.unwrap())
                .lines()
                .map_while(Result::ok)
            {
                if let Some(port) = tui_server_port(HarnessKind::Codex, &line) {
                    let _ = sender.send(port);
                }
            }
        });
        let port = port.recv_timeout(Duration::from_secs(30)).unwrap();
        let person = Self {
            tmux: format!("meridian-live-{}", std::process::id()),
            account,
            work,
            server,
            port,
        };
        let tui = format!(
            "exec codex --remote ws://127.0.0.1:{port} --remote-auth-token-env LIVE_SECRET"
        );
        let mut command = person.tmux_command(&["-f", "/dev/null", "new-session", "-d"]);
        command
            .args(["-x", "160", "-y", "60", "-c"])
            .arg(directory)
            .arg(tui);
        command
            .env("CODEX_HOME", person.account.path())
            .env("LIVE_SECRET", SECRET);
        assert!(command.status().unwrap().success());
        person
    }

    fn tmux_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("tmux");
        command
            .env_remove("TMUX")
            .args(["-L", &self.tmux])
            .args(args);
        command
    }

    fn screen(&self) -> String {
        let shown = self
            .tmux_command(&["capture-pane", "-p", "-S", "-200"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&shown.stdout).into_owned()
    }

    #[track_caller]
    fn sees(&self, text: &str) {
        let limit = Instant::now() + LIMIT;
        while !self.screen().contains(text) {
            assert!(Instant::now() < limit, "no {text:?} on:\n{}", self.screen());
            sleep(Duration::from_millis(200));
        }
    }

    fn sees_it_idle(&self) {
        let limit = Instant::now() + LIMIT;
        let mut idle_since = Instant::now();
        while idle_since.elapsed() < Duration::from_secs(2) {
            assert!(Instant::now() < limit, "still busy:\n{}", self.screen());
            if self.screen().contains("esc to interrupt") {
                idle_since = Instant::now();
            }
            sleep(Duration::from_millis(100));
        }
    }

    fn presses(&self, key: &str) {
        assert!(
            self.tmux_command(&["send-keys", key])
                .status()
                .unwrap()
                .success()
        );
    }

    fn types(&self, text: &str) {
        assert!(
            self.tmux_command(&["send-keys", "-l", text])
                .status()
                .unwrap()
                .success()
        );
        // What comes at once is taken for pasted, and Enter with it for a line's end.
        sleep(Duration::from_millis(500));
        self.presses("Enter");
    }

    /// What `/status` says of the model, and all of its page on the configuration.
    fn settings(&self) -> String {
        self.types("/status");
        self.sees("Session status");
        let screen = self.screen();
        let model = screen.lines().rfind(|it| it.contains("Model:")).unwrap();
        self.presses("Right");
        sleep(Duration::from_secs(1));
        let screen = self.screen();
        let (_, configuration) = screen.rsplit_once("Session status").unwrap();
        self.presses("Escape");
        sleep(Duration::from_millis(500));
        assert!(!self.screen().contains("Session status"));
        format!("{model}\n{configuration}")
    }

    fn connect(&self) -> WebSocket<TcpStream> {
        let stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_nodelay(true).unwrap();
        let url = format!("ws://127.0.0.1:{}", self.port);
        let mut request = url.into_client_request().unwrap();
        let bearer = format!("Bearer {SECRET}").parse().unwrap();
        request.headers_mut().insert("authorization", bearer);
        let (socket, _) = client(request, stream).unwrap();
        socket
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        socket
    }

    /// The thread that the TUI has opened.
    fn thread(&self) -> String {
        let mut socket = self.connect();
        let info = json!({ "clientInfo": { "name": "live-test", "version": "0" } });
        let mut ask = |id: &str, method: &str, params: Value| -> Value {
            let request = json!({ "id": id, "method": method, "params": params });
            socket.send(Message::text(request.to_string())).unwrap();
            loop {
                let read = read(&mut socket).unwrap();
                let read = read.map(|it| serde_json::from_str::<Value>(&it).unwrap());
                if let Some(reply) = read.filter(|it| it["id"] == id) {
                    return reply["result"].clone();
                }
            }
        };
        ask("open", "initialize", info);
        let limit = Instant::now() + LIMIT;
        loop {
            let loaded = ask("loaded", "thread/loaded/list", json!({}));
            if let Some(id) = loaded["data"][0].as_str() {
                return id.to_owned();
            }
            assert!(Instant::now() < limit, "no thread yet:\n{}", self.screen());
            sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Person {
    fn drop(&mut self) {
        if std::thread::panicking() {
            println!("{}", self.screen());
        }
        let _ = self.tmux_command(&["kill-server"]).status();
        let _ = self.server.end(None, Duration::from_secs(2));
    }
}

fn read(socket: &mut WebSocket<TcpStream>) -> tungstenite::Result<Option<String>> {
    match socket.read() {
        Ok(Message::Text(text)) => Ok(Some(text.as_str().to_owned())),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(error))
            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// An engine, and its connection while there is one.
struct Attached<'a> {
    person: &'a Person,
    thread: String,
    engine: Engine,
    socket: Option<WebSocket<TcpStream>>,
    started: Instant,
    events: Vec<Event>,
    record: Vec<String>,
}

impl<'a> Attached<'a> {
    fn new(person: &'a Person, thread: &str) -> Self {
        let adapter = attach_to_tui(HarnessKind::Codex, thread).unwrap();
        let mut attached = Self {
            person,
            thread: thread.into(),
            engine: Engine::new(adapter, None),
            socket: None,
            started: Instant::now(),
            events: Vec::new(),
            record: Vec::new(),
        };
        attached.input(Input::Opened);
        attached.connect();
        attached
    }

    fn connect(&mut self) {
        self.socket = Some(self.person.connect());
        self.line(&StreamState::Open.line(None));
    }

    /// Without a word to the server, as when a program dies.
    fn cut(&mut self) {
        let socket = self.socket.take().unwrap();
        // Codex drops a request whose connection ends right behind it. The reply is lost all the same.
        sleep(Duration::from_millis(100));
        socket.get_ref().shutdown(Shutdown::Both).unwrap();
        self.line(&StreamState::Lost.line(Some("cut".into())));
    }

    fn line(&mut self, line: &str) {
        self.record.push(format!("< {line}"));
        let step = self.engine.stdout_line(line);
        self.take(step);
    }

    fn take(&mut self, step: EngineStep) {
        assert!(!step.request_signal_interrupt);
        for line in step.lines_to_write {
            self.record.push(format!("> {line}"));
            let socket = self
                .socket
                .as_mut()
                .expect("nothing is written without a connection");
            socket.send(Message::text(line)).unwrap();
        }
        self.events.extend(step.events);
    }

    fn input(&mut self, input: Input) {
        let step = self.engine.input(input);
        self.take(step);
    }

    fn message(&mut self, text: &str, may_join: bool) -> String {
        static SENT: AtomicUsize = AtomicUsize::new(1);
        let sent = SENT.fetch_add(1, Ordering::Relaxed);
        let id = format!("{sent:08}-1111-4111-8111-111111111111");
        let (id_too, text) = (id.clone(), text.into());
        self.input(Input::Message { id, text, may_join });
        id_too
    }

    fn listen(&mut self, time: Duration) {
        let until = Instant::now() + time;
        while Instant::now() < until {
            if let Some(line) = read(self.socket.as_mut().unwrap()).unwrap() {
                self.line(&line);
            }
        }
        let step = self.engine.tick(self.started.elapsed().as_millis() as u64);
        self.take(step);
    }

    #[track_caller]
    fn until<T>(&mut self, from: usize, found: impl Fn(&Event) -> Option<T>) -> T {
        let limit = Instant::now() + LIMIT;
        loop {
            if let Some(found) = self.events[from..].iter().find_map(&found) {
                return found;
            }
            assert!(Instant::now() < limit, "not in {:#?}", &self.events[from..]);
            self.listen(Duration::from_millis(50));
        }
    }

    /// Until so much of the text has come.
    fn until_text(&mut self, from: usize, wanted: &str) {
        let limit = Instant::now() + LIMIT;
        while !streamed(&self.events[from..]).contains(wanted) {
            assert!(
                Instant::now() < limit,
                "no {wanted:?} in {:#?}",
                &self.events[from..]
            );
            self.listen(Duration::from_millis(1));
        }
    }

    /// Go on with another engine, so that each recording is of one.
    fn save(&mut self, name: &str) {
        if let Some(directory) = std::env::var_os("LIVE_RECORDINGS") {
            let recording = self.record.join("\n") + "\n";
            fs::write(Path::new(&directory).join(name), recording).unwrap();
        }
        let (person, thread) = (self.person, self.thread.clone());
        *self = Self::new(person, &thread);
        self.until(0, |it| {
            matches!(it, Event::NativeBound { .. }).then_some(())
        });
    }
}

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        if std::thread::panicking()
            && let Some(directory) = std::env::var_os("LIVE_RECORDINGS")
        {
            let recording = self.record.join("\n") + "\n";
            let _ = fs::write(Path::new(&directory).join("failed.txt"), recording);
        }
    }
}

fn streamed(events: &[Event]) -> String {
    let text = events.iter().filter_map(|event| match event {
        Event::Stream {
            text,
            reasoning: false,
        } => Some(text.as_str()),
        _ => None,
    });
    text.collect()
}

fn started(event: &Event) -> Option<Vec<String>> {
    match event {
        Event::ExecutionStarted { message_ids } => Some(message_ids.clone()),
        _ => None,
    }
}

fn joined(event: &Event) -> Option<Vec<String>> {
    match event {
        Event::ExecutionJoined { message_ids } => Some(message_ids.clone()),
        _ => None,
    }
}

fn ending(event: &Event) -> Option<Result<String, String>> {
    match event {
        Event::ExecutionCompleted { text } => Some(Ok(text.clone())),
        Event::ExecutionCancelled { .. } => Some(Err("cancelled".into())),
        Event::ExecutionError { reason, detail, .. } => Some(Err(format!("{reason}: {detail:?}"))),
        Event::MessageUnknown { id } => Some(Err(format!("unknown {id}"))),
        Event::MessageFailed { reason, .. } => Some(Err(reason.clone())),
        _ => None,
    }
}

fn asked(event: &Event) -> Option<String> {
    match event {
        Event::PermissionOpened { id, .. } => Some(id.clone()),
        _ => None,
    }
}

fn closed(event: &Event) -> Option<String> {
    match event {
        Event::PermissionClosed { decision, .. } => Some(decision.clone()),
        _ => None,
    }
}

fn count<T>(events: &[Event], is: impl Fn(&Event) -> Option<T>) -> usize {
    events.iter().filter(|event| is(event).is_some()).count()
}

fn numbers(last: usize) -> String {
    let numbers: Vec<_> = (1..=last).map(|it| it.to_string()).collect();
    numbers.join("\n")
}

const COUNT: &str = "Write the numbers from 1 to 150, one per line. No other text.";

#[test]
#[ignore = "live: runs the real codex with a cheap model"]
fn live_codex_is_driven_beside_a_person() {
    let person = Person::new();
    let thread = person.thread();
    let mut ours = Attached::new(&person, &thread);

    // The thread has no turn yet, so nobody can subscribe to it.
    ours.listen(Duration::from_secs(1));
    assert_eq!(ours.events, []);
    let first = ours.message("Reply with only the word: heron", false);
    assert_eq!(ours.until(0, started), [first]);
    assert_eq!(ours.until(0, ending).unwrap(), "heron");
    person.sees("• heron");
    ours.save("first-turn.txt");
    let settings = person.settings();
    println!("{settings}");
    assert!(settings.contains("Luna (reasoning low)"));

    // A person's execution, which one message joins and another waits for.
    let from = ours.events.len();
    person.types(
        "Run `sleep 8; echo slept` in the shell in the foreground, then say what I asked for.",
    );
    assert_eq!(ours.until(from, started), [""; 0]);
    let tool = |it: &Event| matches!(it, Event::ToolStart { .. }).then_some(());
    ours.until(from, tool);
    let joins = ours.message("Also say the word GIRAFFE at the end.", true);
    let waits = ours.message("Reply with only the word: okapi", false);
    assert_eq!(ours.until(from, joined), std::slice::from_ref(&joins));
    ours.input(Input::Interrupt {
        interrupt_id: "stop".into(),
        target_message_id: Some(joins),
    });
    let refused = |it: &Event| match it {
        Event::UnknownMessage { kind, .. } => Some(kind.clone()),
        _ => None,
    };
    assert_eq!(ours.until(from, refused), "interrupt refused");
    let answer = ours.until(from, ending).unwrap();
    assert!(answer.contains("GIRAFFE"), "{answer}");
    let from = ours
        .events
        .iter()
        .rposition(|it| ending(it).is_some())
        .unwrap()
        + 1;
    assert_eq!(ours.until(from, started), [waits]);
    assert_eq!(ours.until(from, ending).unwrap(), "okapi");
    ours.save("beside-a-person.txt");

    // The connection goes while text comes, and comes back before its end.
    let from = ours.events.len();
    ours.message(COUNT, false);
    ours.until_text(from, "\n20\n");
    ours.cut();
    sleep(Duration::from_millis(300));
    ours.connect();
    assert_eq!(ours.until(from, ending).unwrap(), numbers(150));
    assert_eq!(streamed(&ours.events[from..]), numbers(150));
    assert_eq!(count(&ours.events[from..], started), 1);
    ours.save("lost-mid-text.txt");

    // Over the end, and over an execution of the person's after it.
    let from = ours.events.len();
    ours.message(COUNT, false);
    ours.until_text(from, "\n20\n");
    ours.cut();
    person.sees_it_idle();
    person.types("Reply with only the word: walrus");
    person.sees("• walrus");
    sleep(Duration::from_secs(1));
    ours.connect();
    let told = |events: &[Event]| -> Vec<_> { events.iter().filter_map(ending).collect() };
    let limit = Instant::now() + LIMIT;
    while told(&ours.events[from..]).len() < 2 {
        assert!(Instant::now() < limit, "{:#?}", &ours.events[from..]);
        ours.listen(Duration::from_millis(50));
    }
    ours.listen(Duration::from_secs(1));
    let ends = [Ok(numbers(150)), Ok("walrus".to_owned())];
    assert_eq!(told(&ours.events[from..]), ends);
    assert_eq!(streamed(&ours.events[from..]), numbers(150) + "walrus");
    assert_eq!(count(&ours.events[from..], started), 2);
    ours.save("lost-over-ends.txt");

    // A message on its way into the running execution when the connection goes.
    let from = ours.events.len();
    ours.message(&COUNT.replace("150", "500"), false);
    ours.until_text(from, "\n20\n");
    let steer = ours.message("Then also write the word LYNX.", true);
    ours.cut();
    ours.connect();
    let becomes = |it: &Event| joined(it).map(Ok).or(ending(it).map(Err));
    assert_eq!(ours.until(from, becomes), Ok(vec![steer]));
    let answer = ours.until(from, ending).unwrap();
    assert!(answer.contains("LYNX"), "{answer}");
    ours.save("lost-with-a-message.txt");

    // With an approval open, which the person then gives.
    let from = ours.events.len();
    ours.message(
        "Run exactly this shell command: touch one   Then reply with only: done",
        false,
    );
    ours.until(from, asked);
    person.sees("touch one");
    ours.cut();
    sleep(Duration::from_millis(300));
    ours.connect();
    ours.listen(Duration::from_secs(2));
    assert_eq!(
        (
            count(&ours.events[from..], asked),
            count(&ours.events[from..], closed)
        ),
        (1, 0)
    );
    person.presses("y");
    assert_eq!(ours.until(from, closed), "withdrawn");
    ours.until(from, ending).unwrap();
    assert!(person.work.path().join("one").exists());
    ours.save("lost-with-an-approval.txt");

    // One that is given while nobody listens, and one that we refuse.
    let from = ours.events.len();
    ours.message(
        "Run exactly this shell command: touch two   Then reply with only: done",
        false,
    );
    ours.until(from, asked);
    ours.cut();
    sleep(Duration::from_secs(1));
    person.presses("y");
    sleep(Duration::from_millis(500));
    ours.connect();
    assert_eq!(ours.until(from, closed), "withdrawn");
    ours.until(from, ending).unwrap();
    let from = ours.events.len();
    ours.message(
        "Run exactly this shell command once: touch three   Then reply with only: done or refused",
        false,
    );
    let id = ours.until(from, asked);
    let (allow, message) = (false, None);
    ours.input(Input::Answer { id, allow, message });
    assert_eq!(ours.until(from, closed), "answered");
    ours.until(from, ending).unwrap();
    assert!(!person.work.path().join("three").exists());

    // Our own execution can be interrupted.
    let from = ours.events.len();
    let long = ours.message(COUNT, false);
    ours.until_text(from, "\n20\n");
    ours.input(Input::Interrupt {
        interrupt_id: "stop".into(),
        target_message_id: Some(long),
    });
    assert_eq!(ours.until(from, ending), Err("cancelled".into()));
    ours.save("answers-and-interrupt.txt");
    sleep(Duration::from_secs(1));
    assert_eq!(person.settings(), settings);

    // Given up, and the person goes on.
    ours.cut();
    let from = ours.events.len();
    ours.message("Reply with only the word: dodo", false);
    let now = ours.started.elapsed().as_millis() as u64;
    for now in [now, now + 200_000, now + 400_000] {
        let step = ours.engine.tick(now);
        ours.take(step);
    }
    assert!(matches!(
        ours.events.last(),
        Some(Event::HarnessExited { error: Some(_), .. })
    ));
    assert!(
        ours.until(from, ending)
            .unwrap_err()
            .contains("connection is lost")
    );
    person.types("Reply with only the word: puffin");
    person.sees("• puffin");
    assert!(!person.screen().contains("dodo"));
}
