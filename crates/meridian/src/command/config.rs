//! `config show`, `get`, `confirm` and `reload`.

use super::args::{Args, absolute, here};
use super::{Action, Commands, Common, DONE, Reply, action, question};
use crate::confirm::confirm;
use crate::listing;
use meridian::wire::ClientRequest;
use serde_json::json;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next config show [--all]
      Every setting here: its value, where that comes from, and when a change of it applies.
  meridian-next config get <key>
  meridian-next config confirm
      Look at the variables and folders that this project's meridian.toml gives its agents, which count only once its
      user has agreed. It shows them and asks, so it needs a terminal. For a person only.
  meridian-next config reload [--dry-run] [--force]
      Read the files again, which otherwise happens within seconds. With a mistake in them the settings
      stay as they were. It confirms nothing. --dry-run only checks. --force has spawns whose prompt cache is
      still warm start by the new settings too, next time; nothing that runs is ended.
",
    parse: &[("config show", parse_show), ("config get", parse_get), ("config confirm", parse_confirm), ("config reload", parse_reload)],
};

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

fn parse_reload(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let request = ClientRequest::ConfigReload {
        project_root: here()?,
        force: args.flag("--force"),
        dry_run: args.flag("--dry-run"),
    };
    let [] = args.positional("only options")?;
    Ok(question!(request, ConfigReloaded, listing::reloaded))
}
