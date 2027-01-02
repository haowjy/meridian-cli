//! The engine's fake CLI: it takes `FakeLine`s and prints `HarnessEvent`s. Each message gets one
//! execution, `echo: <text>`, without what Meridian opens a spawn's first one with, and one that joins adds to it. It ends when stdin closes.
//!
//! `--hold-ms N` keeps each execution open that long, using no CPU, and `--hold-until FILE` until this file is there,
//! which it then deletes. `--alloc-mb N` holds that much
//! memory. `--permission` asks in the middle of each execution to write `/etc/hosts`, once the test's `Home::attend` has somebody there. `--background-ms N` runs work of its own
//! after the first execution, then says so in one of its own. `--lose-messages` never says that it read
//! one, and `--save-nothing` that it wrote one down. `--interrupt-until FILE` waits for a file before stopping when interrupted, and `--linger-ms N` keeps it
//! running that long after stdin closes.
//!
//! What it does in each execution needs no shell, so that it is the same on every system.
//! `--run-meridian [...]` runs the `meridian` on its `PATH` with these arguments, a JSON array, and adds what
//! that prints; several run one after the other. Not when it is told something by Meridian, or it would start spawns for ever.
//! `--set-env NAME=VALUE` is for those. `--meridian-tool [...]` gives
//! them to the `meridian` tool instead, and adds what that answers. `--run-shell LINE` has the system's shell run
//! this, which the test then writes for each system, and adds what that prints. `--show-env` adds the
//! names of Meridian's variables, `--show-variable NAME` what is in this one, and `--fill N` that many letters. `--leave-sleep-ms N` starts, once, a
//! command that outlives this and does nothing for that long, which is this program with `--sleep-ms N`.
//!
//! `--tui` makes it a program for a person's terminal instead: it answers each line, and says when it
//! is interrupted or its window changes. `exit N` ends it, and `env X` shows a variable. `ask ID {...}` has a child of its
//! own ask the daemon for this, in the name of this conversation (`fake_client.rs`). `follow ID` starts one that stays, as
//! Meridian's plugin does, and `bridge` the one that the plugin itself starts. `say {...}` is what the last of these says, `leave` ends all of them, and `client: ` stands before what
//! any of them is told.
//!
//! Given `--settings` and `--mcp-config`, it runs their hooks and their MCP server as Claude does, and
//! prints what comes of each as one line of JSON. `move ID` goes to another conversation. `cli [...]` runs
//! Meridian with these arguments as a shell command of the present one, and `cli-as ID [...]` as one that
//! began in an earlier one. `tool {...}` calls the `meridian` tool with this input. `hook {...}` is only its
//! first half, before Claude asks its person, and `bare-tool {...}` the second, which alone is as if the hook had
//! failed. `mcp {...}` sends the server this whole request.
//!
//! Given `--remote` or `app-server`, it is one of Codex's two halves (`fake_codex.rs`), and given `--server` or `serve` one of
//! OpenCode's (`fake_opencode.rs`). Given `-p`, `acp`
//! `agents`, `agentapi` or `--gemini_dir=`, it is `agy` (`fake_agy.rs`), and given `launch-bundle`, or by the name of `mars`,
//! Mars (`fake_mars.rs`).

#[path = "fake_agy.rs"]
mod fake_agy;
#[path = "fake_client.rs"]
mod fake_client;
#[path = "fake_codex.rs"]
mod fake_codex;
#[path = "fake_mars.rs"]
mod fake_mars;
#[path = "fake_opencode.rs"]
mod fake_opencode;

use meridian_engine::adapter::FakeLine;
use meridian_engine::events::HarnessEvent;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write, stdin, stdout};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

fn emit(event: &HarnessEvent) {
    let line = serde_json::to_string(event).expect("an event is JSON");
    writeln!(stdout(), "{line}").expect("the shim reads this");
}

/// An execution takes up these messages, and unless `--save-nothing` has them for good at once.
fn carry(options: &Options, ids: Vec<String>, joins: bool) {
    let message_ids = ids.clone();
    emit(&match joins {
        true => HarnessEvent::ExecutionJoined { message_ids },
        false => HarnessEvent::ExecutionStarted { message_ids },
    });
    if !ids.is_empty() && !options.has("--save-nothing") {
        emit(&HarnessEvent::MessageSaved { ids });
    }
}

fn say(text: &str) {
    emit(&HarnessEvent::Stream {
        text: text.to_owned(),
        reasoning: false,
    });
}

struct Options(Vec<String>);

impl Options {
    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|arg| arg == name)
    }

    fn value(&self, name: &str) -> Option<&str> {
        let at = self.0.iter().position(|arg| arg == name)?;
        Some(&self.0[at + 1])
    }

    /// Of an option that may be there more than once.
    fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        let pairs = self.0.windows(2);
        pairs.filter_map(move |pair| (pair[0] == name).then_some(&*pair[1]))
    }

    fn duration(&self, name: &str) -> Duration {
        Duration::from_millis(self.number(name))
    }

    fn number(&self, name: &str) -> u64 {
        let value = self.value(name).map(|value| value.parse());
        value.map_or(0, |value| value.expect("a number"))
    }
}

struct Message {
    id: String,
    text: String,
}

/// Without what a new spawn is told of itself.
fn task(text: &str) -> String {
    let parts = text.split("\n\n");
    let is_opening =
        |it: &&str| it.starts_with("[Meridian] You are p") && it.contains(", a spawn. ");
    let rest: Vec<_> = parts.filter(|it| !is_opening(it)).collect();
    rest.join("\n\n")
}

struct Agent {
    options: Options,
    lines: Receiver<FakeLine>,
    waiting: VecDeque<Message>,
}

/// Its stdin has closed.
struct Closed;

impl Agent {
    fn next(&self, until: Option<Instant>) -> Result<Option<FakeLine>, Closed> {
        let Some(until) = until else {
            return self.lines.recv().map(Some).map_err(|_| Closed);
        };
        let left = until.saturating_duration_since(Instant::now());
        match self.lines.recv_timeout(left) {
            Ok(line) => Ok(Some(line)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(Closed),
        }
    }

    fn execute(&mut self, message: Option<Message>, background: bool) -> Result<(), Closed> {
        let mut text = match &message {
            Some(message) => format!("echo: {}", task(&message.text)),
            None => "the background work is done".to_owned(),
        };
        // With `--from` it has a task all the same.
        let is_told = message.as_ref().is_some_and(|it| {
            let text = task(&it.text);
            let told = text.strip_prefix("[Meridian] ");
            told.is_some_and(|it| !it.starts_with("This session was started from "))
        });
        let ids = message.into_iter().map(|message| message.id).collect();
        carry(&self.options, ids, false);
        say(&text);
        let mut asking = self.options.has("--permission").then(|| "ask-1".to_owned());
        if let Some(id) = asking.clone() {
            let home = std::env::var_os("MERIDIAN_NEXT_HOME").expect("every agent has it");
            let attended = std::path::Path::new(&home).join("attended");
            while std::fs::remove_file(&attended).is_err() {
                std::thread::sleep(Duration::from_millis(5));
            }
            emit(&HarnessEvent::PermissionOpened {
                id,
                tool: "Write".to_owned(),
                detail: serde_json::json!({ "path": "/etc/hosts" }),
                summary: Some("/etc/hosts".to_owned()),
            });
        }
        let commands = |name| self.options.values(name).filter(|_| !is_told);
        for args in commands("--run-meridian") {
            let part = format!("\n{}", self.run_meridian(args));
            say(&part);
            text += &part;
        }
        for line in commands("--run-shell") {
            let part = format!("\n{}", run_shell(line));
            say(&part);
            text += &part;
        }
        for args in commands("--meridian-tool") {
            let part = format!("\n{}", call_meridian_tool(args));
            say(&part);
            text += &part;
        }
        if self.options.has("--show-env") {
            let names = std::env::vars_os().map(|(name, _)| name.to_string_lossy().into_owned());
            let mut names: Vec<_> = names.filter(|name| name.contains("MERIDIAN")).collect();
            names.sort();
            let part = format!("\n{}", names.join(" "));
            say(&part);
            text += &part;
        }
        for name in self.options.values("--show-variable") {
            let part = format!("\n{name}: {:?}", std::env::var(name).ok());
            say(&part);
            text += &part;
        }
        let filling = "a".repeat(self.options.number("--fill") as usize);
        if !filling.is_empty() {
            say(&filling);
            text += &filling;
        }
        let mut end = Instant::now() + self.options.duration("--hold-ms");
        let gate = self.options.value("--hold-until");
        loop {
            let until = asking.is_none().then_some(end);
            let part = match self.next(until)? {
                None if gate.is_some_and(|it| std::fs::remove_file(it).is_err()) => {
                    end = Instant::now() + Duration::from_millis(10);
                    continue;
                }
                None => break,
                Some(FakeLine::Answer { allow, .. }) => {
                    let id = asking.take().unwrap_or_default();
                    let decision = if allow { "allow" } else { "deny" }.to_owned();
                    emit(&HarnessEvent::PermissionClosed {
                        id,
                        decision,
                        tool_id: None,
                    });
                    if allow { " [allowed]" } else { " [denied]" }.to_owned()
                }
                Some(FakeLine::Interrupt) => {
                    if let Some(gate) = self.options.value("--interrupt-until") {
                        let deadline = Instant::now() + Duration::from_secs(120);
                        while std::fs::remove_file(gate).is_err() {
                            assert!(Instant::now() < deadline, "interrupt gate was not opened");
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    let (interrupt_id, text) = (None, String::new());
                    emit(&HarnessEvent::ExecutionCancelled { interrupt_id, text });
                    return Ok(());
                }
                Some(FakeLine::Message {
                    id,
                    text,
                    join: true,
                }) => {
                    carry(&self.options, vec![id], true);
                    format!(" + {text}")
                }
                Some(FakeLine::Message { id, text, .. }) => {
                    self.waiting.push_back(Message { id, text });
                    continue;
                }
            };
            say(&part);
            text += &part;
        }
        if background {
            emit(&HarnessEvent::BackgroundChanged { running: true });
        }
        emit(&HarnessEvent::ExecutionCompleted { text });
        Ok(())
    }

    /// As a command of the agent's own.
    fn run_meridian(&self, args: &str) -> String {
        let args: Vec<String> = serde_json::from_str(args).expect("an array of arguments");
        let set = self.options.values("--set-env");
        let set = set.map(|it| it.split_once('=').expect("NAME=VALUE"));
        let call = || ("run-meridian".to_owned(), "Bash".to_owned());
        let (id, name) = call();
        emit(&HarnessEvent::ToolStart {
            id,
            name,
            subagent: None,
            input: None,
        });
        let output = Command::new("meridian").args(args).envs(set).output();
        let output = output.expect("meridian is on its PATH");
        let ((id, name), is_error) = (call(), !output.status.success());
        emit(&HarnessEvent::ToolEnd {
            id,
            name,
            is_error,
            subagent: None,
            result: None,
        });
        let text = [output.stdout, output.stderr].concat();
        String::from_utf8_lossy(&text).trim().to_owned()
    }

    fn work(&mut self) -> Result<(), Closed> {
        let native_id = match self.options.value("--resume") {
            Some(id) => id.to_owned(),
            None => format!("fake-{}", std::process::id()),
        };
        emit(&HarnessEvent::NativeBound { native_id });
        let mut background = self.options.duration("--background-ms");
        let mut background_until = None;
        loop {
            if let Some(message) = self.waiting.pop_front() {
                self.execute(Some(message), !background.is_zero())?;
                if !background.is_zero() {
                    background_until = Some(Instant::now() + background);
                    background = Duration::ZERO;
                }
                continue;
            }
            match self.next(background_until)? {
                Some(FakeLine::Message { .. }) if self.options.has("--lose-messages") => {}
                Some(FakeLine::Message { id, text, .. }) => {
                    self.waiting.push_back(Message { id, text });
                }
                Some(_) => {}
                None => {
                    background_until = None;
                    self.execute(None, false)?;
                    emit(&HarnessEvent::BackgroundChanged { running: false });
                }
            }
        }
    }
}

fn run_shell(line: &str) -> String {
    let (shell, option) = match cfg!(windows) {
        true => ("cmd", "/C"),
        false => ("sh", "-c"),
    };
    let output = Command::new(shell).args([option, line]).output();
    let output = output.expect("the system has a shell");
    let text = [output.stdout, output.stderr].concat();
    String::from_utf8_lossy(&text).trim().to_owned()
}

fn call_meridian_tool(args: &str) -> String {
    let args: Value = serde_json::from_str(args).expect("JSON");
    let mut server = Command::new("meridian");
    call_tool(server.arg("mcp"), &json!({ "args": args }), &Value::Null)
}

/// One call at an MCP server of its own, which ends with its stdin. `meta` says whose it is, where the CLI says it.
fn call_tool(server: &mut Command, arguments: &Value, meta: &Value) -> String {
    let mut params = json!({ "name": "meridian", "arguments": arguments });
    if !meta.is_null() {
        params["_meta"] = meta.clone();
    }
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    let server = server.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut server = server.spawn().expect("the MCP server");
    let mut stdin = server.stdin.take().expect("it is piped");
    writeln!(stdin, "{call}").expect("the MCP server reads this");
    let stdout = server.stdout.take().expect("it is piped");
    let mut answer = String::new();
    let read = BufReader::new(stdout).read_line(&mut answer);
    read.expect("the MCP server answers");
    drop(stdin);
    let _ = server.wait();
    answer.trim().to_owned()
}

/// Not `println!`, which panics once the terminal is gone.
fn show(line: &str) {
    let _ = writeln!(stdout(), "{line}");
}

/// The parts of Claude's TUI that Meridian's hooks and MCP server meet.
struct Claude {
    session: String,
    settings: Value,
    server: Value,
    /// Its MCP server's stdin.
    tool: Option<ChildStdin>,
    calls: u32,
}

impl Claude {
    fn new(options: &Options) -> Self {
        let json = |name| {
            let value = options.value(name).map(serde_json::from_str);
            value.map_or(Value::Null, |value| value.expect("JSON"))
        };
        let session = options.value("--session-id");
        let session = session.or(options.value("--resume")).unwrap_or_default();
        Self {
            session: session.to_owned(),
            settings: json("--settings"),
            server: json("--mcp-config")["mcpServers"]["meridian"].take(),
            tool: None,
            calls: 0,
        }
    }

    fn command(&self, told: &Value, session: &str) -> Command {
        let mut command = Command::new(told["command"].as_str().expect("a program"));
        let args = told["args"].as_array().into_iter().flatten();
        command
            .args(args.filter_map(Value::as_str))
            .env("CLAUDE_CODE_SESSION_ID", session);
        command
    }

    /// What the hook answers, if anything.
    fn hook(&self, event: &str, mut payload: Value) -> Option<Value> {
        let hook = &self.settings["hooks"][event][0]["hooks"][0];
        payload["session_id"] = json!(self.session);
        payload["hook_event_name"] = json!(event);
        let mut command = self.command(hook, &self.session);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().expect("the hook");
        let mut stdin = child.stdin.take().expect("it is piped");
        write!(stdin, "{payload}").expect("the hook reads this");
        drop(stdin);
        let output = child.wait_with_output().expect("the hook ends");
        serde_json::from_slice(&output.stdout).ok()
    }

    /// One command line at it. False when it isn't one of these.
    fn act(&mut self, line: &str) -> bool {
        let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
        match name {
            "move" => {
                let (session, source) = rest.split_once(' ').expect("a session and a source");
                self.session = session.to_owned();
                let answer = self.hook("SessionStart", json!({ "source": source }));
                show(&json!({ "moved": answer }).to_string());
            }
            "cli" => self.run(&self.session, rest),
            "cli-as" => {
                let (session, args) = rest.split_once(' ').expect("a session and arguments");
                self.run(session, args);
            }
            "tool" => {
                self.announce(rest);
                self.call(rest);
            }
            "hook" => {
                self.announce(rest);
                show("announced");
            }
            "bare-tool" => self.call(rest),
            "mcp" => self.send(rest),
            _ => return false,
        }
        true
    }

    fn run(&self, session: &str, args: &str) {
        let args: Value = serde_json::from_str(args).expect("JSON");
        let told = json!({ "command": self.server["command"], "args": args });
        let output = self.command(&told, session).output().expect("Meridian");
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        show(&json!({ "ran": text.trim(), "code": output.status.code() }).to_string());
    }

    /// The next call's hook, whose every answer would change what Claude does with the call.
    fn announce(&self, input: &str) {
        let input: Value = serde_json::from_str(input).expect("JSON");
        let id = format!("toolu_{}", self.calls + 1);
        let payload = json!({ "tool_input": input, "tool_use_id": id });
        assert_eq!(self.hook("PreToolUse", payload), None);
    }

    fn call(&mut self, input: &str) {
        self.calls += 1;
        let input: Value = serde_json::from_str(input).expect("JSON");
        let meta = json!({ "claudecode/toolUseId": format!("toolu_{}", self.calls) });
        let params = json!({ "name": "meridian", "arguments": input, "_meta": meta });
        let (id, method) = (self.calls, "tools/call");
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.send(&request.to_string());
    }

    /// The answer is printed whenever it comes.
    fn send(&mut self, request: &str) {
        if self.tool.is_none() {
            // As Claude's: it names the conversation that the server was started in, for good.
            let mut command = self.command(&self.server, &self.session);
            command.stdin(Stdio::piped()).stdout(Stdio::piped());
            let mut server = command.spawn().expect("the MCP server");
            let lines = BufReader::new(server.stdout.take().expect("it is piped")).lines();
            self.tool = server.stdin.take();
            std::thread::spawn(move || {
                lines.map_while(Result::ok).for_each(|line| show(&line));
                let _ = server.wait();
            });
        }
        let tool = self.tool.as_mut().expect("it was just started");
        writeln!(tool, "{request}").expect("the MCP server reads this");
    }
}

fn client(session: &str) -> ChildStdin {
    let mut command = Command::new(std::env::current_exe().expect("this program"));
    command.args(["--follow", session]);
    follow(command, "")
}

/// As Meridian's plugin starts it. Says which process it is.
fn bridge() -> ChildStdin {
    let mut command = Command::new("meridian");
    command.arg("chat-bridge");
    follow(command, "client: ")
}

/// What a child that stays with this chat is told by, for as long as this is kept.
fn follow(mut command: Command, before: &'static str) -> ChildStdin {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut client = command.spawn().expect("a client");
    if !before.is_empty() {
        show(&format!("started {}", client.id()));
    }
    let lines = BufReader::new(client.stdout.take().expect("it is piped")).lines();
    let words = client.stdin.take().expect("it is piped");
    std::thread::spawn(move || {
        let lines = lines.map_while(Result::ok);
        lines.for_each(|line| show(&format!("{before}{line}")));
        let _ = client.wait();
        if !before.is_empty() {
            show(&format!("{before}\"gone\""));
        }
    });
    words
}

fn tui(options: &Options) {
    let mut claude = Claude::new(options);
    #[cfg(unix)]
    show_signals();
    show(&format!(
        "READY {} {}",
        std::process::id(),
        json!(options.0[1..])
    ));
    let mut clients = Vec::new();
    for line in stdin().lines().map_while(Result::ok) {
        match line.split_once(' ') {
            Some(("follow", session)) => clients.push(client(session)),
            None if line == "bridge" => clients.push(bridge()),
            Some(("say", word)) => {
                let client = clients.last_mut().expect("one that follows");
                writeln!(client, "{word}").expect("the client reads this");
            }
            None if line == "leave" => clients.clear(),
            Some(("exit", code)) => std::process::exit(code.parse().expect("a number")),
            Some(("env", name)) => show(&format!("{name} is {:?}", std::env::var(name).ok())),
            Some(("ask", asked)) => {
                let (session, request) = asked.split_once(' ').expect("a session and a request");
                let program = std::env::current_exe().expect("this program");
                let mut child = Command::new(program);
                let asked = child.args(["--ask", session, request]).status();
                assert!(asked.expect("this program again").success());
            }
            _ if claude.act(&line) => {}
            _ => show(&format!("got: {line}")),
        }
    }
}

#[cfg(unix)]
fn show_signals() {
    // SAFETY: the set and the size are plain data that outlive each call. Only this thread runs yet, so
    // every later one blocks these signals too, and one alone takes them.
    unsafe {
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGINT);
        libc::sigaddset(&mut signals, libc::SIGWINCH);
        // Without a handler macOS drops this one, even while it is blocked.
        extern "C" fn handler(_: i32) {}
        libc::signal(libc::SIGWINCH, handler as *const () as libc::sighandler_t);
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
        std::thread::spawn(move || {
            loop {
                let mut signal = 0;
                libc::sigwait(&signals, &mut signal);
                if signal == libc::SIGINT {
                    show("interrupted");
                    continue;
                }
                let mut size: libc::winsize = std::mem::zeroed();
                libc::ioctl(0, libc::TIOCGWINSZ, &mut size);
                show(&format!("window: {}x{}", size.ws_col, size.ws_row));
            }
        });
    }
}

fn main() {
    let program = std::env::args_os().next().unwrap_or_default();
    if Path::new(&program)
        .file_stem()
        .is_some_and(|it| it == "mars")
        && !std::env::args_os().any(|it| it == "launch-bundle")
    {
        return fake_mars::command();
    }
    // What a test wants of one that whoever starts it can give no arguments.
    let beside = std::fs::read_to_string(Path::new(&program).with_extension("args"));
    let beside: Vec<String> = beside.map_or_else(
        |_| Vec::new(),
        |it| serde_json::from_str(&it).expect("an array of arguments"),
    );
    let options = Options(std::env::args().chain(beside).collect());
    if options.has("--version") {
        return show("99.0.0 (a stand-in)");
    }
    if options.has("launch-bundle") {
        let values = |name: &str| options.values(name).map(str::to_owned).collect();
        return show(&fake_mars::launch_bundle(values).to_string());
    }
    if options.0.get(1).is_some_and(|it| it == "app-server") {
        if options.has("--stdio") {
            return fake_codex::headless();
        }
        let value = |name| options.value(name).expect("Codex's server is told this");
        let (url, secret) = (value("--listen"), value("--ws-token-sha256"));
        return fake_codex::server(url, secret, value("-c"));
    }
    match options.0.get(1).map(String::as_str) {
        Some("acp") => return fake_agy::server(),
        Some("serve") => return fake_opencode::server(),
        Some("-p") => return fake_agy::headless(options.value("--conversation")),
        Some("agents") => return fake_agy::agents(),
        Some("agentapi") => return fake_agy::send(&options.0[2..]),
        _ => {}
    }
    let mut args = options.0.iter();
    if let Some(directory) = args.find_map(|it| it.strip_prefix("--gemini_dir=")) {
        return fake_agy::tui(directory.as_ref(), &options.0[1..]);
    }
    if let Some(url) = options.value("--remote") {
        let secret = options.value("--remote-auth-token-env").expect("one");
        return fake_codex::tui(url, secret, options.value("resume"));
    }
    if let Some(url) = options.value("--server") {
        return fake_opencode::tui(url, options.value("--session"));
    }
    if let [_, option, session, request] = &options.0[..]
        && option == "--ask"
    {
        return fake_client::ask(session, request);
    }
    if let [_, option, session] = &options.0[..]
        && option == "--follow"
    {
        return fake_client::follow(session);
    }
    if options.has("--tui") {
        return tui(&options);
    }
    if options.has("--sleep-ms") {
        return std::thread::sleep(options.duration("--sleep-ms"));
    }
    let mut balloon = vec![0_u8; options.number("--alloc-mb") as usize * 1024 * 1024];
    for page in balloon.chunks_mut(4096) {
        page[0] = 1;
    }
    let _tool = options.value("--leave-sleep-ms").map(|sleep| {
        let mut tool = Command::new(std::env::current_exe().expect("this program"));
        tool.args(["--sleep-ms", sleep]).stdin(Stdio::null());
        tool.stdout(Stdio::null()).stderr(Stdio::null());
        tool.spawn().expect("this program again")
    });
    let (sender, lines) = channel();
    std::thread::spawn(move || {
        for line in stdin().lines() {
            let line = serde_json::from_str(&line.expect("text")).expect("a line of ours");
            let _ = sender.send(line);
        }
    });
    let mut agent = Agent {
        options,
        lines,
        waiting: VecDeque::new(),
    };
    let _closed = agent.work();
    std::thread::sleep(agent.options.duration("--linger-ms"));
    drop(balloon);
}
