//! What Codex asks its client to approve or to answer, and how each is allowed and declined.

use crate::contract::text;
use crate::events::shown_command;
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Approval {
    Command,
    FileChange,
    Permissions,
    /// Questions of the agent's.
    Questions,
    /// An MCP server's form or link, or the approval of a call to its tool.
    Elicitation,
}

impl Approval {
    /// None for any other request of the server's.
    pub(crate) fn of(method: &str) -> Option<Self> {
        match method {
            "item/commandExecution/requestApproval" => Some(Self::Command),
            "item/fileChange/requestApproval" => Some(Self::FileChange),
            "item/permissions/requestApproval" => Some(Self::Permissions),
            "item/tool/requestUserInput" => Some(Self::Questions),
            "mcpServer/elicitation/request" => Some(Self::Elicitation),
            _ => None,
        }
    }

    pub(crate) fn tool(self, params: &Value) -> &str {
        match self {
            Self::Command => "commandExecution",
            Self::FileChange => "fileChange",
            Self::Permissions => "permissions",
            Self::Questions => "requestUserInput",
            Self::Elicitation => text(params, "/serverName").unwrap_or("mcp"),
        }
    }

    /// A command as Codex's own TUI shows it. That names the host and the permissions too where it asks for those (`networkApprovalContext`,
    /// `additionalPermissions`), so with them all of the request is shown, as with input to a command that runs already.
    pub(crate) fn shown(self, params: &Value) -> Option<String> {
        const MINOR: &[&str] = &[
            "kind",
            "threadId",
            "turnId",
            "itemId",
            "approvalId",
            "startedAtMs",
            "environmentId",
            "cwd",
            "reason",
            "commandActions",
            "proposedExecpolicyAmendment",
            "proposedNetworkPolicyAmendments",
            "availableDecisions",
        ];
        let is_new = text(params, "/kind").is_none_or(|it| it == "command");
        (self == Self::Command && is_new)
            .then(|| shown_command(params, MINOR, text(params, "/reason")))?
    }

    /// The result to answer with. Never one that holds for longer than this request.
    pub(crate) fn answer(self, params: &Value, allow: bool, message: Option<&str>) -> Value {
        match self {
            Self::Command | Self::FileChange => {
                json!({ "decision": if allow { "accept" } else { "decline" } })
            }
            Self::Permissions => {
                let granted = match allow {
                    true => params["permissions"].clone(),
                    false => json!({}),
                };
                json!({ "permissions": granted, "scope": "turn" })
            }
            Self::Questions => {
                let questions = params["questions"].as_array().into_iter().flatten();
                let answers: Map<_, _> = questions
                    .filter_map(|question| text(question, "/id"))
                    .filter(|_| allow)
                    .map(|id| {
                        (
                            id.to_owned(),
                            json!({ "answers": [message.unwrap_or_default()] }),
                        )
                    })
                    .collect();
                json!({ "answers": answers })
            }
            Self::Elicitation if allow => json!({ "action": "accept", "content": {} }),
            Self::Elicitation => json!({ "action": "decline" }),
        }
    }

    /// Whether the person refuses something with this answer. Codex ends the turn as completed after some of these.
    pub(crate) fn is_no(self, answer: &Value) -> bool {
        let result = &answer["result"];
        let is_empty = |it: &Value| it.as_object().is_none_or(Map::is_empty);
        match self {
            Self::Command | Self::FileChange => {
                let decision = text(result, "/decision");
                matches!(decision, Some("decline" | "cancel")) || result["decision"].is_null()
            }
            Self::Permissions => is_empty(&result["permissions"]),
            Self::Questions => is_empty(&result["answers"]),
            Self::Elicitation => text(result, "/action") != Some("accept"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A person who isn't shown what else a command asks for allows it without knowing.
    #[test]
    fn a_command_is_shown_alone_only_where_it_is_all_that_is_asked_for() {
        let shown = |more: Value| {
            let mut params = json!({ "command": "curl x", "cwd": "/work", "reason": "to look" });
            let more = more.as_object().unwrap().clone();
            params.as_object_mut().unwrap().extend(more);
            Approval::Command.shown(&params)
        };
        let alone = Some("curl x (to look)".to_owned());
        assert_eq!(
            shown(json!({ "kind": "command", "additionalPermissions": null })),
            alone
        );
        for more in [
            json!({ "networkApprovalContext": { "host": "x", "protocol": "https" } }),
            json!({ "additionalPermissions": { "network": { "enabled": true } } }),
            json!({ "kind": "stdin" }),
        ] {
            assert_eq!(shown(more.clone()), None, "{more}");
        }
    }
}
