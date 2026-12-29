//! What a CLI, or Meridian's plugin in it, runs when a chat's TUI is in another conversation, and some also when they
//! call Meridian's tool. The CLI waits for it, so what it reports is on disk before anything else happens there.
//!
//! **The `PreToolUse` hook never answers about the call.** Any answer, even one that only changes the input, has a
//! say in the person's permissions.
//!
//! **A conversation is reported only by a child of the recorded TUI**, which the daemon asks the system about.
//! So the hooks run without a shell (`args` in the hook's settings), and the `meridian` tool can't report one.

use crate::client::{Client, unexpected};
use meridian::limits::Claim;
use meridian::wire::{ClientRequest, ClientResponse};
use meridian_engine::adapter::{HarnessKind, TuiHook, read_tui_hook};
use serde_json::{Value, json};
use std::io;
use std::process::ExitCode;

/// A failure leaves nobody knowing whose the call of the tool is, and the daemon then refuses it. Nothing
/// is ever answered about the call itself: an answer that changes its input makes Claude's auto mode refuse it,
/// and its manual mode run it unasked.
pub async fn run(cli: &str, event: &str) -> io::Result<ExitCode> {
    let client = Client::from_environment()?;
    if matches!(client.origin.claim, Claim::Owner | Claim::Python(_)) {
        // Not a session of ours.
        return Ok(ExitCode::SUCCESS);
    }
    let payload: Value = serde_json::from_reader(io::stdin())?;
    let unknown = || io::Error::other(format!("can't read {cli}'s {event} hook"));
    let kind = HarnessKind::named(cli);
    let hook = kind.and_then(|it| read_tui_hook(it, event, &payload));
    let hook = hook.ok_or_else(unknown)?;
    let TuiHook {
        session_id: native_id,
        shown,
        tool_use_id,
    } = hook;
    let report = ClientRequest::ReportConversation {
        native_id,
        shown,
        tool_use_id,
    };
    let conflicted_with = match client.ask(report).await? {
        ClientResponse::ConversationReported {
            conflicted_with, ..
        } => conflicted_with,
        other => return Err(unexpected(&other)),
    };
    // It is shown to the person, and not to the agent.
    if shown && !conflicted_with.is_empty() {
        let others = conflicted_with.join(", ");
        let text = format!(
            "Meridian: this conversation is open in another program too ({others}), and each may write \
             over the other. End one of them."
        );
        println!("{}", json!({ "systemMessage": text }));
    }
    Ok(ExitCode::SUCCESS)
}
