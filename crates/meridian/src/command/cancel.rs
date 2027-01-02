//! `spawn cancel`, `spawn done` and `spawn rearm`: when a spawn ends.

use super::args::Args;
use super::start::read_named;
use super::thread::thread_text;
use super::wait::Waiting;
use super::{Action, Commands, Common, DONE, Reply, UNFINISHED, action, done};
use meridian::wire::{ClientRequest, ThreadState, WaitEnd, duration};
use std::time::Duration;

/// What a cancel can take: 30 seconds to close, and cleaning up after.
const CANCEL_WAIT: Duration = Duration::from_secs(60);

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next spawn cancel <handle> [--give-up]
      End it and every spawn below it, and wait until they are gone. One on a machine that is away is cancelled
      once that is back. --give-up ends it here now. It may run on there: `spawn show` says until when.
  meridian-next spawn done [<handle>]
      Let it finish with its turn, without waiting for its own spawns, which are cancelled, for background commands or for
      what `spawn rearm` named. Without a handle: you yourself.
  meridian-next spawn rearm [<handle>] --reason <text> | --reason-file <path> [--long]
      Keep a spawn open past the end of its turn, for something that Meridian can't see: `spawn rearm --reason \"waiting
      for CI\" --long`. Your own spawns and background commands keep you open without it. Without a handle: you
      yourself. Once you have had nothing to do for 270 seconds you are asked, with your reason, whether you are done. With
      --long that comes after `timeouts.child_idle_seconds`, 1800. A message that comes meanwhile changes nothing about
      it. The answer to the question ends the spawn, unless you run this again. --reason-file - reads stdin. `spawn show`
      has the reason.
",
    parse: &[
        ("spawn cancel", parse_cancel),
        ("spawn done", parse_done),
        ("spawn rearm", parse_rearm),
    ],
};

fn parse_cancel(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let give_up = args.flag("--give-up");
    let [handle] = args.positional("one handle")?;
    Ok(action(async move |client, json| {
        let ThreadState {
            handle, assignment, ..
        } = client.settle_on(&handle).await?;
        let request = ClientRequest::Cancel {
            handle: handle.clone(),
            give_up,
        };
        done(client, request).await?;
        let waiting = Waiting {
            timeout: Some(CANCEL_WAIT),
            ..Waiting::on(handle, assignment)
        };
        let waited = waiting.wait(client).await?;
        let code = match waited.reason {
            WaitEnd::Finished => DONE,
            _ => UNFINISHED,
        };
        let text = thread_text(&waited.thread, json, Some(waited.reason))?;
        Ok(Reply::new(text, json, code))
    }))
}

/// The handle, or nothing for the spawn that asks.
fn whose(args: Args) -> Result<String, String> {
    let mut handles = args.words()?;
    match handles.len() {
        0 | 1 => Ok(handles.pop().unwrap_or_default()),
        _ => Err("expected one handle at most".to_owned()),
    }
}

fn parse_done(args: Args, _: &mut Common) -> Result<Action, String> {
    let handle = whose(args)?;
    Ok(action(async move |client, json| {
        let handle = client.settle_on(&handle).await?.handle;
        let request = ClientRequest::Done {
            handle: handle.clone(),
        };
        done(client, request).await?;
        let state = client.show(&handle, None).await?;
        let text = match json || state.status.is_over() {
            true => thread_text(&state, json, None)?,
            false => format!(
                "Done is noted: {handle} ends with its turn, and waits for nothing else. What it writes last is its report."
            ),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

fn parse_rearm(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let long = args.flag("--long");
    let reason = match (args.value("--reason")?, args.value("--reason-file")?) {
        (Some(reason), None) => Ok(reason),
        (None, Some(path)) => Err(path),
        _ => {
            return Err(
                "say why it stays open: --reason \"...\" or --reason-file <path>".to_owned(),
            );
        }
    };
    let handle = whose(args)?;
    Ok(action(async move |client, json| {
        let reason = reason.or_else(|path| read_named(path, client.origin.from_mcp))?;
        let handle = client.settle_on(&handle).await?.handle;
        let request = ClientRequest::Rearm {
            handle: handle.clone(),
            reason,
            long,
        };
        done(client, request).await?;
        let state = client.show(&handle, None).await?;
        let text = match (&state.kept_open, json) {
            (Some(it), false) => format!(
                "{handle} stays open: {}. Once it has had nothing to do for {}, it is asked whether it is done.",
                it.reason,
                duration(it.asked_after_seconds)
            ),
            _ => thread_text(&state, json, None)?,
        };
        Ok(Reply::new(text, json, DONE))
    }))
}
