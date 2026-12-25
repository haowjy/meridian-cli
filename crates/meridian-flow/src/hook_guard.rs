//! Internal `PreToolUse` hook guard invoked by local CLIs (e.g. `agy acp`).
//!
//! Reads the hook payload JSON from stdin, checks whether the tool call targets
//! Flow's MCP server via `meridian_harness::acp::is_mcp_tool_allowed`, and writes
//! a single JSON decision line to stdout. Any parse error or unrecognized shape
//! fails closed with an explicit deny decision.

use std::io::{self, Read as _};

use anyhow::Result;
use meridian_harness::acp::{PermissionToolCall, is_mcp_tool_allowed};
use serde_json::{Value, json};

const DENY_REASON: &str = "Only Flow MCP tools are permitted in this session.";

fn deny_response() -> String {
    json!({
        "decision": "deny",
        "reason": DENY_REASON,
    })
    .to_string()
}

fn allow_response() -> String {
    json!({ "decision": "allow" }).to_string()
}

/// Evaluates an `agy` `PreToolUse` stdin payload and returns the decision JSON line.
///
/// Fails closed (returns a `deny` decision) when the payload is malformed or lacks
/// a `toolCall` object with a non-empty `name`.
pub fn evaluate_agy_pre_tool_use(stdin_json: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(stdin_json) else {
        return deny_response();
    };
    let Some(tool_call_obj) = value.get("toolCall").and_then(Value::as_object) else {
        return deny_response();
    };
    let Some(name) = tool_call_obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return deny_response();
    };

    let tool_call_id = tool_call_obj
        .get("toolCallId")
        .or_else(|| tool_call_obj.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tool_call = PermissionToolCall {
        tool_call_id,
        name: name.to_owned(),
        args: tool_call_obj.get("args").cloned().unwrap_or(Value::Null),
        raw_input: tool_call_obj
            .get("rawInput")
            .cloned()
            .unwrap_or(Value::Null),
    };

    let allowed = [String::from("flow")];
    if is_mcp_tool_allowed(&tool_call, &allowed) {
        allow_response()
    } else {
        deny_response()
    }
}

/// Runs the `hook-guard` subcommand, reading stdin and printing the JSON decision.
///
/// Always prints a valid decision JSON line and exits 0 (even on stdin read error or
/// unknown harness) because `agy` fails open on missing/invalid JSON output.
pub fn run(harness: &str) -> Result<()> {
    let mut stdin_buf = String::new();
    let response = if io::stdin().read_to_string(&mut stdin_buf).is_err() {
        deny_response()
    } else {
        match harness {
            "agy" => evaluate_agy_pre_tool_use(&stdin_buf),
            _ => deny_response(),
        }
    };
    println!("{response}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_decision(raw: &str) -> Value {
        serde_json::from_str(raw).expect("guard output must be valid JSON")
    }

    #[test]
    fn denies_native_agy_tools() {
        let cases = [
            json!({
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "id": "call_1",
                    "name": "read_file",
                    "args": { "Path": "/tmp/secret.txt" }
                }
            }),
            json!({
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "id": "call_2",
                    "name": "run_command",
                    "args": { "CommandLine": "echo hi" }
                }
            }),
            json!({
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "id": "call_3",
                    "name": "write_file",
                    "args": { "Path": "/tmp/out.txt", "Content": "x" }
                }
            }),
        ];

        for payload in cases {
            let out = parse_decision(&evaluate_agy_pre_tool_use(&payload.to_string()));
            assert_eq!(out["decision"], "deny", "payload={payload}");
            assert_eq!(out["reason"], DENY_REASON);
        }
    }

    #[test]
    fn denies_non_flow_mcp_tools() {
        let user_global = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "call_4",
                "name": "mcp_meridian_meridian",
                "args": { "args": ["-h"] }
            }
        });
        let other_server = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "call_5",
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "other",
                    "ToolName": "ping",
                    "Arguments": {}
                }
            }
        });

        for payload in [user_global, other_server] {
            let out = parse_decision(&evaluate_agy_pre_tool_use(&payload.to_string()));
            assert_eq!(out["decision"], "deny", "payload={payload}");
            assert_eq!(out["reason"], DENY_REASON);
        }
    }

    #[test]
    fn allows_flow_mcp_tools() {
        let exact = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "call_6",
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "flow",
                    "ToolName": "flow_echo",
                    "Arguments": { "message": "ok" }
                }
            }
        });
        let hashed = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "toolCallId": "call_7",
                "name": "call_mcp_tool",
                "args": {
                    "ServerName": "flow_a1b2c3d4",
                    "ToolName": "flow_echo",
                    "Arguments": {}
                }
            }
        });

        for payload in [exact, hashed] {
            let out = parse_decision(&evaluate_agy_pre_tool_use(&payload.to_string()));
            assert_eq!(out, json!({ "decision": "allow" }), "payload={payload}");
        }
    }

    #[test]
    fn fails_closed_on_malformed_or_empty_stdin() {
        for raw in [
            "",
            "   ",
            "not json",
            "{}",
            r#"{"toolCall":null}"#,
            r#"{"toolCall":{}}"#,
            r#"{"toolCall":{"name":""}}"#,
        ] {
            let out = parse_decision(&evaluate_agy_pre_tool_use(raw));
            assert_eq!(out["decision"], "deny", "raw={raw:?}");
            assert_eq!(out["reason"], DENY_REASON);
        }
    }
}
