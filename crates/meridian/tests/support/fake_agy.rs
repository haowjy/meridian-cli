//! As much of `agy` as a fork meets: `agy -p` with one JSON object a line both ways, and `agy acp`, which alone can fork.
//! With `FAKE_FORK_MS` that takes this long.
//!
//! And of its TUI, given `--gemini_dir`, what Meridian sees. `show ID` holds the lock of that conversation from then on.
//! `tool ID {...}` calls the `meridian` tool with this input, as an agent in that conversation does, and prints the answer.
//! `rules` prints those that the agent goes by. `save NAME TEXT` saves this in a file of the directory `config`, by a rename as
//! `agy` does. `env NAME` shows a variable. `bridge` starts what a plugin does, and prints what that hears.
//!
//! `prompt TEXT` begins a turn in the conversation that is shown, and `agy agentapi send-message` another, or waits for the end of the one
//! that runs. Before each call of the model it runs the hooks, puts in what they say and prints `MODEL [...]`, all that is new to the model. `go on` is one
//! more call, `late TEXT` a prompt beside a message that was left from before, and `end HOW` ends the turn: `normal`, `esc`, `fail` or `compact`. All of that is in its database, in the order in which the real one saves it.
//! With `FAKE_UNREACHABLE` nobody finds the server for that message.
//! `lose` has it ignore what the next hook says, `summarize` gives the model a summary in the place of the next that is put in, `unread` leaves the next message where it is and says so,
//! and `later` takes it in only once a turn has ended. `rename TABLE FROM TO` is what a new version may do to a column.
//!
//! It begins, as `agents` too, by moving what an older `agy` kept elsewhere into `config` of its home, unless it did so before.
//! `FAKE_NEVER_SET_UP` keeps `agents` from that.

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Write, stdin, stdout};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

const TOKEN: &str = "ANTIGRAVITY_SERVER_CSRF_TOKEN";

pub fn agents() {
    if std::env::var_os("FAKE_NEVER_SET_UP").is_none() {
        migrate(&std::env::home_dir().expect("a home").join(".gemini"));
    }
}

/// The links back lead to where the files are now, by their whole paths.
fn migrate(home: &Path) {
    let (old, config) = (home.join("antigravity-cli"), home.join("config"));
    std::fs::create_dir_all(&old).expect("a directory");
    std::fs::create_dir_all(config.join("projects")).expect("a directory");
    let servers = config.join("mcp_config.json");
    if !servers.exists() {
        File::create(servers).expect("a file");
    }
    let done = config.join(".migrated");
    if done.exists() {
        return;
    }
    for name in ["rules", "hooks.json"] {
        let (from, to) = (old.join(name), config.join(name));
        if std::fs::rename(&from, &to).is_ok() {
            // Not everybody may on Windows, and agy goes on then too.
            #[cfg(unix)]
            std::os::unix::fs::symlink(&to, &from).expect("a link");
        }
    }
    File::create(done).expect("a file");
}

enum Heard {
    Typed(String),
    /// To a conversation.
    Sent(String, String),
}

pub fn tui(directory: &Path, args: &[String]) {
    migrate(directory);
    let (sender, heard) = channel();
    let typed = sender.clone();
    serve(directory, move |to, text| {
        sender
            .send(Heard::Sent(to, text))
            .expect("the TUI is there");
    });
    std::thread::spawn(move || {
        for line in stdin().lines().map_while(Result::ok) {
            typed.send(Heard::Typed(line)).expect("the TUI is there");
        }
        std::process::exit(0);
    });
    say_line(&format!("READY {} {}", std::process::id(), json!(args)));
    let plugin = directory.join(".meridian-next/meridian-next-chat");
    let mut lock = None;
    let mut chat = Conversation::new(directory, "");
    for it in heard {
        let line = match it {
            Heard::Sent(to, text) => {
                // The real one runs a turn in one that was just left, where the hook finds nothing for it.
                if to == chat.id && std::mem::take(&mut chat.comes_later) {
                    chat.later.push(text);
                    say_line("LATER");
                } else if to == chat.id {
                    chat.unread.push(text);
                    chat.read_messages();
                }
                continue;
            }
            Heard::Typed(line) => line,
        };
        let (name, rest) = line.split_once(' ').unwrap_or((&line, ""));
        match name {
            "show" => {
                let presence = directory.join("antigravity-cli/presence");
                std::fs::create_dir_all(&presence).expect("a directory for the locks");
                let mut open = File::options();
                open.read(true).write(true).create(true).truncate(true);
                let file = open
                    .open(presence.join(format!("{rest}.lock")))
                    .expect("a lock");
                file.try_lock().expect("nobody has this conversation");
                lock.replace(file);
                chat = Conversation::new(directory, rest);
            }
            "prompt" => chat.begin(Some(rest)),
            "late" => {
                chat.typed_late = Some(rest.to_owned());
                chat.begin(None);
            }
            "go" => chat.call(),
            "end" => chat.end(rest),
            "lose" => chat.loses = true,
            "summarize" => chat.summarizes = true,
            "unread" => chat.leaves_unread = true,
            "later" => chat.comes_later = true,
            "rename" => {
                let names: Vec<_> = rest.split(' ').collect();
                let [table, from, to] = names[..] else {
                    panic!("{rest}");
                };
                let ask = format!("ALTER TABLE {table} RENAME COLUMN {from} TO {to}");
                chat.saved().execute_batch(&ask).expect("another name");
            }
            "tool" => {
                let (id, input) = rest.split_once(' ').expect("a conversation and an input");
                say_line(&call(&plugin, id, input));
            }
            "rules" => {
                let rules = std::fs::read_to_string(plugin.join("rules/1.md"));
                say_line(&json!(rules.unwrap_or_default()).to_string());
            }
            "save" => {
                let (name, text) = rest.split_once(' ').expect("a name and a text");
                let config = directory.join("config");
                let temporary = config.join("temporary");
                std::fs::write(&temporary, text).expect("a file");
                std::fs::rename(temporary, config.join(name)).expect("a rename");
                say_line("saved");
            }
            "bridge" => {
                let program = &servers(&plugin)["command"];
                let mut bridge = Command::new(program.as_str().expect("a program"));
                let bridge = bridge.arg("chat-bridge").stdin(Stdio::piped());
                let mut bridge = bridge.stdout(Stdio::piped()).spawn().expect("a bridge");
                let mut heard = String::new();
                let lines = bridge.stdout.take().expect("it is piped");
                let read = BufReader::new(lines).read_line(&mut heard);
                read.expect("the bridge says something");
                let _ = bridge.wait();
                say_line(heard.trim());
            }
            "env" => say_line(&json!(std::env::var(rest).ok()).to_string()),
            "exit" => std::process::exit(rest.parse().expect("a number")),
            _ => panic!("what is {line}?"),
        }
    }
}

/// As the real one does, it says on Linux nowhere how to reach it, and elsewhere in a file.
fn serve(directory: &Path, heard: impl Fn(String, String) + Send + 'static) {
    if std::env::var_os("FAKE_UNREACHABLE").is_some() {
        return;
    }
    let server = TcpListener::bind(("127.0.0.1", 0)).expect("a port");
    let port = server.local_addr().expect("it has one").port();
    let given = std::env::var(TOKEN).ok();
    if cfg!(not(target_os = "linux")) {
        assert!(given.is_none(), "it would write it down");
        let servers = directory.join("antigravity-cli/daemon");
        std::fs::create_dir_all(&servers).expect("a directory");
        let about = json!({ "pid": std::process::id(), "httpPort": port, "csrfToken": "its-own" });
        std::fs::write(servers.join(format!("cli_{port}.json")), about.to_string())
            .expect("a file");
    }
    let token = given.unwrap_or_else(|| "its-own".to_owned());
    std::thread::spawn(move || {
        for stream in server.incoming() {
            let mut stream = stream.expect("a client");
            let mut line = String::new();
            let read = BufReader::new(&stream).read_line(&mut line);
            read.expect("it says something");
            let said: [String; 3] = serde_json::from_str(&line).expect("three texts");
            let [given, to, text] = said;
            let is_let_in = given == token;
            if is_let_in {
                heard(to, text);
            }
            writeln!(stream, "{is_let_in}").expect("it reads this");
        }
    });
}

/// `agy agentapi send-message ID TEXT`.
pub fn send(args: &[String]) {
    let [command, to, text] = args else {
        panic!("not three arguments");
    };
    assert_eq!(command, "send-message");
    let variable = |name: &str| std::env::var(name).expect("the way in");
    let address = variable("ANTIGRAVITY_LS_ADDRESS");
    let token = variable("ANTIGRAVITY_CSRF_TOKEN");
    let mut server =
        TcpStream::connect(address.replace("localhost", "127.0.0.1")).expect("a server");
    writeln!(server, "{}", json!([token, to, text])).expect("it reads this");
    let mut answer = String::new();
    let read = BufReader::new(server).read_line(&mut answer);
    read.expect("it answers");
    std::process::exit(i32::from(answer.trim() != "true"));
}

struct Conversation {
    id: String,
    directory: PathBuf,
    /// None before the first prompt.
    saved: Option<Connection>,
    typed: String,
    /// The hook is asked before this is saved.
    typed_late: Option<String>,
    /// The number of the next call in the turn that runs.
    calls: Option<u32>,
    unread: Vec<String>,
    leaves_unread: bool,
    later: Vec<String>,
    comes_later: bool,
    loses: bool,
    summarizes: bool,
    /// Up to this step the model knows all.
    asked: i64,
}

impl Conversation {
    fn new(directory: &Path, id: &str) -> Self {
        let mut it = Self {
            id: id.to_owned(),
            directory: directory.to_owned(),
            saved: None,
            typed: String::new(),
            typed_late: None,
            calls: None,
            unread: Vec::new(),
            leaves_unread: false,
            later: Vec::new(),
            comes_later: false,
            loses: false,
            summarizes: false,
            asked: -1,
        };
        if it.path().exists() {
            it.asked = it.last("steps");
        }
        it
    }

    fn path(&self) -> PathBuf {
        let saved = self.directory.join("antigravity-cli/conversations");
        saved.join(format!("{}.db", self.id))
    }

    fn saved(&mut self) -> &Connection {
        let path = self.path();
        self.saved.get_or_insert_with(|| {
            std::fs::create_dir_all(path.parent().expect("a directory")).expect("a directory");
            let saved = Connection::open(path).expect("a database");
            let made = saved.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE IF NOT EXISTS steps (idx integer PRIMARY KEY, step_type integer, step_payload blob);
                 CREATE TABLE IF NOT EXISTS executor_metadata (idx integer PRIMARY KEY, data blob);",
            );
            made.expect("its tables");
            saved
        })
    }

    fn last(&mut self, table: &str) -> i64 {
        let ask = format!("SELECT ifnull(max(idx), -1) FROM {table}");
        let last = self.saved().query_row(&ask, [], |it| it.get(0));
        last.expect("a number")
    }

    fn step(&mut self, kind: i64, text: &str) {
        let step = self.last("steps") + 1;
        let row = params![step, kind, text.as_bytes()];
        let saved = self.saved();
        let done = saved.execute("INSERT INTO steps VALUES (?1, ?2, ?3)", row);
        done.expect("a row");
    }

    fn begin(&mut self, typed: Option<&str>) {
        assert_eq!(self.calls, None, "a turn runs");
        if let Some(typed) = typed {
            self.typed = typed.to_owned();
            self.step(14, typed);
        }
        self.calls = Some(0);
        self.call();
    }

    fn read_messages(&mut self) {
        if self.calls.is_some() || self.unread.is_empty() {
            return;
        }
        match std::mem::take(&mut self.leaves_unread) {
            true => say_line("UNREAD"),
            false => self.begin(None),
        }
    }

    fn call(&mut self) {
        let number = self.calls.expect("a turn runs");
        self.calls = Some(number + 1);
        let payload = json!({
            "conversationId": self.id,
            "rootConversationId": self.id,
            "invocationNum": number,
            "lastUserInput": self.typed,
        });
        let texts = self.ask_hooks(&payload);
        for text in &texts {
            self.step(101, text);
        }
        for text in std::mem::take(&mut self.unread) {
            self.step(101, &text);
        }
        if let Some(typed) = self.typed_late.take() {
            self.step(14, &typed);
        }
        if !texts.is_empty() && std::mem::take(&mut self.summarizes) {
            self.step(23, "a summary");
            self.asked = self.last("steps");
        }
        let asked = self.asked;
        self.asked = self.last("steps");
        // Whatever its columns are called.
        let ask = "SELECT * FROM steps WHERE idx > ?1 ORDER BY idx";
        let mut new = self.saved().prepare(ask).expect("a query");
        let new = new.query_map([asked], |it| Ok((it.get(1)?, it.get(2)?)));
        let new = new.expect("rows").map(|it| it.expect("a row"));
        let new = new.filter(|it: &(i64, Vec<u8>)| it.0 != 15);
        let new: Vec<_> = new
            .map(|it| String::from_utf8(it.1).expect("text"))
            .collect();
        say_line(&format!("MODEL {}", json!(new)));
    }

    fn ask_hooks(&mut self, payload: &Value) -> Vec<String> {
        let plugin = self.directory.join(".meridian-next/meridian-next-chat");
        let hooks = std::fs::read(plugin.join("hooks.json")).expect("Meridian's plugin");
        let hooks: Value = serde_json::from_slice(&hooks).expect("JSON");
        let hook = &hooks["meridian-next-chat"]["PreInvocation"][0]["command"];
        let hook = hook.as_str().expect("a command");
        let mut hook = shell(hook)
            .env_remove(TOKEN)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("a shell");
        let mut input = hook.stdin.take().expect("it is piped");
        write!(input, "{payload}").expect("it reads this");
        drop(input);
        let said = hook.wait_with_output().expect("it ends");
        assert!(said.status.success());
        if said.stdout.is_empty() || std::mem::take(&mut self.loses) {
            return Vec::new();
        }
        let mut said: Value = serde_json::from_slice(&said.stdout).expect("JSON");
        let steps = said["injectSteps"].take();
        let steps = steps.as_array().expect("steps").iter();
        steps
            .map(|it| it["systemMessage"]["systemMessage"].as_str())
            .map(|it| it.expect("a text").to_owned())
            .collect()
    }

    fn end(&mut self, how: &str) {
        self.calls.take().expect("a turn runs");
        let reason = match how {
            "normal" => {
                self.step(15, "an answer");
                4
            }
            "esc" => 2,
            "compact" => {
                self.step(23, "a summary");
                self.asked = self.last("steps");
                9
            }
            "fail" => 1,
            _ => panic!("what is {how}?"),
        };
        let turn = self.last("executor_metadata") + 1;
        let step = u8::try_from(self.last("steps")).expect("few steps");
        assert!(step < 128, "it would take two bytes");
        let data = [8, reason, 24, step];
        let row = params![turn, &data[..]];
        let done = self
            .saved()
            .execute("INSERT INTO executor_metadata VALUES (?1, ?2)", row);
        done.expect("a row");
        self.unread.append(&mut self.later);
        self.read_messages();
    }
}

fn shell(command: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut shell = Command::new("cmd");
        shell.arg("/c").raw_arg(format!("\"{command}\""));
        shell
    }
    #[cfg(not(windows))]
    {
        let mut shell = Command::new("sh");
        shell.args(["-c", command]);
        shell
    }
}

/// How Meridian's MCP server is started.
fn servers(plugin: &Path) -> Value {
    let servers = std::fs::read(plugin.join("mcp_config.json")).expect("Meridian's plugin");
    let mut servers: Value = serde_json::from_slice(&servers).expect("JSON");
    servers["mcpServers"]["meridian"].take()
}

fn call(plugin: &Path, id: &str, input: &str) -> String {
    let about = servers(plugin);
    let mut command = Command::new(about["command"].as_str().expect("a program"));
    let args = about["args"].as_array().expect("arguments");
    command.args(args.iter().filter_map(Value::as_str));
    let mut server = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the MCP server");
    let input: Value = serde_json::from_str(input).expect("JSON");
    let of = |name: &str| format!("antigravity.google/{name}");
    let meta =
        json!({ of("root_conversation_id"): id, of("conversation_id"): "a-subagent-perhaps" });
    let params = json!({ "name": "meridian", "arguments": input, "_meta": meta });
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    let mut tool = server.stdin.take().expect("it is piped");
    writeln!(tool, "{call}").expect("the MCP server reads this");
    let mut answer = String::new();
    let lines = server.stdout.take().expect("it is piped");
    let read = BufReader::new(lines).read_line(&mut answer);
    read.expect("the MCP server answers");
    drop(tool);
    let _ = server.wait();
    answer.trim().to_owned()
}

/// Not `println!`, which panics once the terminal is gone.
fn say_line(line: &str) {
    let _ = writeln!(stdout(), "{line}");
}

fn lines() -> impl Iterator<Item = Value> {
    let lines = stdin().lines().map_while(Result::ok);
    lines.map(|line| serde_json::from_str(&line).expect("JSON"))
}

fn say(line: &Value) {
    writeln!(stdout(), "{line}").expect("the shim reads this");
}

pub fn server() {
    for asked in lines() {
        let result = match asked["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": 1,
                "agentCapabilities": { "sessionCapabilities": { "fork": {} } },
            }),
            Some("session/fork") => {
                let limit =
                    std::env::var("FAKE_FORK_MS").map_or(0, |it| it.parse().expect("a number"));
                std::thread::sleep(Duration::from_millis(limit));
                json!({ "sessionId": format!("forked-{}", std::process::id()) })
            }
            other => panic!("a fork needs no {other:?}"),
        };
        say(&json!({ "jsonrpc": "2.0", "id": asked["id"], "result": result }));
    }
}

pub fn headless(conversation: Option<&str>) {
    let new = || format!("begun-{}", std::process::id());
    let id = conversation.map_or_else(new, str::to_owned);
    say(&json!({ "event": "init", "conversation_id": id, "init": {} }));
    for message in lines() {
        let step = |step: Value| {
            let mut step = step;
            step["conversation_id"] = json!(id);
            say(&json!({ "event": "step_update", "step_update": step }));
        };
        step(json!({ "step_index": 0, "state": "DONE", "step_type": "user_input" }));
        let text = message["message"]["content"].as_str().expect("text");
        step(
            json!({ "step_index": 1, "state": "DONE", "step_type": "agent_response", "text_delta": text }),
        );
        let result = json!({ "conversation_id": id, "status": "SUCCESS", "response": text });
        say(&json!({ "event": "result", "result": result }));
    }
}
