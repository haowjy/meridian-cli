//! Meridian's tool in a person's OpenCode chat: an MCP server in the configuration that the chat's own server is given by a
//! variable, so nothing of it is in the person's files. It has a name of its own beside theirs.
//!
//! **No permission rule goes with the tool.** Of OpenCode's rules the last that matches counts, and ours would come after the
//! person's own and undo their `deny`. So where theirs have OpenCode ask, the shim answers for this one tool ([`grant`]). What
//! they deny is never asked.

use super::{encoded, request};
use crate::contract::{HttpRequest, text};
use serde::Serialize;
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Result, Value, json};
use std::collections::BTreeMap;

const SERVER: &str = "meridian-next-chat";
/// As the model and the rules name it: the server and its one tool.
const TOOL: &str = "meridian-next-chat_meridian";

/// What is in it stays as the person wrote it, since the order of their rules has a meaning.
type Object = BTreeMap<String, Box<RawValue>>;

fn object(within: &Object, name: &str) -> Result<Object> {
    let found = within.get(name);
    found.map_or_else(
        || Ok(Object::new()),
        |found| serde_json::from_str(found.get()),
    )
}

fn put(within: &mut Object, name: &str, value: &impl Serialize) -> Result<()> {
    within.insert(name.to_owned(), to_raw_value(value)?);
    Ok(())
}

/// What the person has in the variable, if anything, with the tool, the model and what the agent is held to (`rules`).
pub(super) fn configured(
    theirs: Option<&str>,
    model: Option<&str>,
    meridian: &str,
    rules: &[Value],
) -> Result<String> {
    let mut config: Object = serde_json::from_str(theirs.unwrap_or("{}"))?;
    if let Some(model) = model {
        put(&mut config, "model", &model)?;
    }
    if !rules.is_empty() {
        let theirs = config.get("permissions").map(|it| it.get());
        let theirs: Vec<Value> = serde_json::from_str(theirs.unwrap_or("[]"))?;
        put(&mut config, "permissions", &[&theirs, rules].concat())?;
    }
    let mut mcp = object(&config, "mcp")?;
    let mut servers = object(&mcp, "servers")?;
    // It gets all of OpenCode's environment. In OpenCode's code mode the model would have to write a program to call it.
    let ours = json!({ "type": "local", "command": [meridian, "mcp"], "codemode": false });
    put(&mut servers, SERVER, &ours)?;
    put(&mut mcp, "servers", &servers)?;
    put(&mut config, "mcp", &mcp)?;
    serde_json::to_string(&config)
}

/// The answer to an event by which OpenCode asks whether the tool may run, as it does where the person's rules say so.
pub fn grant(event: &str) -> Option<HttpRequest> {
    // Most events are something else, and aren't read.
    if !event.contains("\"permission.asked\"") || !event.contains(TOOL) {
        return None;
    }
    let event: Value = serde_json::from_str(event).ok()?;
    let data = &event["data"];
    let is_it = event["type"] == "permission.asked" && data["action"] == TOOL;
    let id = text(data, "/id").filter(|_| is_it)?;
    let rest = format!("/permission/{}/reply", encoded(id));
    let once = json!({ "decision": "once" });
    Some(request(
        "POST",
        text(data, "/sessionID")?,
        &rest,
        Some(once),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_goes_into_the_persons_configuration() {
        let theirs = concat!(
            r#"{"mcp":{"servers":{"meridian":{"url":"theirs"}},"theirs":{"type":"local"}},"#,
            r#""permission":{"shell":{"git *":"allow","*":"ask","echo *":"allow"}}}"#
        );
        let with = configured(Some(theirs), None, "/bin/meridian-next", &[]).unwrap();
        let config: Value = serde_json::from_str(&with).unwrap();
        let ours = &config["mcp"]["servers"]["meridian-next-chat"];
        assert_eq!(ours["command"], json!(["/bin/meridian-next", "mcp"]));
        assert!(with.contains(r#"{"git *":"allow","*":"ask","echo *":"allow"}"#));
        assert!(configured(Some("{ // a comment\n}"), None, "m", &[]).is_err());
    }
}
