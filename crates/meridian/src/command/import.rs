//! `import`.

use super::args::{Args, absolute};
use super::{Action, Common, DONE, Entry, Reply, action};
use crate::listing;
use crate::session_search::fill;
use meridian::transport::{Home, python_home};
use meridian::wire::{ClientRequest, ClientResponse};
use serde_json::json;
use std::io;

pub const COMMANDS: &[Entry] = &[Entry {
    name: "import",
    summary: "bring over the chats and spawns of Python Meridian",
    usage: "\
usage:
  meridian-next import [--python-home <dir>]

  Bring over the chats and spawns that Python Meridian ran, with their reports. They are then in `spawn list`, `spawn show`
  and `session log`. Python Meridian's own files aren't changed, and it can go on running. Run this again at any time to
  bring over what is new or has changed.

  Each session keeps its ID, such as p1234 or c567. Where two projects used the same ID, the session used last keeps it and
  the other gets a new one. Inside its own project, the old ID still means it.
  A session is left behind when its CLI has deleted the conversation and there is no spawn record of it either.
  `spawn show` with its ID says what it was.
  They can't be continued or forked here yet, nor used with --from. `spawn show` says how to resume one in its CLI.

  --python-home <dir>   where Python Meridian keeps its state (default: $MERIDIAN_HOME, else ~/.meridian)
",
    parse,
}];

fn parse(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let given = args.value("--python-home")?;
    let given = given.map(|it| absolute(&it)).transpose()?;
    let home = given.or_else(python_home);
    let [] = args.positional("only --python-home")?;
    let home = home.ok_or("there is no home directory, so --python-home has to say where it is")?;
    let request = ClientRequest::Import { python_home: home };
    Ok(action(async move |client, json| {
        let ClientResponse::Imported(report) = client.ask(request).await? else {
            return Err(io::Error::other("the daemon didn't say what was imported"));
        };
        // So that the first search finds them. Without that it is the one that starts this.
        let _ = fill::start(&Home::from_environment()?, false);
        let text = match json {
            true => json!(report).to_string(),
            false => listing::import(&report),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}
