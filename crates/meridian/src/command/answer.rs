//! `spawn answer`: the person's answer to a permission request.

use super::args::Args;
use super::{Action, Commands, Common, DONE, Reply, action, done};
use meridian::wire::ClientRequest;
use serde_json::json;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next spawn answer <handle> <request> (--allow | --deny [<why>])
      Answer a permission request, as `spawn show` names it. Only a person may answer, and no agent is told
      of it. Unanswered it is declined after 4 minutes.
",
    parse: &[("spawn answer", parse)],
};

fn parse(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let (allow, deny) = (args.flag("--allow"), args.flag("--deny"));
    if allow == deny {
        return Err("say --allow or --deny".to_owned());
    }
    let mut words = args.words()?.into_iter();
    let named = (words.next(), words.next());
    let (Some(handle), Some(request)) = named else {
        return Err("name the spawn and its request, as `spawn show` does".to_owned());
    };
    let why = words.next();
    if words.next().is_some() || (allow && why.is_some()) {
        return Err("expected a handle, a request and, with --deny, one reason".to_owned());
    }
    Ok(action(async move |client, json| {
        let answer = ClientRequest::Answer {
            handle: handle.clone(),
            request_id: request.clone(),
            allow,
            message: why,
        };
        done(client, answer).await?;
        let word = if allow { "Allowed" } else { "Denied" };
        let text = match json {
            true => json!({ "handle": handle, "request": request, "allow": allow }).to_string(),
            false => format!("{word}. {handle} goes on"),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}
