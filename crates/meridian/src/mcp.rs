//! `meridian-next mcp`: the `meridian` tool, for the agent whose harness starts this. JSON-RPC, a line each,
//! on stdin and stdout.
//!
//! **`meridian-next mcp` never takes the conversation from its environment**, which names the one that Claude started
//! the server in, for good. Codex names it in the call's `_meta`. Claude names only the call there
//! (`claudecode/toolUseId`), and its `PreToolUse` hook has reported before which conversation that call is from.

use crate::client::{Client, Preferences, code_of, usage_here};
use crate::command::{Command, JSON_USAGE, Reply, asks_for_help, asks_for_json, error_json};
use crate::hub_commands;
use meridian::limits::Origin;
use meridian_engine::adapter::caller_of_tool;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, Write};
use std::process::ExitCode;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, LocalSet, spawn_local};

const PROTOCOL: &str = "2025-11-25";
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const PARSE_ERROR: i32 = -32700;

/// Until the harness closes stdin. Calls run side by side: one may wait for an hour.
pub async fn serve() -> io::Result<ExitCode> {
    let (sender, mut lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    let serve = async {
        let mut calls: HashMap<String, AbortHandle> = HashMap::new();
        while let Some(line) = lines.recv().await {
            calls.retain(|_, call| !call.is_finished());
            if line.trim().is_empty() {
                continue;
            }
            let Ok(mut request) = serde_json::from_str::<Value>(&line) else {
                fail(&Value::Null, PARSE_ERROR, "this isn't JSON")?;
                continue;
            };
            if !request.is_object() {
                fail(
                    &Value::Null,
                    INVALID_REQUEST,
                    "a request is one JSON object",
                )?;
                continue;
            }
            let id = request["id"].take();
            let method = request["method"].as_str().unwrap_or_default().to_owned();
            let params = request["params"].take();
            match method.as_str() {
                "tools/call" if !id.is_null() => {
                    let key = id.to_string();
                    let call = spawn_local(async move {
                        if let Err(error) = answer_call(&id, params).await {
                            eprintln!("meridian-next: can't answer a call: {error}");
                        }
                    });
                    calls.insert(key, call.abort_handle());
                }
                // Whoever leaves before the daemon's answer has asked for nothing.
                "notifications/cancelled" => {
                    if let Some(call) = calls.remove(&params["requestId"].to_string()) {
                        call.abort();
                    }
                }
                _ if id.is_null() => {}
                "initialize" => {
                    let version = params["protocolVersion"].as_str().unwrap_or(PROTOCOL);
                    let result = json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "meridian", "version": meridian::wire::BUILD },
                    });
                    succeed(&id, result)?;
                }
                "ping" => succeed(&id, json!({}))?,
                "tools/list" => succeed(&id, json!({ "tools": [tool()] }))?,
                _ => fail(&id, METHOD_NOT_FOUND, &format!("no method {method}"))?,
            }
        }
        Ok(ExitCode::SUCCESS)
    };
    LocalSet::new().run_until(serve).await
}

fn say(message: Value) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{message}")?;
    out.flush()
}

fn succeed(id: &Value, result: Value) -> io::Result<()> {
    say(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn fail(id: &Value, code: i32, message: &str) -> io::Result<()> {
    let error = json!({ "code": code, "message": message });
    say(json!({ "jsonrpc": "2.0", "id": id, "error": error }))
}

fn tool() -> Value {
    json!({
        "name": "meridian",
        "description": "Start other agents, wait for their reports and send them messages. `args` are \
            the words of one command, such as [\"spawn\", \"show\", \"p1\"]. Start with [\"-h\"], which lists \
            the commands.",
        "inputSchema": {
            "type": "object",
            "properties": { "args": { "type": "array", "items": { "type": "string" } } },
            "required": ["args"],
        },
    })
}

async fn answer_call(id: &Value, params: Value) -> io::Result<()> {
    if params["name"] != "meridian" {
        return fail(id, INVALID_PARAMS, "the only tool here is meridian");
    }
    let args = params["arguments"]["args"].clone();
    let Ok(args) = serde_json::from_value::<Vec<String>>(args) else {
        return fail(id, INVALID_PARAMS, "args is a list of words");
    };
    let reply = perform(args, Origin::of_mcp_call(caller_of_tool(&params))).await;
    let content = json!([{ "type": "text", "text": reply.text }]);
    // One that hasn't finished yet is no error: the text says how it stands.
    let is_error = matches!(reply.code, 1 | 2);
    succeed(id, json!({ "content": content, "isError": is_error }))?;
    reply.confirm().await;
    Ok(())
}

async fn perform(mut args: Vec<String>, origin: io::Result<Origin>) -> Reply {
    if asks_for_help(&args) {
        return Reply::new(help_for(&args), false, 0);
    }
    let mut json = asks_for_json(&args);
    let help = help_for(&args);
    let preferences = Preferences::here().inspect(|it| json |= it.json);
    let is_hub = args.first().is_some_and(|it| it == "hub");
    let command = preferences.and_then(|preferences| match is_hub {
        true => hub_commands::parse_for_agent(args.split_off(1), &preferences)
            .map(|it| Program::Hub(Box::new(it))),
        false => Command::parse(args, &preferences).map(Program::Command),
    });
    let command = match command {
        Ok(command) => command,
        Err(problem) if json => return Reply::new(error_json("usage", &problem), json, 2),
        Err(problem) => {
            let text = format!("{problem}.\n{help}");
            return Reply::new(text, json, 2);
        }
    };
    let client = origin.map(|origin| Client {
        origin,
        machine: None,
        asks_person: false,
        may_start: true,
    });
    let reply = match (client, command) {
        (Ok(client), Program::Command(command)) => command.perform(client).await,
        (Ok(client), Program::Hub(command)) => command.perform(&client).await,
        (Err(error), _) => Err(error),
    };
    reply.unwrap_or_else(|error| match json {
        true => Reply::new(error_json(code_of(&error), &error.to_string()), json, 1),
        false => Reply::new(error.to_string(), json, 1),
    })
}

enum Program {
    Command(Command),
    Hub(Box<hub_commands::OwnCommand>),
}

fn usage() -> String {
    let commands = crate::command::summary_lines();
    let usage = format!(
        "Commands (`meridian <command> -h` for options):\n{commands}\n{}\n\n{JSON_USAGE}",
        hub_commands::AGENT_USAGE
    );
    usage_here(&usage)
}

fn help_for(args: &[String]) -> String {
    if args.first().is_some_and(|it| it == "hub") {
        let text = format!("{}\n\n{JSON_USAGE}", hub_commands::AGENT_USAGE);
        return usage_here(&text);
    }
    match crate::command::help_for(args) {
        Some(text) => usage_here(&format!("{text}\n\n{JSON_USAGE}")),
        None => usage(),
    }
}
