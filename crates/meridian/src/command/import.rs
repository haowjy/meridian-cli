//! `import`.

use super::args::{Args, absolute};
use super::{Action, Commands, Common, DONE, Reply, action};
use crate::listing;
use crate::session_search::fill;
use meridian::transport::{Home, python_home};
use meridian::wire::{ClientRequest, ClientResponse};
use serde_json::json;
use std::io;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next import [--python-home <dir>]
      Bring over the chats and spawns that Python Meridian ran, from ~/.meridian or $MERIDIAN_HOME, or from <dir>. After that they are in
      `spawn list` and are shown by `spawn show`, with their reports, and `session log` reads them. Nothing of Python Meridian's is
      changed, and it can go on running. Run it again whenever you like: it brings what is new and what has changed since.
      Each keeps its ID, such as p1234 or c567. Where two projects used the same one, the session used last keeps it and
      the other gets a new one; inside its own project the old one still means it.
      A session is left behind when its CLI has deleted the conversation and there is no spawn record of it either.
      `spawn show` with the ID of one says what it was.
      They can't be continued or forked here yet, nor used with --from. `spawn show` says how to resume one in its CLI.
",
    parse: &[("import", parse)],
};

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
