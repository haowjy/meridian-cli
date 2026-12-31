//! `message`. What it says became of one is in `sent.rs`.

use super::args::Args;
use super::{Action, Commands, Common, DONE, Reply, action, environment, say_warnings};
use crate::client::unexpected;
use crate::sent;
use meridian::wire::{ClientRequest, ClientResponse};

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next message <handle> <text> [--wake] [--may-join=false]
  meridian-next message <handle> --wake --held <id>
      Tell it something. A working spawn reads it in its running execution, or after that with
      --may-join=false. An ended one starts again, but one that ran on another machine does so only by a
      command there. While it runs there, a message from here reaches it, by either of its names.
      One with nothing to do whose prompt cache has expired would read its whole conversation again at full
      price. Unless that is short (`idle.min_warm_tokens`) the message is refused with exit code 1, also while the
      spawn waits for its own, and only its text is kept. --wake sends it all the same, and wakes a cancelled
      spawn too. --held sends one that was kept, by the ID that the answer and `spawn show` give. `idle.wake` says
      when a message wakes a spawn by itself.
      A chat that is open gets a message as soon as it has nothing to do, or with its person's next prompt. While
      it is cold only the prompt brings it. --wake doesn't wait for that. After the person stopped its turn, or before
      their first prompt since it was opened, nothing but their prompt brings it, --wake or not. After 7 days without either the message
      has expired: it stays in `spawn show`, and only --held sends it. A chat that isn't open takes none.
      The answer to a message that the session doesn't take names the sessions that its work goes on in: those
      started --from it, those that its person went on in with /clear or the like, and its forks. It gives the
      command that sends to each, and nothing is sent there by itself. While such a session is open, also a chat that is
      cold gets nothing without --wake, unless that session is a fork, which has a task of its own. What was
      started on a machine that is neither this one nor the session's isn't known here, and so not named.
      A chat on another machine that doesn't know of such a session keeps the message for its person's prompt all
      the same. The answer then names the session, and there is nothing more to send.
",
    parse: &[("message", parse)],
};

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
