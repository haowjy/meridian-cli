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
  meridian-next message <handle> <text> [--wake] [--may-join=false] [--machine <machine>]
  meridian-next message <handle> --held <id> [--machine <machine>]

  To a spawn: a working one reads it mid-turn, or with --may-join=false after that. An ended one starts again (one that
  ran on another machine: only by a command there). One that is idle with an expired prompt cache, unless its
  conversation is short (`idle.min_warm_tokens`), refuses with exit 1: its text is kept but not sent until you say so.
  --wake         send it all the same; also wakes a cancelled spawn
  --held <id>    send a kept message, by the ID in the answer and in `spawn show`

  To an open chat: it arrives once the chat is idle, or with its user's next prompt. A cold chat waits for that prompt,
  unless --wake is given. After the user stopped a turn, or before their first prompt, even --wake waits. After 7 days
  the message expires, and only --held sends it. A chat that isn't open takes none.

  When a message isn't taken, the answer names the sessions that go on with the work (`--from`, `/clear`, forks) and the
  command for each; nothing is sent there by itself. A cold chat refuses while such a session, other than a fork, is open.
  A handle on another machine is <machine>/<handle>, or --machine.",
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
