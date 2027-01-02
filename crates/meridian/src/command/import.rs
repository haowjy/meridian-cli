//! `import`.

use super::args::{Args, absolute};
use super::{Action, Common, Entry, question};
use crate::listing;
use meridian::transport::python_home;
use meridian::wire::ClientRequest;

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
  Continue, message, fork or attach to one like any other: it goes on in the same conversation, as its agent is now and with
  no more rights than it had. One that runs under Python Meridian at that moment is refused, except for a fork and --from.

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
    Ok(question!(request, Imported, listing::import))
}
