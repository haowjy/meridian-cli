//! `spawn show`.

use super::args::Args;
use super::thread::thread_text;
use super::{Action, Common, DONE, Entry, Reply, action};

pub const COMMANDS: &[Entry] = &[Entry {
    name: "spawn show",
    summary: "show a spawn's status, report and details",
    usage: "\
usage:
  meridian-next spawn show <handle> [--assignment <id>] [--machine <machine>]

  Status, report (or text so far), and what it waits for. Default: its latest work; --assignment shows earlier work, by
  the ID that its report came with.
  A spawn on another machine is <machine>/<handle>. While that runs one that you started from here, its name there means
  that spawn; afterwards, what that machine has by it.",
    parse,
}];

fn parse(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let assignment = args.value("--assignment")?;
    let [handle] = args.positional("one handle")?;
    Ok(action(async move |client, json| {
        let state = client.show(&handle, assignment).await?;
        Ok(Reply::new(thread_text(&state, json, None)?, json, DONE))
    }))
}
