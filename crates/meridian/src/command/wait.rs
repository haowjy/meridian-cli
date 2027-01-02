//! Waiting for reports, for `spawn wait` and for whatever else ends once a spawn has.

use super::args::Args;
use super::thread::{describe, thread_json, thread_text};
use super::{Action, Commands, Common, DONE, FAILED, Reply, UNFINISHED, action};
use crate::client::{Client, program, unexpected};
use meridian::plain::aside;
use meridian::transport::{ClientStream, Connection, random_id};
use meridian::wire::{Awaited, ClientRequest, ClientResponse, Status, ThreadState, WaitEnd};
use serde_json::json;
use std::io;
use std::pin::pin;
use std::time::{Duration, Instant};

/// As a shell has it of a program that Ctrl-C ended.
const INTERRUPTED: i32 = 130;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next spawn wait [<handle>] [--timeout <seconds>]
      Wait for the report of what it is working on now, by default `timeouts.wait_seconds`, 1800. Without a
      handle: for every report that you are owed. A spawn, or a chat in anything but agy, is given the reports of the spawns
      it started by itself, once its turn has ended, so waiting is for when you need one before you go on. That starts a
      turn, also when the prompt cache has expired. A report that you got from here doesn't come again. When the time is up it
      returns with exit code 3. It cancels nothing and can be repeated. For a spawn on another machine all of this is
      the same. It also returns, once for each spawn and with exit code 3, when nothing has come from that machine for `timeouts.remote_unreachable_seconds`, 600:
      the spawn isn't over then, and `spawn show` says why and what to do.
",
    parse: &[("spawn wait", parse)],
};

fn parse(mut args: Args, common: &mut Common) -> Result<Action, String> {
    let timeout = args.value("--timeout")?.map(|value| value.parse());
    let timeout = timeout.transpose();
    let timeout = timeout.map_err(|_| "--timeout needs whole seconds")?;
    let timeout = timeout.map_or(common.wait, Duration::from_secs);
    let mut handles = args.words()?;
    let handle = handles.pop();
    if !handles.is_empty() {
        return Err("expected one handle at most".to_owned());
    }
    if handle.is_none() && common.machine.is_some() {
        return Err("name the spawn on that machine to wait for".to_owned());
    }
    Ok(action(async move |client, json| {
        let Some(handle) = handle else {
            return wait_for_owed(client, timeout, json).await;
        };
        let it = client.settle_on(&handle).await?;
        let waiting = Waiting {
            timeout: Some(timeout),
            takes: true,
            ..Waiting::on(it.handle, it.assignment)
        };
        waiting.wait(client).await?.reply(json, &[])
    }))
}

/// On these assignments alone, whatever their threads are asked next, and across daemons.
pub struct Waiting {
    pub of: Vec<Awaited>,
    pub timeout: Option<Duration>,
    /// The reports are for this agent to have, so they don't come to it again.
    pub takes: bool,
}

impl Waiting {
    pub fn on(handle: String, assignment: String) -> Self {
        Self {
            of: vec![Awaited { handle, assignment }],
            timeout: None,
            takes: false,
        }
    }

    pub async fn wait(self, client: &Client) -> io::Result<Waited> {
        let begun = Instant::now();
        // The same for as long as this is asked, so that the next daemon knows what the last one gave.
        let key = random_id()?;
        let mut also = self.of;
        let names = also.iter().map(|it| it.handle.clone());
        let names: Vec<_> = names.collect();
        let Awaited { handle, assignment } = also.remove(0);
        // A cancel goes on by itself, and a tool has no terminal.
        let may_leave = self.takes && !client.origin.from_mcp;
        let mut left_by_person = pin!(tokio::signal::ctrl_c());
        loop {
            let left = self.timeout.map(|it| it.saturating_sub(begun.elapsed()));
            let request = ClientRequest::Wait {
                handle: handle.clone(),
                assignment: assignment.clone(),
                also: also.clone(),
                timeout_ms: left.map(|left| left.as_millis() as u64),
                takes: self.takes,
            };
            // Not `ask`, which would wait as long again.
            let answer = tokio::select! {
                answer = client.ask_and_stay(request, &key) => answer,
                Ok(()) = &mut left_by_person, if may_leave => {
                    aside(&runs_on(&names));
                    std::process::exit(INTERRUPTED);
                }
            };
            match answer {
                Ok((
                    ClientResponse::Waited {
                        reason,
                        thread,
                        also,
                        left,
                        on_their_way,
                        caller_moved,
                    },
                    giver,
                )) => {
                    return Ok(Waited {
                        reason,
                        thread: *thread,
                        also,
                        left,
                        on_their_way,
                        caller_moved,
                        giver,
                    });
                }
                Ok((other, _)) => return Err(unexpected(&other)),
                // The next daemon knows the assignments too.
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// For whoever stops waiting, and may think that this stopped the spawn.
fn runs_on(names: &[String]) -> String {
    let program = program();
    match names {
        [name] => format!(
            "{name} runs on. For its report: {program} spawn wait {name}. To end it: {program} spawn cancel {name}"
        ),
        names => format!(
            "{} run on. For their reports: {program} spawn wait",
            names.join(", ")
        ),
    }
}

/// `spawn wait` without a handle: for every report that is owed.
async fn wait_for_owed(client: &Client, timeout: Duration, json: bool) -> io::Result<Reply> {
    let begun = Instant::now();
    let (mut left, coming) = match client.ask(ClientRequest::Owed).await? {
        ClientResponse::Owed {
            reports,
            on_their_way,
        } => (reports, on_their_way),
        other => return Err(unexpected(&other)),
    };
    let mut givers = Vec::new();
    let mut states = Vec::new();
    let mut texts = Vec::new();
    let mut end = WaitEnd::Finished;
    if !coming.is_empty() {
        texts.push(format!(
            "The report of {} is on its way to you.",
            coming.join(", ")
        ));
    } else if left.is_empty() {
        texts.push("You are owed no report.".to_owned());
    }
    // One answer may not have room for all of them.
    while end == WaitEnd::Finished && !left.is_empty() {
        let waiting = Waiting {
            of: std::mem::take(&mut left),
            timeout: Some(timeout.saturating_sub(begun.elapsed())),
            takes: true,
        };
        let waited = waiting.wait(client).await?;
        end = waited.reason;
        texts.extend(waited.notes());
        for state in std::iter::once(waited.thread).chain(waited.also) {
            let text = thread_text(&state, false, Some(end))?;
            // The report of one that did well doesn't say whose it is.
            texts.push(match state.status {
                Status::Ok => format!("{}\n\n{text}", describe(&state)),
                _ => text,
            });
            states.push(state);
        }
        left = waited.left;
        givers.push(waited.giver);
    }
    if !left.is_empty() {
        texts.push(left_text(&left));
    }
    let is_bad = |it: &ThreadState| it.status.is_over() && it.status != Status::Ok;
    let code = match end {
        WaitEnd::Finished if states.iter().any(is_bad) => FAILED,
        WaitEnd::Finished => DONE,
        _ => UNFINISHED,
    };
    let text = match json {
        true => json!({
            "wait": end, "spawns": states, "left": left, "on_their_way": coming
        })
        .to_string(),
        false => texts.join("\n\n"),
    };
    Ok(Reply {
        givers,
        ..Reply::new(text, json, code)
    })
}

/// Of a wait that something ended while there was more than one answer has room for.
fn left_text(left: &[Awaited]) -> String {
    let left: Vec<_> = left.iter().map(|it| it.handle.as_str()).collect();
    format!(
        "Not shown, as one answer has no room for more: {}. You are still owed what they report.",
        left.join(", ")
    )
}

pub struct Waited {
    pub reason: WaitEnd,
    pub thread: ThreadState,
    also: Vec<ThreadState>,
    left: Vec<Awaited>,
    on_their_way: Vec<String>,
    caller_moved: bool,
    giver: Connection<ClientStream>,
}

impl Waited {
    /// What else there is to say of the answer.
    fn notes(&self) -> Vec<String> {
        const MOVED: &str = "Note: the chat moved to another conversation while this wait was \
                             running; the report may not have reached the original conversation";
        let mut notes = Vec::new();
        if !self.on_their_way.is_empty() {
            notes.push(format!(
                "Note: the report of {} was on its way to you already, so it comes again by itself",
                self.on_their_way.join(", ")
            ));
        }
        if self.caller_moved {
            notes.push(MOVED.to_owned());
        }
        notes
    }

    /// Of a wait for one.
    pub fn reply(self, json: bool, warnings: &[String]) -> io::Result<Reply> {
        let notes = self.notes();
        let text = if json {
            let mut value = thread_json(&self.thread, Some(self.reason))?;
            if !warnings.is_empty() {
                value["warnings"] = json!(warnings);
            }
            if !notes.is_empty() {
                value["note"] = json!(notes.join("\n"));
            }
            value.to_string()
        } else {
            let mut text = thread_text(&self.thread, false, Some(self.reason))?;
            if !notes.is_empty() {
                text += &format!("\n\n{}", notes.join("\n"));
            }
            text
        };
        let code = match (self.reason, self.thread.status) {
            (WaitEnd::Finished, Status::Ok) => DONE,
            (WaitEnd::Finished, _) => FAILED,
            _ => UNFINISHED,
        };
        Ok(Reply {
            givers: vec![self.giver],
            ..Reply::new(text, json, code)
        })
    }
}
