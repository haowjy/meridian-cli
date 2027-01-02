//! What a CLI, or Meridian's plugin in it, runs when a chat's TUI is in another conversation, and some also when they
//! call Meridian's tool. The CLI waits for it, so what it reports is on disk before anything else happens there.
//!
//! **No `PreToolUse` hook has a call run.** Any answer but a refusal, even one that only changes the input, has a say in the person's
//! permissions. Refusals are [`decide`]'s, by what the agent is held to.
//!
//! **A conversation is reported only by a child of the recorded TUI**, which the daemon asks the system about.
//! So the hooks run without a shell (`args` in the hook's settings), and the `meridian` tool can't report one.

use crate::client::{Client, unexpected};
use meridian::limits::{Audience, Claim};
use meridian::policy_file::read_policy;
use meridian::transport::Home;
use meridian::wire::{ClientRequest, ClientResponse, LeftBehind};
use meridian_engine::adapter::{
    self, HarnessKind, HookRefusal, TuiHook, cannot_decide, read_tui_hook,
};
use meridian_engine::policy::DECIDES_WITHIN_SECS;
use serde_json::{Value, json};
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;
use tokio::time::timeout;

/// Whether the agent may make this call, by the policy in this file. **It fails closed**: a CLI takes a hook that breaks off or is late
/// for one that has nothing to say, so this refuses whatever it can't decide on, in time.
pub fn decide(cli: &str, policy: &str) -> ExitCode {
    let Some(kind) = HarnessKind::named(cli) else {
        return refuse(HookRefusal::Fail(format!(
            "Meridian doesn't know the CLI {cli}, and so refuses this call"
        )));
    };
    let (sender, decided) = mpsc::channel();
    let policy = PathBuf::from(policy);
    std::thread::spawn(move || {
        let decide = || -> io::Result<_> {
            let policy = read_policy(&policy)?;
            let payload = serde_json::from_reader(io::stdin())?;
            Ok(adapter::decide(kind, &policy, &payload))
        };
        let refusal = decide().unwrap_or_else(|why| Some(cannot_decide(kind, &why.to_string())));
        let _ = sender.send(refusal);
    });
    let why = match decided.recv_timeout(Duration::from_secs(DECIDES_WITHIN_SECS)) {
        Ok(None) => return ExitCode::SUCCESS,
        Ok(Some(refusal)) => return refuse(refusal),
        Err(mpsc::RecvTimeoutError::Timeout) => "it took too long",
        Err(mpsc::RecvTimeoutError::Disconnected) => "it broke off",
    };
    refuse(cannot_decide(kind, why))
}

fn refuse(refusal: HookRefusal) -> ExitCode {
    match refusal {
        HookRefusal::Print(answer) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        HookRefusal::Fail(why) => {
            eprintln!("{why}");
            ExitCode::from(2)
        }
    }
}

const MOST_NAMED: usize = 5;
/// The person's prompt waits for it, for less than 500 ms in all.
const CHAT_LIMIT: Duration = Duration::from_millis(450);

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
        instructions,
        begins,
    } = hook;
    let report = ClientRequest::ReportConversation {
        native_id,
        shown,
        tool_use_id,
        instructions,
        begins,
        chat: None,
    };
    let (handle, conflicted_with, left, goes_by) = match client.ask(report).await? {
        ClientResponse::ConversationReported {
            handle,
            conflicted_with,
            left,
            goes_by,
        } => (handle, conflicted_with, left, goes_by),
        other => return Err(unexpected(&other)),
    };
    let mut texts = Vec::from_iter(left.map(|it| left_text(&it)));
    texts.extend(goes_by.map(|other| {
        format!(
            "Meridian: in this window the agent of {handle} goes by the instructions of {other}, not by its own. For those, \
             leave it here and run `{} --continue {handle}`.",
            Audience::Person.program()
        )
    }));
    if shown && !conflicted_with.is_empty() {
        let others = conflicted_with.join(", ");
        texts.push(format!(
            "Meridian: this conversation is open in another program too ({others}), and each may write \
             over the other. End one of them."
        ));
    }
    // It is shown to the person, and not to the agent.
    if !texts.is_empty() {
        println!("{}", json!({ "systemMessage": texts.join("\n") }));
    }
    Ok(ExitCode::SUCCESS)
}

/// Before each call of the model `agy` waits for this. The program that started the chat answers, as only it has what the agent is
/// given, and what it answers is printed as it is. Nobody is told of a failure: the turn goes on without.
pub async fn ask_chat(chat: &str) -> io::Result<ExitCode> {
    let asks = async {
        let payload: Value = serde_json::from_reader(io::stdin())?;
        let home = Home {
            id: chat.to_owned(),
            ..Home::from_environment()?
        };
        let mut connection = home.connect().await?;
        connection.send(&payload).await?;
        connection.receive::<Value>().await
    };
    if let Ok(Ok(Some(answer))) = timeout(CHAT_LIMIT, asks).await
        && !answer.is_null()
    {
        println!("{answer}");
    }
    Ok(ExitCode::SUCCESS)
}

fn left_text(left: &LeftBehind) -> String {
    let LeftBehind {
        handle,
        ready,
        running,
    } = left;
    let named = |what: &str, spawns: &[String]| match spawns.split_at_checked(MOST_NAMED) {
        _ if spawns.is_empty() => String::new(),
        Some((first, others)) if !others.is_empty() => {
            format!(" {what}: {} and {} more.", first.join(", "), others.len())
        }
        _ => format!(" {what}: {}.", spawns.join(", ")),
    };
    let spawn = ready.first().or(running.first());
    let spawn = spawn.map_or("<spawn>", String::as_str);
    format!(
        "Meridian: reports for the conversation that you left ({handle}) don't come here.{}{} /resume takes you back \
         to it, and `{} spawn show {spawn}` shows one.",
        named("Ready", ready),
        named("Still working", running),
        Audience::Person.program()
    )
}
