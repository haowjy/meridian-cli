//! `config show`, `get`, `confirm` and `reload`.

use super::args::{Args, absolute, here};
use super::{Action, Common, DONE, Entry, Reply, action, question};
use crate::client::{Client, unexpected};
use crate::listing;
use crate::review;
use meridian::wire::{ClientRequest, ClientResponse};
use serde_json::json;
use std::io;
use std::path::PathBuf;

pub const COMMANDS: &[Entry] = &[
    Entry {
        name: "config show",
        summary: "show effective configuration and provenance",
        usage: "\
usage:
  meridian-next config show [--all]

  Show effective settings, where each value comes from, and when changes apply.
  --all    the idle settings of every harness too",
        parse: parse_show,
    },
    Entry {
        name: "config get",
        summary: "get a single configuration value",
        usage: "\
usage:
  meridian-next config get <key>

  Print the effective value of one configuration key.",
        parse: parse_get,
    },
    Entry {
        name: "config confirm",
        summary: "review and confirm project [env] and folder settings",
        usage: "\
usage:
  meridian-next config confirm

  Say whether `[env]`, `[workspace]` and `[context]` entries of this project's meridian.toml count, those added later too.
  Interactive (requires a terminal; person only).",
        parse: parse_confirm,
    },
    Entry {
        name: "config reload",
        summary: "reload configuration files",
        usage: "\
usage:
  meridian-next config reload [--dry-run] [--force]

  Re-read configuration files, which otherwise happens within seconds (invalid files keep previous settings; confirms
  nothing).
  --dry-run    validate without applying
  --force      have warm spawns rebuild their profile on next start (running spawns continue; person only)",
        parse: parse_reload,
    },
];

fn parse_show(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let request = ClientRequest::ConfigShow {
        project_root: here()?,
        all: args.flag("--all"),
    };
    let [] = args.positional("only options")?;
    Ok(question!(request, ConfigShown, listing::config))
}

fn parse_get(args: Args, _: &mut Common) -> Result<Action, String> {
    let project_root = here()?;
    let [key] = args.positional("one key")?;
    let request = ClientRequest::ConfigGet { project_root, key };
    Ok(question!(request, ConfigSetting, listing::setting))
}

fn parse_confirm(args: Args, common: &mut Common) -> Result<Action, String> {
    if common.machine.is_some() {
        return Err(
            "each machine asks its own user: run `config confirm` on the other one".to_owned(),
        );
    }
    let [] = args.positional("only options")?;
    // What the files of the project around this directory say.
    let directory = absolute(".")?;
    Ok(action(async move |client, json| {
        let said = confirm(client, directory).await?;
        let text = match json {
            true => json!({ "unconfirmed": [] }).to_string(),
            false => said,
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

async fn confirm(client: &Client, directory: PathBuf) -> io::Result<String> {
    let here = review::shown(&directory);
    let request = ClientRequest::ConfigReview {
        project_root: Some(directory),
    };
    let found = match client.ask(request).await? {
        ClientResponse::ConfigReview(review) => review,
        other => return Err(unexpected(&other)),
    };
    if !client.asks_person {
        return review::without_a_person(found, &here);
    }
    let Some(env) = found else {
        return Ok(format!("There is nothing to confirm in {here}."));
    };
    Ok(match client.settle(&env).await? {
        true => "They count for every agent that starts in this project.",
        false => "Agents start without them.",
    }
    .to_owned())
}

fn parse_reload(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let request = ClientRequest::ConfigReload {
        project_root: here()?,
        force: args.flag("--force"),
        dry_run: args.flag("--dry-run"),
    };
    let [] = args.positional("only options")?;
    Ok(question!(request, ConfigReloaded, listing::reloaded))
}
