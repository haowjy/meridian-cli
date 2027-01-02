//! `attach`: a spawn's text as it comes, and lines typed at it.

use crate::client::{Client, unexpected};
use crate::command::describe;
use crate::sent;
use meridian::plain::{aside, plain, plain_line};
use meridian::wire::{
    ClientRequest, ClientResponse, Cursor, LogEvent, LogLine, Permission, Status, ThreadState,
    refusal,
};
use meridian_engine::events::HarnessEvent;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;
use tokio::sync::mpsc;

/// While the machine that runs it can't be reached.
const ASK_AGAIN: Duration = Duration::from_secs(1);

/// Until its input has ended and the spawn has nothing more to do. A person ends it with Ctrl-C.
pub async fn attach(
    mut client: Client,
    mut handle: String,
    env: Vec<(String, String)>,
    is_person: bool,
) -> io::Result<ExitCode> {
    let (sender, mut typed) = mpsc::channel(1);
    std::thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            if sender.blocking_send(line).is_err() {
                return;
            }
        }
    });
    let mut view = View::default();
    let mut typing = true;
    // The assignment that was last when a message began another: the spawn isn't over with that one.
    let mut before = None;
    let mut is_away = false;
    loop {
        let request = ClientRequest::Attach {
            handle: handle.clone(),
            after: view.last,
            can_answer: is_person && typing,
        };
        let mut daemon = client.open(request, None).await?;
        // The first answer is the thread as it stands; what the view has already isn't shown again.
        loop {
            tokio::select! {
                answer = daemon.receive() => match answer {
                    Ok(Some(ClientResponse::Thread(state))) => {
                        // What it was called by at first may name another thread by the next time that it is asked for.
                        (client.machine, handle) = (None, state.handle.clone());
                        // Once it is over, this machine answers by itself.
                        if std::mem::take(&mut is_away) && !state.ended {
                            view.note("connected again")?;
                        }
                        view.show_thread(*state)?;
                    }
                    Ok(Some(ClientResponse::Line { proc_num, line })) => {
                        view.show_line(proc_num, line)?;
                    }
                    Ok(Some(ClientResponse::Away { why })) => {
                        if !std::mem::replace(&mut is_away, true) {
                            let why = why.lines().next().unwrap_or_default();
                            view.note(&format!(
                                "{why}. This goes on by itself once there is a connection. Ctrl-C leaves, and the spawn runs on"
                            ))?;
                        }
                        tokio::time::sleep(ASK_AGAIN).await;
                        break;
                    }
                    Ok(Some(ClientResponse::Error { message, code, .. })) => {
                        return Err(refusal(message, code));
                    }
                    Ok(Some(other)) => return Err(unexpected(&other)),
                    Err(error) if error.kind() == io::ErrorKind::InvalidData => return Err(error),
                    // The next daemon goes on from the last line shown.
                    Ok(None) | Err(_) => break,
                },
                line = typed.recv(), if typing && view.state.is_some() => match line {
                    Some(line) => match act(&client, &handle, &line, &env).await {
                        Ok(ClientResponse::Accepted(accepted)) => {
                            let shown = view.state.as_ref().map(|it| it.assignment.clone());
                            before = shown.filter(|it| *it != accepted.assignment);
                            for warning in &accepted.warnings {
                                view.note(&format!("warning: {warning}"))?;
                            }
                            for line in sent::also_with(&accepted.handle, &accepted.successors) {
                                view.note(&line)?;
                            }
                        }
                        Ok(_) => {}
                        Err(error) => view.note(&error.to_string())?,
                    },
                    None => {
                        typing = false;
                        // Attached again as one who only watches.
                        if is_person {
                            break;
                        }
                    }
                },
            }
            if let (false, Some(state)) = (typing, &view.state)
                && is_over(state)
                && before.as_ref() != Some(&state.assignment)
            {
                let code = match state.status {
                    Status::Ok => ExitCode::SUCCESS,
                    _ => ExitCode::FAILURE,
                };
                view.end_line()?;
                return Ok(code);
            }
        }
    }
}

fn is_over(state: &ThreadState) -> bool {
    state.status.is_over() && state.ended
}

fn tool_line(name: &str, subagent: bool, failed: bool, payload: Option<&Value>) -> String {
    const WIDTH: usize = 76;
    let mut line = plain_line(name);
    if subagent {
        line.insert_str(0, "subagent: ");
    }
    if failed {
        line.push_str(" failed");
    }
    if let Some(payload) = payload {
        let aggregate = payload.get("aggregatedOutput");
        let output = aggregate.unwrap_or(payload);
        let preview = [
            "command",
            "CommandLine",
            "path",
            "file_path",
            "Path",
            "message",
            "preview",
        ]
        .into_iter()
        .find_map(|key| output.get(key).and_then(Value::as_str))
        .or_else(|| output.as_str())
        .or_else(|| output.pointer("/content/0/text").and_then(Value::as_str))
        .or_else(|| output.pointer("/0/text").and_then(Value::as_str))
        .or_else(|| output.pointer("/0/path").and_then(Value::as_str));
        let json;
        let raw = if let Some(preview) = preview {
            preview
        } else if aggregate.is_some() || payload.get("exitCode").is_some() {
            ""
        } else {
            json = payload.to_string();
            &json
        };
        if let Some(preview) = raw.lines().map(plain_line).find(|it| !it.trim().is_empty()) {
            line.push_str(": ");
            line.push_str(preview.trim());
        } else if let Some(code) = payload.get("exitCode").and_then(Value::as_i64) {
            line.push_str(&format!(": exit code {code}"));
        }
    }
    if let Some((at, _)) = line.char_indices().nth(WIDTH - 1)
        && line[at..].chars().nth(1).is_some()
    {
        line.truncate(at);
        line.push('…');
    }
    line
}

async fn act(
    client: &Client,
    handle: &str,
    line: &str,
    env: &[(String, String)],
) -> io::Result<ClientResponse> {
    let handle = handle.to_owned();
    let answer = |said: &str, allow| {
        let (request_id, words) = said.trim().split_once(' ').unwrap_or((said.trim(), ""));
        ClientRequest::Answer {
            handle: handle.clone(),
            request_id: request_id.to_owned(),
            allow,
            message: Some(words.trim().to_owned()).filter(|it| !it.is_empty()),
        }
    };
    let request = match line.trim_end() {
        "" => return Ok(ClientResponse::Done),
        "/interrupt" => ClientRequest::Interrupt { handle },
        command if command.starts_with("/allow ") => answer(&command[7..], true),
        command if command.starts_with("/deny ") => answer(&command[6..], false),
        command if command.starts_with('/') => {
            let problem =
                "the commands are /interrupt, /allow <id> [<answer>] and /deny <id> [<why>]";
            return Err(io::Error::other(problem));
        }
        text => ClientRequest::Message {
            handle,
            text: text.to_owned(),
            may_join: true,
            // A person who types into it means it to go on.
            wake: true,
            held: None,
            env: env.to_vec(),
        },
    };
    client.ask(request).await
}

/// The agent's text goes to stdout and everything about it to stderr.
#[derive(Default)]
struct View {
    last: Option<Cursor>,
    state: Option<ThreadState>,
    /// Calls that weren't allowed. Each still ends as an error, which would say it again.
    not_allowed: BTreeSet<String>,
    /// Text was written since the last line break.
    in_line: bool,
}

impl View {
    fn end_line(&mut self) -> io::Result<()> {
        match std::mem::take(&mut self.in_line) {
            true => writeln!(io::stdout()),
            false => Ok(()),
        }
    }

    fn note(&mut self, text: &str) -> io::Result<()> {
        self.end_line()?;
        aside(&format!("[{}]", plain(text)));
        Ok(())
    }

    fn say(&mut self, text: &str) -> io::Result<()> {
        let text = plain(text);
        if text.is_empty() {
            return Ok(());
        }
        self.in_line = !text.ends_with('\n');
        let mut out = io::stdout();
        out.write_all(text.as_bytes())?;
        out.flush()
    }

    fn ask(
        &mut self,
        id: &str,
        tool: &str,
        summary: Option<&str>,
        detail: &serde_json::Value,
    ) -> io::Result<()> {
        let shown = meridian::wire::shown_detail(summary, detail);
        let what = match shown {
            Some(shown) => format!("{tool} {shown}"),
            None => tool.to_owned(),
        };
        self.note(&format!(
            "it asks to use {what}: /allow {id} [<answer>] or /deny {id} [<why>]"
        ))
    }

    fn show_thread(&mut self, state: ThreadState) -> io::Result<()> {
        if self.last.is_none() {
            self.last = Some(state.cursor);
            self.note(&describe(&state))?;
            self.say(&state.report)?;
            self.say(&state.unfinished_text)?;
            if state.report.is_empty() {
                for refusal in &state.refusals {
                    self.note(&refusal.to_string())?;
                }
            }
            for Permission {
                id,
                tool,
                summary,
                detail,
                ..
            } in &state.permissions
            {
                self.ask(id, tool, summary.as_deref(), detail)?;
            }
        } else if self
            .state
            .as_ref()
            .is_none_or(|it| it.status != state.status)
        {
            self.note(&describe(&state))?;
        }
        self.state = Some(state);
        Ok(())
    }

    fn show_line(&mut self, proc_num: u32, line: serde_json::Value) -> io::Result<()> {
        let Ok(line) = serde_json::from_value::<LogLine>(line) else {
            return Ok(());
        };
        self.last = Some(Cursor {
            proc_num,
            line: line.line,
        });
        let LogEvent::Harness(event) = line.event else {
            return Ok(());
        };
        match event {
            HarnessEvent::Stream {
                text,
                reasoning: false,
            } => self.say(&text),
            HarnessEvent::ToolStart {
                name,
                input,
                subagent,
                ..
            } => self.note(&tool_line(&name, subagent.is_some(), false, input.as_ref())),
            HarnessEvent::ToolEnd { id, .. } if self.not_allowed.remove(&id) => Ok(()),
            HarnessEvent::ToolEnd {
                name,
                is_error: true,
                result,
                subagent,
                ..
            } => self.note(&tool_line(&name, subagent.is_some(), true, result.as_ref())),
            HarnessEvent::PermissionOpened {
                tool,
                summary,
                detail,
                ..
            } => {
                let id = format!("{proc_num}.{}", line.line);
                self.ask(&id, &tool, summary.as_deref(), &detail)
            }
            HarnessEvent::PermissionClosed {
                decision, tool_id, ..
            } => {
                self.not_allowed
                    .extend(tool_id.filter(|_| decision == "deny"));
                self.note(&decision)
            }
            HarnessEvent::PermissionRefused {
                tool,
                summary,
                detail,
                why,
                tool_id,
            } => {
                self.not_allowed.extend(tool_id);
                let what = match meridian::wire::shown_detail(summary.as_deref(), &detail) {
                    Some(shown) => format!("{tool} {shown}"),
                    None => tool,
                };
                self.note(&format!("{what} was refused: {why}"))
            }
            HarnessEvent::ResponseCompleted { .. } | HarnessEvent::ExecutionCompleted { .. } => {
                self.end_line()
            }
            HarnessEvent::ExecutionCancelled { .. } => self.note("interrupted"),
            HarnessEvent::ExecutionError { reason, .. } => self.note(&reason),
            _ => Ok(()),
        }
    }
}
