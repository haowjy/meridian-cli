//! `work list` and `standing`.

use super::args::{Args, here};
use super::{Action, Common, Entry, question};
use crate::listing;
use meridian::wire::ClientRequest;

pub const COMMANDS: &[Entry] = &[
    Entry {
        name: "work list",
        summary: "list this project's work items",
        usage: "\
usage:
  meridian-next work list [--done]

  List active work items of this project (--done for archived items).",
        parse: parse_list,
    },
    Entry {
        name: "standing",
        summary: "show standing orders and current work item",
        usage: "\
usage:
  meridian-next standing [--work <name>]

  Print standing orders for agents in this project and the goal/status of your work item (or --work).",
        parse: parse_standing,
    },
];

fn parse_list(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let request = ClientRequest::WorkList {
        project_root: here()?,
        done: args.flag("--done"),
    };
    let [] = args.positional("only options")?;
    Ok(question!(request, Work, listing::work))
}

fn parse_standing(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let request = ClientRequest::Standing {
        project_root: here()?,
        work: args.value("--work")?,
    };
    let [] = args.positional("only options")?;
    Ok(question!(request, Standing, listing::standing))
}
