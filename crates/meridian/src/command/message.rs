//! `message`. What it says became of one is in `sent.rs`.

use super::args::Args;
use super::{Action, Common, DONE, Entry, Reply, action, environment, say_warnings};
use crate::client::unexpected;
use crate::sent;
use meridian::wire::{ClientRequest, ClientResponse};

pub const COMMANDS: &[Entry] = &[Entry {
    name: "message",
    summary: "send a message to a spawn or open chat",
    usage: "\
usage:
  meridian-next message <handle> <text> [--wake] [--may-join=false]
  meridian-next message <handle> --wake --held <id>

  Send a message to a spawn or open chat (remote: `<machine>/<handle>`). A working spawn reads it
  mid-turn unless --may-join=false. An ended local spawn restarts (remote ended spawns must be continued
  there). A cold idle spawn refuses with exit 1 and holds the text unless --wake is given (also wakes
  cancelled spawns). --held <id> sends a held message by its ID from `spawn show`.
  An open chat receives messages when idle or with its user's next prompt; held messages expire after 7 days.
  When a message isn't taken, the answer names any successor sessions (`--from`, `/clear`, forks).",
    parse,
}];

fn parse(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let may_join = match args.value("--may-join")?.as_deref() {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => return Err("--may-join is true or false".to_owned()),
    };
    let held = args.value("--held")?;
    let wake = args.flag("--wake") || held.is_some();
    let (handle, text) = match held {
        Some(_) => {
            let [handle] = args.positional("a handle, and no text with --held")?;
            (handle, String::new())
        }
        None => args.positional("a handle and one text")?.into(),
    };
    Ok(action(async move |client, json| {
        let request = ClientRequest::Message {
            handle: handle.clone(),
            text,
            may_join,
            wake,
            held,
            env: environment(),
        };
        let accepted = match client.ask(request).await {
            Ok(ClientResponse::Accepted(accepted)) => accepted,
            Ok(ClientResponse::Held(held)) => {
                let text = sent::held(&held, json);
                return Ok(Reply::new(text, json, u8::from(held.refused)));
            }
            Ok(other) => return Err(unexpected(&other)),
            Err(error) => {
                let addressed = client.name_here(&handle);
                let text = sent::refused(&error, &addressed, json).ok_or(error)?;
                return Ok(Reply::new(text, json, 1));
            }
        };
        let warnings = say_warnings(client, &accepted.warnings, json);
        let text = warnings + &sent::accepted(&accepted, may_join, json);
        Ok(Reply::new(text, json, DONE))
    }))
}
