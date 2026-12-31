//! `spawn show`.

use super::args::Args;
use super::thread::thread_text;
use super::{Action, Commands, Common, DONE, Reply, action};

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next spawn show <handle> [--assignment <id>]
      How it stands: its report, or its text so far, and what it waits for. By default for the latest work it was
      given; a report that came to you names its own with --assignment.
",
    parse: &[("spawn show", parse)],
};

fn parse(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let assignment = args.value("--assignment")?;
    let [handle] = args.positional("one handle")?;
    Ok(action(async move |client, json| {
        let state = client.show(&handle, assignment).await?;
        Ok(Reply::new(thread_text(&state, json, None)?, json, DONE))
    }))
}
