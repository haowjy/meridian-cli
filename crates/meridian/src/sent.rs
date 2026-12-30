//! What becomes of a message, for its sender: in words, and in the JSON with the commands that go on from there.
//!
//! **A command that would have two sessions do the same work is never offered.** While another session carries the work on, the
//! commands lead there, and what wakes the addressed one says that it is only for that one.

use crate::client::program;
use meridian::limits::Audience;
use meridian::plain::plain_line;
use meridian::wire::{
    Accepted, HeldBack, HeldBecause, Refusal, Relation, Successor, SuccessorStatus, Warmth,
};
use serde_json::{Value, json};
use std::io;

/// In the text. The JSON has all that came.
const MOST_SHOWN: usize = 5;

pub fn accepted(accepted: &Accepted, may_join: bool, json: bool) -> String {
    if json {
        return json!(accepted).to_string();
    }
    let handle = &accepted.handle;
    let what = match (accepted.joined, may_join) {
        (true, true) => "It joins the work under way, whose one report covers both",
        (true, false) => "It waits for the next execution, and one report covers both",
        (false, _) => "It starts the spawn again",
    };
    let mut lines = vec![format!("Sent to {handle}. {what}.")];
    if accepted.note {
        lines.push(format!(
            "{handle} isn't one of your spawns, so its answer comes only if it sends you one."
        ));
    }
    lines.push(format!(
        "To wait for the report: {} spawn wait {handle}",
        program()
    ));
    lines.extend(also_with(handle, &accepted.successors));
    lines.join("\n")
}

/// Beside a message that goes to the addressed one. **There is no command with it**: it would send the same a second time.
pub fn also_with(handle: &str, successors: &[Successor]) -> Vec<String> {
    if successors.is_empty() {
        return Vec::new();
    }
    let note = format!(
        "Note: {handle} isn't the only one with this work. See that nobody does the same twice."
    );
    let mut lines = vec![note];
    lines.extend(listed(successors, |_| None));
    lines
}

pub fn held(held: &HeldBack, json: bool) -> String {
    let handle = &held.handle;
    let is_noted = !held.refused && !held.successors.is_empty();
    if json {
        let mut answer = json!(held);
        if held.refused {
            add_commands(&mut answer, handle, &held.successors);
        }
        if matches!(held.because, HeldBecause::Cold | HeldBecause::NeverWoken) && !is_noted {
            answer["wake_command"] = json!(wake_command(held));
        }
        return answer.to_string();
    }
    let HeldBack {
        handle: _,
        held: id,
        refused,
        because,
        expires_at,
        context_tokens,
        is_cold: _,
        successors,
    } = held;
    let until = expires_at.as_ref().map(|it| {
        format!(" It is held until {it}. After that it no longer goes by itself, only with --wake --held {id}.")
    });
    let until = until.unwrap_or_default();
    let in_chat = |when: &str| {
        let held = format!(
            "Held for {handle} ({id}), which is a person's chat. {when}{until} \
             No report comes for it."
        );
        let mut lines = vec![held];
        lines.extend(also_with(handle, successors));
        lines.join("\n")
    };
    let why = match (because, context_tokens) {
        (HeldBecause::InChat, _) => {
            return in_chat(
                "It gets the message as soon as it has nothing to do, or with the person's next prompt.",
            );
        }
        (HeldBecause::WaitsForPerson, _) => {
            return in_chat(
                "It is idle, and only the person's next prompt starts a turn there. The message goes along with that.",
            );
        }
        (HeldBecause::NoClient, _) => {
            return in_chat(
                "Nothing in that chat takes messages now: Meridian isn't connected to its CLI, or that doesn't take them. It gets this once that is so.",
            );
        }
        (HeldBecause::WiderLimits, _) => {
            let mut lines = vec![format!(
                "Not sent: {handle} has ended, and it may do more than this session, which is held to a sandbox. So nothing from \
                 here wakes it. The text is kept as {id}."
            )];
            lines.extend(gone_on(handle, successors));
            let person = Audience::Person.program();
            lines.push(format!(
                "Only your user can wake {handle} with it: {person} message {handle} --wake --held {id}"
            ));
            return lines.join("\n");
        }
        (HeldBecause::NeverWoken, _) => {
            "`idle.wake` says that no message wakes it by itself".to_owned()
        }
        (HeldBecause::Cold, tokens) => {
            let length = tokens
                .map(|it| format!(" ({it} tokens)"))
                .unwrap_or_default();
            format!(
                "its prompt cache has expired, so a turn reads its whole conversation{length} again at full price"
            )
        }
    };
    let what = match refused {
        true => format!("Not sent: {handle} has nothing to do now, and {why}. The text is kept."),
        false => in_chat(&format!(
            "It goes along with the person's next prompt: {why}."
        )),
    };
    if is_noted {
        return what;
    }
    let mut lines = vec![what];
    lines.extend(gone_on(handle, successors));
    let command = wake_command(held);
    lines.push(match successors.iter().any(|it| it.live) {
        true => format!("Only if {handle} itself is meant: {command}"),
        false => format!("To wake it with the message now: {command}"),
    });
    lines.join("\n")
}

/// Of an error that names who carries the work on. Any other is told like the errors of every command.
pub fn refused(error: &io::Error, handle: &str, json: bool) -> Option<String> {
    let refusal = error.get_ref()?.downcast_ref::<Refusal>()?;
    let Refusal {
        code, successors, ..
    } = refusal;
    let message = refusal.to_string();
    if successors.is_empty() {
        return None;
    }
    if json {
        let mut answer = json!({ "error": { "code": code, "message": message } });
        answer["successors"] = json!(successors);
        add_commands(&mut answer, handle, successors);
        return Some(answer.to_string());
    }
    let mut lines = vec![format!("Not sent: {message}.")];
    lines.extend(gone_on(handle, successors));
    Some(lines.join("\n"))
}

fn wake_command(held: &HeldBack) -> String {
    let HeldBack { handle, held, .. } = held;
    format!("{} message {handle} --wake --held {held}", program())
}

fn message_command(it: &Successor) -> String {
    format!("{} message {} <text>", program(), it.handle)
}

fn from_command(handle: &str) -> String {
    format!(
        "{} spawn --from {handle} --agent <agent> --prompt <text>",
        program()
    )
}

/// `command` is the one to go on with, so it is there only when one is sure to be right.
fn add_commands(answer: &mut Value, handle: &str, successors: &[Successor]) {
    let each = answer.get_mut("successors").and_then(Value::as_array_mut);
    for (it, successor) in each.into_iter().flatten().zip(successors) {
        it["command"] = json!(successor.live.then(|| message_command(successor)));
    }
    let mut live = successors.iter().filter(|it| it.live);
    match (live.next(), live.next()) {
        (Some(only), None) => {
            answer["command"] = json!(message_command(only));
            answer["alternative_command"] = json!(from_command(handle));
        }
        (Some(_), Some(_)) => answer["command"] = json!(from_command(handle)),
        (None, _) => {}
    }
}

/// A chat that is open in two programs takes no messages, and isn't over.
fn is_over(it: &Successor) -> bool {
    !matches!(it.status, SuccessorStatus::Running | SuccessorStatus::Idle)
}

/// Where the work of this one is now, and how to get there.
fn gone_on(handle: &str, successors: &[Successor]) -> Vec<String> {
    let Some(first) = successors.first() else {
        return Vec::new();
    };
    let are_forks = successors.iter().all(|it| it.relation == Relation::Fork);
    let are_over = successors.iter().all(is_over);
    let went = match are_forks {
        true => "It was forked",
        false => "Its work went on elsewhere",
    };
    let mut lines = vec![match (are_forks, first.live) {
        (true, true) => "It was forked, and this goes on:".to_owned(),
        (false, true) => "Its work goes on in:".to_owned(),
        (_, false) if are_over => format!("{went}, and that is over too:"),
        (_, false) => format!("{went}, and none of these takes messages now:"),
    }];
    match successors {
        [only] if only.live => {
            lines.extend(listed(successors, |_| None));
            lines.push(format!("To send it there: {}", message_command(only)));
        }
        _ => lines.extend(listed(successors, |it| {
            it.live.then(|| message_command(it))
        })),
    }
    if first.live {
        lines.push(format!(
            "For other work that has to know {handle}'s: {}",
            from_command(handle)
        ));
        return lines;
    }
    lines.push(format!(
        "To read how it stands: {} spawn show {}",
        program(),
        first.handle
    ));
    if are_over {
        lines.push(format!("To go on with it: {}", from_command(&first.handle)));
    }
    lines
}

/// Some of the words are another machine's.
fn listed(successors: &[Successor], command: impl Fn(&Successor) -> Option<String>) -> Vec<String> {
    let mut lines = Vec::new();
    for it in successors.iter().take(MOST_SHOWN) {
        let mut parts = vec![it.handle.clone(), stands(it).to_owned()];
        parts.extend(it.agent.clone());
        parts.extend(it.work.as_ref().map(|it| format!("work: {it}")));
        parts.push(format!("({})", came(it.relation)));
        lines.push(format!("  {}", plain_line(&parts.join("  "))));
        lines.extend(command(it).map(|it| format!("    {it}")));
    }
    let more = successors.len().saturating_sub(MOST_SHOWN);
    if more > 0 {
        lines.push(format!("  +{more} more, which --json lists"));
    }
    lines
}

fn stands(it: &Successor) -> &'static str {
    match (it.status, it.idle) {
        (SuccessorStatus::Running, _) => "running",
        (SuccessorStatus::Idle, Some(Warmth::Cold)) => "idle (cold)",
        (SuccessorStatus::Idle, _) => "idle",
        (SuccessorStatus::Succeeded, _) => "succeeded",
        (SuccessorStatus::Failed, _) => "failed",
        (SuccessorStatus::Cancelled, _) => "cancelled",
        (SuccessorStatus::Unknown, _) => "ended",
    }
}

fn came(relation: Relation) -> &'static str {
    match relation {
        Relation::Moved => "its person went on there",
        Relation::From => "started from it",
        Relation::Fork => "a fork, with a task of its own",
    }
}
