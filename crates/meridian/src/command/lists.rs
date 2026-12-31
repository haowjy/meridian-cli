//! `spawn list` and `live`.

use super::args::{Args, here};
use super::{Action, Commands, Common, question};
use crate::listing;
use meridian::wire::{ClientRequest, SpawnView};

const LISTED: usize = 20;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next spawn list [--view <recent|active|all>] [--limit <n>] [--global] [--work <name>]
                           [--status <status>]
      The latest spawns of this project, by default 20. --global lists every project's active ones.
  meridian-next live [--global] [--local | --machine <machine>] [--refresh] [--details]
      What runs now: this project's spawns and open chats, here and on the other machines that you trust
      (`hub list`). A project is the same one there when both have the same `[project] id` in meridian.toml.
      HEARD says how long ago a machine told of a row. Each machine is asked when you look, and one that
      takes longer than a moment is shown as last heard: --refresh waits for it. A note says why nothing new comes
      from one. [for <machine>] marks a spawn that runs here for another.
      Outside of any project it lists every project, of this machine alone.
      --global                     every project, on every machine
      --local                      only what runs on this machine
      --machine <machine>          only what runs on that machine
      A spawn that you started here and that another machine runs is in the list by its handle here, with that
      machine under MACHINE. It is left out by --local. `spawn show <handle>` says where it runs, too.
      --refresh                    wait until the others have answered, up to 10 seconds
      --details                    more about each
",
    parse: &[("spawn list", parse_list), ("live", parse_live)],
};

fn parse_list(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let project_root = here()?;
    let view = match args.value("--view")?.as_deref() {
        None => None,
        Some("recent") => Some(SpawnView::Recent),
        Some("active") => Some(SpawnView::Active),
        Some("all") => Some(SpawnView::All),
        Some(_) => return Err("--view is recent, active or all".to_owned()),
    };
    let limit = args.value("--limit")?.map(|it| it.parse()).transpose();
    let request = ClientRequest::SpawnList {
        project: None,
        project_root,
        view,
        limit: limit
            .map_err(|_| "--limit needs a number")?
            .unwrap_or(LISTED),
        global: args.flag("--global"),
        work: args.value("--work")?,
        status: args.value("--status")?,
    };
    let [] = args.positional("only options")?;
    Ok(question!(request, Threads, |it| listing::threads(
        it, false
    )))
}

/// It takes the machine for itself: this one's daemon lists what it has heard of all.
fn parse_live(mut args: Args, common: &mut Common) -> Result<Action, String> {
    let project_root = here()?;
    let details = args.flag("--details");
    let local = args.flag("--local");
    if local && common.machine.is_some() {
        return Err("give --local or --machine, not both".to_owned());
    }
    let request = ClientRequest::Live {
        project_root,
        global: args.flag("--global"),
        machine: common.machine.take(),
        local,
        refresh: args.flag("--refresh"),
    };
    let [] = args.positional("only options")?;
    Ok(question!(request, Threads, |it| listing::threads(
        it, details
    )))
}
