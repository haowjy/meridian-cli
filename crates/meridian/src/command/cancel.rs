//! `spawn cancel` and `spawn done`, which end what a spawn does or waits for.

use super::args::Args;
use super::thread::thread_text;
use super::wait::Waiting;
use super::{Action, Commands, Common, DONE, Reply, UNFINISHED, action, done};
use meridian::wire::{ClientRequest, ThreadState, WaitEnd};
use std::time::Duration;

/// What a cancel can take: 30 seconds to close, and cleaning up after.
const CANCEL_WAIT: Duration = Duration::from_secs(60);

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next spawn cancel <handle> [--give-up]
      End it and every spawn below it, and wait until they are gone. One on a machine that is away is cancelled
      once that is back. --give-up ends it here now. It may run on there: `spawn show` says until when.
  meridian-next spawn done <handle>
      Let it finish without waiting for its own spawns, which are cancelled, or background commands.
",
    parse: &[("spawn cancel", parse_cancel), ("spawn done", parse_done)],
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
            through_permissions: true,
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

fn parse_done(args: Args, _: &mut Common) -> Result<Action, String> {
    let [handle] = args.positional("one handle")?;
    Ok(action(async move |client, json| {
        let handle = client.settle_on(&handle).await?.handle;
        let request = ClientRequest::Done {
            handle: handle.clone(),
        };
        done(client, request).await?;
        let state = client.show(&handle, None).await?;
        Ok(Reply::new(thread_text(&state, json, None)?, json, DONE))
    }))
}
