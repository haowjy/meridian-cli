//! The process that stays beside an agent to serve Meridian's one MCP tool on stdio.
//!
//! `meridian harness-mcp` execs it with one JSON argument. Every call starts the fixed
//! command in that argument with the agent's words after `--`. The Python process it starts
//! decides whether they may run, so this file must never judge, change or retry a call.

use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};

const PROTOCOL_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const OUTPUT_LIMIT: usize = 256 * 1024;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

#[derive(Deserialize)]
struct Config {
    tool: Value,
    command: Vec<String>,
    /// A call runs in the first that is a directory when it arrives, else in the last.
    dirs: Vec<PathBuf>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<Value>,
    method: Option<String>,
    params: Option<Box<RawValue>>,
}

#[derive(Deserialize)]
struct ToolCall {
    name: String,
    arguments: Option<Box<RawValue>>,
}

/// One call's process. The lock covers starting, killing and reaping, so a cancel either
/// prevents the start or signals a process that has not been reaped.
#[derive(Default)]
struct Call(Mutex<CallState>);

#[derive(Default)]
struct CallState {
    child: Option<Child>,
    /// Someone owns the reply: the call finished or was cancelled.
    ended: bool,
}

struct OutputPipes {
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

impl Call {
    /// Whether the caller now owns the reply. If so the process is killed or never starts.
    fn cancel(&self) -> bool {
        let mut state = lock(&self.0);
        if state.ended {
            return false;
        }
        state.ended = true;
        if let Some(child) = &mut state.child {
            let _ = child.kill();
        }
        true
    }

    /// Whether the caller now owns the reply, as in `cancel`.
    fn finish(&self) -> bool {
        !std::mem::replace(&mut lock(&self.0).ended, true)
    }

    fn start(&self, command: &mut Command) -> Option<io::Result<OutputPipes>> {
        let mut state = lock(&self.0);
        if state.ended {
            return None;
        }
        Some(command.spawn().map(|mut child| {
            let pipes = OutputPipes {
                stdout: child.stdout.take(),
                stderr: child.stderr.take(),
            };
            state.child = Some(child);
            pipes
        }))
    }

    fn reap(&self) -> Option<io::Result<i32>> {
        let pid = lock(&self.0).child.as_ref()?.id();
        wait_until_exited(pid as libc::pid_t);
        let mut state = lock(&self.0);
        // Shutdown can win the race while the worker drains the pipes or waits.
        Some(state.child.take()?.wait().map(|status| {
            status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(0))
        }))
    }
}

struct Server {
    config: Config,
    calls: Mutex<HashMap<String, Arc<Call>>>,
    /// macOS marks a new pipe close-on-exec in a second step. Starting one child at a time
    /// keeps another call's pipes out of it, which would delay that call's end of output.
    starting: Mutex<()>,
    stdout: Mutex<io::Stdout>,
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let config = match (args.next(), args.next()) {
        (Some(arg), None) if arg == "version" => {
            println!("{}", meridian_sync::version());
            return ExitCode::SUCCESS;
        }
        (Some(arg), None) => serde_json::from_str::<Config>(&arg).ok(),
        _ => None,
    };
    let Some(config) = config.filter(|c| !c.command.is_empty() && !c.dirs.is_empty()) else {
        eprintln!("meridian-mcp is started by `meridian harness-mcp`; it takes no commands");
        return ExitCode::from(2);
    };
    keep_open_files_from_children();
    let server = Arc::new(Server {
        config,
        calls: Mutex::default(),
        starting: Mutex::default(),
        stdout: Mutex::new(io::stdout()),
    });
    if let Err(error) = stop_on_signals(&server) {
        eprintln!("meridian-mcp: can't handle signals: {error}");
        return ExitCode::FAILURE;
    }

    let mut stdin = io::stdin().lock();
    let mut line = Vec::new();
    while matches!(stdin.read_until(b'\n', &mut line), Ok(1..)) {
        server.receive(&line);
        line.clear();
    }
    server.stop()
}

impl Server {
    fn receive(self: &Arc<Self>, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        let Ok(message) = serde_json::from_str::<Message>(&text) else {
            return self.send(&json!({
                "jsonrpc": "2.0",
                "method": "notifications/message",
                "params": {"level": "error", "logger": "meridian", "data": "Unreadable message"},
            }));
        };
        let Some(method) = message.method else { return };
        let params = message.params.as_deref();
        let Some(id) = message.id else {
            if method == "notifications/cancelled" {
                self.cancel(&params_value(params)["requestId"]);
            }
            return;
        };
        match method.as_str() {
            "initialize" => self.reply(&id, initialize(&params_value(params))),
            "ping" => self.reply(&id, json!({})),
            "tools/list" => self.reply(&id, json!({"tools": [self.config.tool]})),
            "tools/call" => self.call(id, params),
            // The Python server advertises these too, always empty.
            "prompts/list" => self.reply(&id, json!({"prompts": []})),
            "resources/list" => self.reply(&id, json!({"resources": []})),
            "resources/templates/list" => self.reply(&id, json!({"resourceTemplates": []})),
            _ => self.fail(&id, METHOD_NOT_FOUND, "Method not found"),
        }
    }

    fn call(self: &Arc<Self>, id: Value, params: Option<&RawValue>) {
        let call = params.and_then(|p| serde_json::from_str::<ToolCall>(p.get()).ok());
        let Some(ToolCall { name, arguments }) = call else {
            return self.fail(&id, INVALID_PARAMS, "Invalid request parameters");
        };
        if self.config.tool["name"] != name.as_str() {
            return self.reply(&id, tool_result(&format!("Unknown tool: {name}"), true));
        }
        let words = call_words(arguments.as_deref().map_or("{}", RawValue::get));
        let call = Arc::new(Call::default());
        lock(&self.calls).insert(id.to_string(), Arc::clone(&call));
        let worker = {
            let (server, id, call) = (Arc::clone(self), id.clone(), Arc::clone(&call));
            thread::Builder::new().spawn(move || {
                let result = server.run(&call, &words);
                server.forget(&id, &call);
                if call.finish() {
                    server.reply(&id, result);
                }
            })
        };
        if let Err(error) = worker {
            self.forget(&id, &call);
            self.reply(&id, self.tool_error(&os_error(&error)));
        }
    }

    fn run(&self, call: &Call, words: &[String]) -> Value {
        let (OutputPipes { stdout, stderr }, answer) = match self.start(call, words) {
            Some(Ok(started)) => started,
            Some(Err(text)) => return self.tool_error(&text),
            None => return Value::Null, // Cancelled, so the reply is not ours.
        };
        let (answer, stdout, stderr) = thread::scope(|scope| {
            let answer = scope.spawn(|| read_answer(answer));
            let stderr = scope.spawn(|| read_output(stderr));
            let stdout = read_output(stdout);
            (
                answer.join().unwrap_or(None),
                stdout,
                stderr.join().unwrap_or_default(),
            )
        });
        let code = match call.reap() {
            Some(Ok(code)) => code,
            Some(Err(error)) => return self.tool_error(&os_error(&error)),
            None => return Value::Null,
        };
        let output = format_result(&stdout, &stderr, code);
        match answer {
            Some(Answer { refused: None }) => tool_result(&output, false),
            Some(Answer { refused: Some(why) }) => self.tool_error(&why),
            None => self.tool_error(&format!(
                "Nothing ran: Meridian stopped before it checked this command. If it was \
                 upgraded or reinstalled since this session started, ask the person running \
                 the session to restart it.\n{output}"
            )),
        }
    }

    /// The output pipes and answer channel, or `None` when a cancel came first.
    fn start(
        &self,
        call: &Call,
        words: &[String],
    ) -> Option<Result<(OutputPipes, UnixStream), String>> {
        let _one_at_a_time = lock(&self.starting);
        let (answer, child_end) = match answer_channel() {
            Ok(ends) => ends,
            Err(error) => return Some(Err(os_error(&error))),
        };
        let program = &self.config.command[0];
        // Dropped on return with the child's end, which must close for `answer` to end.
        let mut command = Command::new(program);
        command
            .args(&self.config.command[1..])
            .args(words)
            .current_dir(self.directory())
            .stdin(Stdio::from(child_end))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Some(match call.start(&mut command)? {
            Ok(pipes) => Ok((pipes, answer)),
            // Python names the program after an OS error, and only then.
            Err(error) if error.raw_os_error().is_some() => {
                Err(format!("{}: '{program}'", os_error(&error)))
            }
            Err(error) => Err(os_error(&error)),
        })
    }

    fn directory(&self) -> &PathBuf {
        let dirs = &self.config.dirs;
        dirs.iter()
            .find(|dir| dir.is_dir())
            .unwrap_or(&dirs[dirs.len() - 1])
    }

    fn cancel(&self, id: &Value) {
        let call = lock(&self.calls).get(&id.to_string()).cloned();
        if call.is_some_and(|call| call.cancel()) {
            self.fail(id, 0, "Request cancelled");
        }
    }

    fn forget(&self, id: &Value, call: &Arc<Call>) {
        let mut calls = lock(&self.calls);
        let id = id.to_string();
        if calls.get(&id).is_some_and(|c| Arc::ptr_eq(c, call)) {
            calls.remove(&id);
        }
    }

    /// Kill every running call and exit. Holding the calls lock to the end lets none begin.
    fn stop(&self) -> ! {
        let calls = lock(&self.calls);
        for call in calls.values() {
            call.cancel();
        }
        for call in calls.values() {
            let _ = call.reap();
        }
        std::process::exit(0)
    }

    fn tool_error(&self, text: &str) -> Value {
        let name = self.config.tool["name"].as_str().unwrap_or_default();
        tool_result(&format!("Error executing tool {name}: {text}"), true)
    }

    fn reply(&self, id: &Value, result: Value) {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn fail(&self, id: &Value, code: i32, message: &str) {
        let error = json!({"code": code, "message": message});
        self.send(&json!({"jsonrpc": "2.0", "id": id, "error": error}));
    }

    fn send(&self, message: &Value) {
        let line = format!("{message}\n");
        let sent = {
            let mut stdout = lock(&self.stdout);
            stdout
                .write_all(line.as_bytes())
                .and_then(|()| stdout.flush())
        };
        if sent.is_err() {
            self.stop(); // The harness is gone.
        }
    }
}

fn initialize(params: &Value) -> Value {
    let latest = PROTOCOL_VERSIONS[PROTOCOL_VERSIONS.len() - 1];
    let version = params["protocolVersion"]
        .as_str()
        .filter(|asked| PROTOCOL_VERSIONS.contains(asked))
        .unwrap_or(latest);
    json!({
        "protocolVersion": version,
        "capabilities": {
            "experimental": {},
            "prompts": {"listChanged": false},
            "resources": {"subscribe": false, "listChanged": false},
            "tools": {"listChanged": false},
        },
        "serverInfo": {"name": "meridian", "version": meridian_sync::version()},
    })
}

/// What follows the fixed command: the agent's words, or input that holds no list of words,
/// which Python only explains. A model may send the list as a JSON string.
fn call_words(arguments: &str) -> Vec<String> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Args {
        List(Vec<String>),
        Text(String),
    }
    #[derive(Deserialize)]
    struct Arguments {
        args: Args,
    }
    let list = match serde_json::from_str::<Arguments>(arguments).map(|a| a.args) {
        Ok(Args::List(list)) => Some(list),
        Ok(Args::Text(text)) => serde_json::from_str(&text).ok(),
        Err(_) => None,
    };
    let (form, words) = match list {
        Some(list) => ("args", list),
        None => ("invalid", vec![arguments.to_owned()]),
    };
    // Without `--`, an older Meridian could read the words as its own options.
    [form.to_owned(), "--".to_owned()]
        .into_iter()
        .chain(words)
        .collect()
}

#[derive(Deserialize)]
struct Answer {
    refused: Option<String>,
}

/// Our end, and the child's stdin. The child writes its decision; it can read only end of file.
fn answer_channel() -> io::Result<(UnixStream, OwnedFd)> {
    let (ours, theirs) = UnixStream::pair()?;
    ours.shutdown(Shutdown::Write)?;
    Ok((ours, theirs.into()))
}

fn read_answer(mut channel: UnixStream) -> Option<Answer> {
    let mut text = String::new();
    channel.read_to_string(&mut text).ok()?;
    serde_json::from_str(&text).ok()
}

/// Keeps up to the limit but reads to the end, so a command with more to say never blocks.
fn read_output(stream: Option<impl Read>) -> String {
    let Some(mut stream) = stream else {
        return String::new();
    };
    let mut data = Vec::new();
    let _ = stream
        .by_ref()
        .take(OUTPUT_LIMIT as u64)
        .read_to_end(&mut data);
    let dropped = io::copy(&mut stream, &mut io::sink()).unwrap_or(0);
    let mut text = String::from_utf8_lossy(&data).into_owned();
    if dropped > 0 {
        text.push_str("\n[output truncated]");
    }
    text
}

/// The same text as `format_result` in `meridian/lib/mcp/server.py`.
fn format_result(stdout: &str, stderr: &str, code: i32) -> String {
    // Python's `str.strip` also drops these four separators.
    let blank = |text: &str| {
        text.chars()
            .all(|c| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
    };
    let mut parts = Vec::new();
    if !blank(stdout) {
        parts.push(stdout.trim_end_matches('\n').to_owned());
    }
    if !blank(stderr) {
        parts.push(format!("[stderr]\n{}", stderr.trim_end_matches('\n')));
    }
    parts.push(format!("[exit code {code}]"));
    parts.join("\n")
}

fn tool_result(text: &str, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// An error as Python words it.
fn os_error(error: &io::Error) -> String {
    let text = error.to_string();
    match error.raw_os_error() {
        Some(code) => {
            let suffix = format!(" (os error {code})");
            format!("[Errno {code}] {}", text.trim_end_matches(&suffix))
        }
        // The one problem a start reports before asking the OS.
        None if error.kind() == io::ErrorKind::InvalidInput => "embedded null byte".to_owned(),
        None => text,
    }
}

fn params_value(params: Option<&RawValue>) -> Value {
    params
        .and_then(|p| serde_json::from_str(p.get()).ok())
        .unwrap_or(Value::Null)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wait for the exit but leave the zombie, so the pid can't be reused before we forget it.
fn wait_until_exited(pid: libc::pid_t) {
    loop {
        // SAFETY: `info` is a plain C struct that waitid fills in.
        let done = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let flags = libc::WEXITED | libc::WNOWAIT;
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags)
        };
        if done == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

/// A harness may leak open files into this process. Its commands must not inherit them.
fn keep_open_files_from_children() {
    let Ok(entries) = std::fs::read_dir("/dev/fd") else {
        return;
    };
    let open: Vec<i32> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    for fd in open.into_iter().filter(|fd| *fd > 2) {
        // SAFETY: setting a flag on a number that may be closed only fails.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    // SAFETY: write is async-signal-safe, and the pipe stays open for good.
    unsafe {
        libc::write(
            SIGNAL_PIPE.load(Ordering::Relaxed),
            [0u8].as_ptr().cast(),
            1,
        )
    };
}

/// Handlers, not a blocked mask: children inherit a mask, but exec resets a handler.
fn stop_on_signals(server: &Arc<Server>) -> io::Result<()> {
    let (mut woken, wake) = UnixStream::pair()?;
    SIGNAL_PIPE.store(wake.as_raw_fd(), Ordering::Relaxed);
    std::mem::forget(wake);
    let server = Arc::clone(server);
    thread::Builder::new().spawn(move || {
        let _ = woken.read_exact(&mut [0u8]);
        server.stop();
    })?;
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let handler = on_signal as extern "C" fn(libc::c_int);
        // SAFETY: the handler only writes one byte to a pipe.
        if unsafe { libc::signal(signal, handler as libc::sighandler_t) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
