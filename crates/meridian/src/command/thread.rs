//! What a command says of a thread.

use crate::client::program;
use crate::listing;
use meridian::limits::Audience;
use meridian::wire::{
    Awaited, ChatReports, HELD_DAYS, HeldUp, LastMessage, RefusedBy, RefusedTool, RunsOn, Status,
    ThreadState, WaitEnd, WouldStart, duration,
};
use serde_json::{Value, json};
use std::io;
use std::path::PathBuf;

pub fn how_to_continue(handle: &str) -> String {
    let program = Audience::Person.program();
    format!("To continue with meridian:\n{program} --continue {handle}\n{program} --from {handle}")
}

/// Where a command about this thread has to be given that no other machine takes, and what it is called there.
pub(super) fn at_home(state: &ThreadState) -> (String, &str) {
    let there = state.runs_on.as_ref().and_then(|it| it.handle.as_ref());
    match (
        &state.machine,
        there.unwrap_or(&state.handle).split_once('/'),
    ) {
        (Some(machine), Some((_, handle))) => (format!("On {machine}: "), handle),
        _ => (String::new(), &state.handle),
    }
}

/// A line for a person to read. It is no promise that their shell would take it.
fn command_line(words: impl IntoIterator<Item = String>) -> String {
    let is_plain = |it: char| it.is_alphanumeric() || "-_./=:,@+%".contains(it);
    let words = words
        .into_iter()
        .map(|it| match it.is_empty() || !it.chars().all(is_plain) {
            true => format!("'{}'", it.replace('\'', "'\\''")),
            false => it,
        });
    words.collect::<Vec<_>>().join(" ")
}

/// For `--dry-run`.
pub fn would_start(it: &WouldStart, json: bool) -> io::Result<String> {
    if json {
        return Ok(serde_json::to_string(it)?);
    }
    let path = |it: &PathBuf| listing::shown_path(it);
    let by_harness = || "the harness's own choice".to_owned();
    let size = |bytes: usize| format!("{bytes} bytes");
    let mut lines = vec!["Nothing was started. This would start:".to_owned()];
    let about = [
        ("Harness", Some(it.harness.name().to_owned())),
        ("Agent", it.agent.clone()),
        ("Model", Some(it.model.clone().unwrap_or_else(by_harness))),
        ("Effort", Some(it.effort.clone().unwrap_or_else(by_harness))),
        (
            "Approval",
            Some(it.approval.map_or_else(
                || "as its own arguments say".to_owned(),
                |it| it.to_string(),
            )),
        ),
        ("May start spawns", (!it.may_spawn).then(|| "no".to_owned())),
        ("Conversation of", it.conversation_of.clone()),
        ("Work item", it.work.clone()),
        ("Project", it.project_root.as_ref().map(path)),
        ("Works in", Some(path(&it.task_dir))),
        (
            "Its CLI starts in",
            (it.cwd != it.task_dir).then(|| path(&it.cwd)),
        ),
        ("Instructions", Some(size(it.instructions_bytes))),
        (
            "First prompt",
            it.prompt
                .as_ref()
                .map(|it| format!("{}, whole with --json", size(it.len()))),
        ),
    ];
    let about = about.into_iter().filter_map(|(what, it)| Some((what, it?)));
    lines.extend(about.map(|(what, it)| format!("{what}: {it}")));
    let program = it.program.display().to_string();
    let words = std::iter::once(program).chain(it.args.iter().cloned());
    lines.push(format!("Command: {}", command_line(words)));
    lines.extend(it.warnings.iter().map(|it| format!("Warning: {it}")));
    Ok(lines.join("\n"))
}

pub fn describe(state: &ThreadState) -> String {
    let status = json!(state.status);
    let held_up = state.chat_reports.as_ref().and_then(|it| it.held_up);
    let status = match held_up {
        Some(why) if why.is_idle() => "idle".to_owned(),
        _ => status.as_str().unwrap_or_default().replace('_', " "),
    };
    let mut text = format!("{} {status}", state.handle);
    if let Some(reason) = state.reason.as_ref().filter(|it| **it != status) {
        text += &format!(": {reason}");
    }
    text
}

/// Of a spawn of this machine's on another one: how much of what is said of it is news, and why no more comes.
fn where_it_runs(state: &ThreadState, runs_on: &RunsOn, waited: Option<WaitEnd>) -> Vec<String> {
    let ran = if state.ended { "Ran" } else { "Runs" };
    let RunsOn {
        machine,
        handle,
        silence,
        owes_cancel,
        said_seconds_ago,
    } = runs_on;
    let own = &state.handle;
    let mut lines = Vec::new();
    lines.push(match handle {
        Some(there) => {
            format!("{ran} on {machine} as {there}. The files that it names are there")
        }
        None if state.ended => format!("It was for {machine}"),
        None => format!("Asked for on {machine}, which hasn't answered yet"),
    });
    // The others last until a person does something about them.
    let may_pass = silence
        .as_ref()
        .is_none_or(|it| ["machine_offline", "hub_not_connected"].contains(&it.code.as_str()));
    if *owes_cancel && may_pass {
        lines.push(format!(
            "It may still run there, and is cancelled once {machine} can be reached"
        ));
    } else if *owes_cancel {
        let there = handle.as_deref().and_then(|it| it.split_once('/'));
        let how = there.map_or(String::new(), |(_, it)| {
            format!(
                ". To end it on {machine}: {} spawn cancel {it}",
                Audience::Person.program()
            )
        });
        lines.push(format!(
            "It may still run there, and {machine} can't be told to cancel it{how}"
        ));
    }
    if let Some(why) = silence {
        lines.push(format!("{}. {}", why.message, why.next_step));
    } else if waited == Some(WaitEnd::Unreachable) {
        lines.push(format!("{machine} doesn't answer"));
    }
    if state.ended {
        return lines;
    }
    let ago = said_seconds_ago.filter(|it| *it >= 5).map(duration);
    let is_silent = silence.is_some() || waited == Some(WaitEnd::Unreachable);
    match ago {
        Some(ago) if is_silent => lines.push(format!(
            "How it stands now isn't known. This is as {machine} said {ago} ago"
        )),
        Some(ago) => lines.push(format!("As {machine} said {ago} ago")),
        None if is_silent => lines.push("How it stands now isn't known".to_owned()),
        None => {}
    }
    if !is_silent {
        return lines;
    }
    let give_up = format!(
        "To end it here without waiting: {} spawn cancel {own} --give-up",
        program()
    );
    match (state.status, may_pass) {
        (Status::Cancelling, true) => lines.push(format!(
            "It is cancelled once {machine} can be reached. {give_up}"
        )),
        (_, true) => lines.push(format!(
            "It isn't over. To wait on: {} spawn wait {own}",
            program()
        )),
        (_, false) => lines.push(format!("It isn't over. {give_up}")),
    }
    lines
}

pub fn thread_json(state: &ThreadState, waited: Option<WaitEnd>) -> io::Result<Value> {
    let mut value = serde_json::to_value(state)?;
    if let Some(reason) = waited {
        value["wait"] = json!(reason);
    }
    Ok(value)
}

/// The report alone when the spawn did well; what is wrong or missing is said first.
pub fn thread_text(state: &ThreadState, json: bool, waited: Option<WaitEnd>) -> io::Result<String> {
    if json {
        return Ok(thread_json(state, waited)?.to_string());
    }
    let (handle, program) = (&state.handle, program());
    let mut lines = Vec::new();
    if waited.is_none() || state.status != Status::Ok {
        lines.push(describe(state));
    }
    if waited.is_none()
        && let (Some(harness), Some(native)) = (state.harness, &state.native_id)
    {
        let store = state.native_store.as_ref();
        let store = store.map_or(String::new(), |it| format!(" in {it}"));
        lines.push(format!("{} session {native}{store}", harness.name()));
    }
    if state.may_not_have_arrived {
        lines.push(
            "You were sent this report before, and nobody can tell whether it reached you"
                .to_owned(),
        );
    }
    match (&state.machine, &state.runs_on) {
        (_, Some(runs_on)) => lines.extend(where_it_runs(state, runs_on, waited)),
        (Some(machine), None) => {
            lines.push(format!("On {machine}, as are the files that it names"));
        }
        (None, None) => {}
    }
    if waited.is_none() {
        let path = |it: &Option<PathBuf>| it.as_deref().map(listing::shown_path);
        let project = path(&state.project_root).map(|it| format!("{it} (ID {})", state.project));
        // Said only where it is another than what is said already.
        let is_here = state.machine.is_none() && state.runs_on.is_none();
        let is_gone = is_here && state.task_dir.as_ref().is_some_and(|it| !it.exists());
        let task_dir = path(&state.task_dir).filter(|_| state.task_dir != state.project_root);
        let task_dir = task_dir.map(|it| it + if is_gone { ", which is gone" } else { "" });
        let cwd = path(&state.cwd).filter(|_| state.cwd != state.task_dir);
        let last_message = state.last_message.as_ref();
        let last_message =
            last_message.map(|LastMessage { from, at }| format!("from {from} at {at}"));
        let from = Some(state.from_threads.join(", ")).filter(|it| !it.is_empty());
        let about = [
            ("For", state.description.clone()),
            ("Agent", state.agent.clone()),
            ("Model", state.model.clone()),
            ("Work item", state.work.clone()),
            ("Forked from", state.forked_from.clone()),
            ("Started from", from),
            ("Went on from", state.moved_from.clone()),
            ("Project", project),
            ("Works in", task_dir),
            ("Its CLI starts in", cwd),
            ("Last message", last_message),
        ];
        let about = about.into_iter().filter_map(|(what, it)| Some((what, it?)));
        lines.extend(about.map(|(what, it)| format!("{what}: {it}")));
    }
    match (state.exit_signal, state.exit_code) {
        (Some(signal), _) => lines.push(format!("Its CLI was ended by signal {signal}")),
        (None, Some(code)) if code != 0 || waited.is_none() => {
            lines.push(format!("Its CLI exited with code {code}"));
        }
        _ => {}
    }
    if !state.waiting_for.is_empty() {
        lines.push(format!("Waiting for {}", state.waiting_for.join(", ")));
    }
    if let Some(it) = &state.kept_open {
        let asked = duration(it.asked_after_seconds);
        lines.push(format!("It keeps itself open: {}", it.reason));
        lines.push(format!(
            "  Once it has had nothing to do for {asked}, it is asked whether it is done"
        ));
    }
    for permission in &state.permissions {
        let id = &permission.id;
        let what =
            match meridian::wire::shown_detail(permission.summary.as_deref(), &permission.detail) {
                Some(shown) => format!("{} {shown}", permission.tool),
                None => permission.tool.clone(),
            };
        lines.push(format!("It asks to use {what}"));
        lines.push(format!(
            "  A person who is attached answers with /allow {id} or /deny {id}: {program} attach {handle}"
        ));
    }
    if state.report.is_empty() {
        lines.extend(state.refusals.iter().map(RefusedTool::to_string));
    }
    let was_unattended = |it: &RefusedTool| it.by == RefusedBy::Nobody;
    if state.refusals.iter().any(was_unattended) {
        let (place, handle) = match state.ended {
            true => at_home(state),
            false => (String::new(), handle.as_str()),
        };
        lines.push(format!(
            "While nobody is attached, what it asks permission for is declined. {place}To go on with it, and be asked: {program} attach {handle}"
        ));
    }
    for message in &state.undelivered {
        lines.push(match message.unknown {
            true => format!("It may or may not have read: {}", message.text),
            false => format!("Not sent: {}", message.text),
        });
    }
    for it in &state.held {
        let (id, from, at, text) = (&it.id, &it.from, &it.at, &it.text);
        lines.push(match (it.may_have_arrived, it.goes_along) {
            _ if it.on_its_way => format!("On its way to it ({id}, from {from} at {at}): {text}"),
            (true, _) => format!("It may or may not have read, from {from} at {at}: {text}"),
            (false, _) if let Some(why) = &it.refusal => {
                format!("Its CLI refused this, so it is only kept ({id}, from {from} at {at}: {why}): {text}")
            }
            _ if it.expired => format!(
                "Held for {HELD_DAYS} days and not given to it, so it has expired ({id}, from {from} at {at}): {text}"
            ),
            (false, true) => format!("Held for its next turn ({id}, from {from} at {at}): {text}"),
            (false, false) => format!("Kept, not sent ({id}, from {from} at {at}): {text}"),
        });
        if it.may_wake {
            lines.push(format!(
                "  To wake it with that: {program} message {handle} --wake --held {id}"
            ));
        }
    }
    for it in &state.uncertain_reports {
        let Awaited { handle, assignment } = it;
        lines.push(format!(
            "The report of {handle} may not have reached it: {program} spawn show {handle} --assignment {assignment}"
        ));
    }
    if let Some(ChatReports {
        held_up,
        ready,
        on_their_way,
        ..
    }) = &state.chat_reports
    {
        for (reports, how) in [(ready, "is ready"), (on_their_way, "is on its way to it")] {
            lines.extend(reports.iter().map(|it| {
                let Awaited { handle, assignment } = it;
                format!("The report of {handle} {how}: {program} spawn show {handle} --assignment {assignment}")
            }));
        }
        let why = match held_up {
            None | Some(HeldUp::NotOpen) => None,
            Some(HeldUp::WaitsForPerson) => Some(
                "It is idle and waits for its person: reports and messages come with their next prompt",
            ),
            Some(HeldUp::RequestOpen) => Some(
                "Something that its person asked for there is still running, such as a shell command. Until that is done, reports and messages come only with their next prompt",
            ),
            Some(HeldUp::OnlyWithPrompts) => Some(
                "It gets reports and messages only with its person's prompts: Meridian can't have its CLI begin a turn, as that didn't say in time what became of an earlier one or can't be reached. Close it and continue it, and they come by themselves again",
            ),
            Some(HeldUp::NotWithThisCli) => Some(
                "It gets no reports or messages by itself: Meridian can't give a chat in its CLI any yet, or, until it is closed and continued, that CLI didn't take them or cuts them by its configuration",
            ),
            Some(HeldUp::OpenTwice) => {
                Some("It gets no reports or messages by itself: it is open in two programs at once")
            }
            Some(HeldUp::NoClient) => Some(
                "It gets no reports or messages by itself: Meridian isn't connected to this chat's CLI",
            ),
        };
        lines.extend(why.map(str::to_owned));
    }
    if let Some(other) = &state.moved_to {
        lines.push(format!("Its program has gone on to {other}"));
    }
    if !state.conflicted_with.is_empty() {
        lines.push(format!(
            "Conflict: this conversation, or the one its program shows, is open in another program \
             too ({}), and each may write over the other. End one of them",
            state.conflicted_with.join(", ")
        ));
    }
    let is_chat = state.is_chat();
    if let Some(why) = &state.cannot_continue {
        lines.extend(waited.is_none().then(|| why.clone()));
    } else if is_chat && state.ended {
        let (place, handle) = at_home(state);
        // One without a conversation of its own only showed another.
        let shown = state.moved_to.as_deref();
        let shown = shown.filter(|_| state.native_id.is_none());
        lines.push(place + &how_to_continue(shown.unwrap_or(handle)));
    } else if state.status == Status::Failed || !state.undelivered.is_empty() {
        lines.push(match state.native_id {
            Some(_) => {
                let (place, handle) = at_home(state);
                let program = match place.is_empty() {
                    true => program,
                    false => Audience::Person.program(),
                };
                format!(
                    "{place}To go on with it: {program} spawn --continue {handle} --prompt <text>"
                )
            }
            None => "There is no conversation to go on with, so start a new spawn".to_owned(),
        });
    }
    for process in &state.leftovers {
        let (name, pid) = (&process.name, process.pid);
        lines.push(format!(
            "Still running and may change files: {name} (PID {pid})"
        ));
    }
    // Not after a spawn that went well and left nothing known: on macOS nobody can ever be sure.
    if state.leftovers_may_be_incomplete
        && (!state.leftovers.is_empty() || state.status != Status::Ok)
    {
        lines.push(
            match state.leftovers.is_empty() {
                true => "Commands it had started may still run: not every process could be checked",
                false => "There may be others: not every process could be checked",
            }
            .to_owned(),
        );
    }
    let mut parts = vec![lines.join("\n"), state.report.clone()];
    if !state.unfinished_text.is_empty() {
        let text = &state.unfinished_text;
        parts.push(format!("Unfinished, not its answer:\n{text}"));
    }
    parts.retain(|part| !part.is_empty());
    Ok(parts.join("\n\n"))
}
