//! What `spawn` commands were called in Python Meridian, for the agents that learned them there. **They print what their readers take out of
//! them** (the second line of a status, the report alone), which isn't what the new command prints.

use super::args::Args;
use super::{Action, Common, DONE, OldName, Reply, action};
use meridian::wire::{Status, ThreadState};
use serde_json::json;
use std::io;

pub const SPAWN: &[OldName] = &[
    OldName {
        name: "spawn status",
        instead: "spawn show <handle>",
        parse: parse_status,
    },
    OldName {
        name: "spawn report show",
        instead: "spawn show <handle>",
        parse: parse_report,
    },
    OldName {
        name: "spawn report",
        instead: "spawn show <handle>",
        parse: parse_report,
    },
    OldName {
        name: "spawn ack",
        instead: "do nothing: a report that reached you doesn't come again",
        parse: parse_ack,
    },
];

fn parse_status(args: Args, _: &mut Common) -> Result<Action, String> {
    let mut handles = args.words()?;
    if handles.is_empty() {
        // Whoever asks.
        handles.push(String::new());
    }
    Ok(action(async move |client, json| {
        let mut states = Vec::new();
        for handle in &handles {
            states.push(client.show(handle, None).await?);
        }
        let text = match (json, &states[..]) {
            (true, [one]) => json!(one).to_string(),
            (true, all) => json!(all).to_string(),
            (false, all) => all.iter().map(status).collect::<Vec<_>>().join("\n\n"),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

/// In Python's labels, words and order.
fn status(state: &ThreadState) -> String {
    let status = match state.status {
        Status::Ok => "succeeded",
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
        Status::Starting | Status::Running | Status::Waiting | Status::Cancelling => "running",
    };
    let model = state.model.as_deref().unwrap_or("(harness default)");
    let harness = state.harness.map_or("", |it| it.name());
    let failed = state.status.is_over() && state.status != Status::Ok;
    let about = [
        ("Spawn", Some(state.handle.clone())),
        ("Status", Some(status.to_owned())),
        ("Model", Some(format!("{model} ({harness})"))),
        ("Agent", state.agent.clone()),
        ("Work", state.work.clone()),
        ("Failure", state.reason.clone().filter(|_| failed)),
    ];
    let about = about.into_iter().filter_map(|(what, it)| Some((what, it?)));
    let lines: Vec<_> = about.map(|(what, it)| format!("{what}: {it}")).collect();
    lines.join("\n")
}

fn parse_report(mut args: Args, _: &mut Common) -> Result<Action, String> {
    // Neither changes anything here: a look never takes a report, and a handle says by itself which project it is in.
    args.flag("--no-observe");
    args.value("--project")?;
    let [handle] = args.positional("one handle")?;
    Ok(action(async move |client, json| {
        let state = client.show(&handle, None).await?;
        let text = match json {
            true => json!({ "spawn_id": state.handle, "report": state.report }).to_string(),
            false if state.report.is_empty() => {
                let problem = format!("{} has no report", super::describe(&state));
                return Err(io::Error::new(io::ErrorKind::NotFound, problem));
            }
            false => state.report,
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

fn parse_ack(args: Args, _: &mut Common) -> Result<Action, String> {
    args.words()?;
    Ok(action(async |_, json| {
        let text = if json { "{}" } else { "" };
        Ok(Reply::new(text.to_owned(), json, DONE))
    }))
}
