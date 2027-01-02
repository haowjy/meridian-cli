//! `schema`.

use super::args::Args;
use super::{Action, Common, DONE, Entry, Reply, action};
use crate::listing;
use meridian::registry::describe;
use meridian::wire::refusal;
use serde_json::json;
use std::io;

pub const COMMANDS: &[Entry] = &[Entry {
    name: "schema",
    summary: "print JSON Schema for daemon operations",
    usage: "\
usage:
  meridian-next schema [<operation>]

  List daemon operations, or print the JSON Schema of one operation.",
    parse,
}];

fn parse(args: Args, common: &mut Common) -> Result<Action, String> {
    if common.machine.is_some() {
        return Err("`schema` tells of this program; run it on the other machine".to_owned());
    }
    let mut words = args.words()?;
    let name = words.pop();
    if !words.is_empty() {
        return Err("expected one operation at most".to_owned());
    }
    Ok(action(async move |_, json| {
        Ok(Reply::new(schema(name.as_deref(), json)?, json, DONE))
    }))
}

/// Known here, so no daemon is asked.
fn schema(name: Option<&str>, json: bool) -> io::Result<String> {
    let schemas = describe(name).ok_or_else(|| {
        let name = name.unwrap_or_default();
        let problem = format!("there is no operation {name}; `schema` lists them");
        refusal(problem, "not_found".to_owned())
    })?;
    Ok(match (name, json) {
        (None, false) => listing::operations(&schemas),
        (None, true) => json!(schemas).to_string(),
        (Some(_), true) => json!(schemas.operations[0]).to_string(),
        (Some(_), false) => serde_json::to_string_pretty(&schemas.operations[0])?,
    })
}
