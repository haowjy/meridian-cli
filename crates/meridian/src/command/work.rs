//! `work list` and `standing`.

use super::args::{Args, here};
use super::{Action, Commands, Common, question};
use crate::listing;
use meridian::wire::ClientRequest;

pub const COMMANDS: Commands = Commands {
    usage: "  meridian-next work list [--done]
      This project's work items, or with --done those that are finished.
  meridian-next standing [--work <name>]
      The standing orders for agents of this project, and the work item that you are on.
",
    parse: &[("work list", parse_list), ("standing", parse_standing)],
};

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
