//! `spawn list` and `live`.

use super::args::{Args, here};
use super::{Action, Common, Entry, question};
use crate::listing;
use meridian::wire::{ClientRequest, SpawnView};

const LISTED: usize = 20;

pub const COMMANDS: &[Entry] = &[
    Entry {
        name: "spawn list",
        summary: "list recent or active spawns",
        usage: "\
usage:
  meridian-next spawn list [--view <recent|active|all>] [--limit <n>] [--global] [--work <name>]
                           [--status <status>] [--machine <machine>]

  Latest spawns of this project (default: 20). --global lists every project's active spawns.",
        parse: parse_list,
    },
    Entry {
        name: "live",
        summary: "list running spawns and open chats",
        usage: "\
usage:
  meridian-next live [--global] [--local | --machine <machine>] [--refresh] [--details]

  Running spawns and open chats in this project, here and on trusted hub machines (`hub list`) whose project has the
  same `[project] id`. Outside a project, lists every local project. Those of other machines show as <machine>/<handle>;
  a spawn of yours that runs there has its handle here. [for <machine>] marks one that runs here for another machine.
  HEARD is how long ago a machine told of a row; a slow one is shown as last heard.

  --global               every project, on every machine
  --local                this machine only (excludes spawns running remotely)
  --machine <machine>    that machine only
  --refresh              wait up to 10s for other machines to answer
  --details              more detail per row",
        parse: parse_live,
    },
];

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
        chats: false,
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
