//! What Claude runs when a chat's TUI is in another conversation or calls Meridian's tool. Claude waits for
//! it, so what it reports is on disk before anything else happens there.

use crate::client::{Client, unexpected};
use meridian::limits::Claim;
use meridian::wire::{ClientRequest, ClientResponse};
use meridian_engine::adapter::{ClaudeHook, read_claude_hook};
use serde_json::{Value, json};
use std::io;
use std::process::ExitCode;

/// A failure leaves the call of the tool without its conversation, and the daemon then refuses it.
pub async fn claude(event: &str) -> io::Result<ExitCode> {
    let client = Client::from_environment()?;
    if matches!(client.origin.claim, Claim::Owner | Claim::Python(_)) {
        // Not a session of ours.
        return Ok(ExitCode::SUCCESS);
    }
    let payload: Value = serde_json::from_reader(io::stdin())?;
    let unknown = || io::Error::other(format!("can't read Claude's {event} hook"));
    let hook = read_claude_hook(event, &payload).ok_or_else(unknown)?;
    let ClaudeHook {
        session_id: native_id,
        answer,
        shown,
    } = hook;
    let report = ClientRequest::ReportConversation { native_id, shown };
    let conflicted_with = match client.ask(report).await? {
        ClientResponse::ConversationReported {
            conflicted_with, ..
        } => conflicted_with,
        other => return Err(unexpected(&other)),
    };
    // Claude shows it to the person, and not to the agent.
    let warning = (shown && !conflicted_with.is_empty()).then(|| {
        let others = conflicted_with.join(", ");
        let text = format!(
            "Meridian: this conversation is open in another program too ({others}), and each may write \
             over the other. End one of them."
        );
        json!({ "systemMessage": text })
    });
    if let Some(answer) = answer.or(warning) {
        println!("{answer}");
    }
    Ok(ExitCode::SUCCESS)
}
