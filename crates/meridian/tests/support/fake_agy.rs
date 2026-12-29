//! As much of `agy` as a fork meets: `agy -p` with one JSON object a line both ways, and `agy acp`, which alone can fork.
//! With `FAKE_FORK_MS` that takes this long.
//!
//! And of its TUI, given `--gemini_dir`, what Meridian sees. `show ID` holds the lock of that conversation from then on.
//! `tool ID {...}` calls the `meridian` tool with this input, as an agent in that conversation does, and prints the answer.
//! `rules` prints those that the agent goes by. `save NAME TEXT` saves this in a file of the directory `config`, by a rename as
//! `agy` does. `env NAME` shows a variable. `bridge` starts what a plugin does, and prints what that hears.
//!
//! It begins, as `agents` too, by moving what an older `agy` kept elsewhere into `config` of its home, unless it did so before.
//! `FAKE_NEVER_SET_UP` keeps `agents` from that.

use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Write, stdin, stdout};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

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

pub fn tui(directory: &Path, args: &[String]) {
    migrate(directory);
    say_line(&format!("READY {} {}", std::process::id(), json!(args)));
    let plugin = directory.join(".meridian-next/meridian-next-chat");
    let mut lock = None;
    for line in stdin().lines().map_while(Result::ok) {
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
