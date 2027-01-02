//! `check`, and the three commands of Python Meridian that it is made of.

use super::args::Args;
use super::{Action, Common, DONE, Entry, FAILED, Reply, action, say_warnings};
use crate::check::{Check, Severity, run};
use crate::client::program;
use crate::listing;
use meridian_engine::plain_path;
use serde_json::json;
use std::io;
use std::path::PathBuf;

pub const COMMANDS: &[Entry] = &[
    Entry {
        name: "check",
        summary: "check links, Mermaid diagrams and guides",
        usage: "\
usage:
  meridian-next check [<path>...] [--strict]

  Check Markdown files and Mermaid diagrams (.mmd, .mermaid), in these files and below these directories (default: the
  current one). Finds, each with its file and line:
  - links:    links to files that aren't there (headings and URLs aren't checked), [[wikilinks]] (not supported; use a
              Markdown link), Git conflict markers, and open `> [!FLAG]` blocks
  - mermaid:  diagrams of no known type, or with a block or `%%{` directive left open
  - guides:   broken links in AGENTS.md and .context/CONTEXT.md, and a .context/CONTEXT.md with no AGENTS.md beside it
  Exits with 1 if there are errors.

  --strict    warnings are errors too. Broken links outside of guides are warnings

  A .kgignore in a directory you name leaves files out of `links`, as a .gitignore does.",
        parse: |args, common| parse(args, common, None),
    },
    Entry {
        name: "kg check",
        summary: "old name for the links part of `check`",
        usage: "\
usage:
  meridian-next kg check [<path>...] [--strict]

  Only what `meridian-next check` finds about links. Use that instead.",
        parse: |args, common| parse(args, common, Some(Check::Links)),
    },
    Entry {
        name: "mermaid check",
        summary: "old name for the Mermaid part of `check`",
        usage: "\
usage:
  meridian-next mermaid check [<path>...] [--strict]

  Only what `meridian-next check` finds about Mermaid diagrams. Use that instead.",
        parse: |args, common| parse(args, common, Some(Check::Mermaid)),
    },
    Entry {
        name: "qi check",
        summary: "old name for the guides part of `check`",
        usage: "\
usage:
  meridian-next qi check [<path>...] [--strict]

  Only what `meridian-next check` finds about AGENTS.md and .context/. Use that instead.",
        parse: |args, common| parse(args, common, Some(Check::Guides)),
    },
];

/// `only` the one that an old name is for.
fn parse(mut args: Args, common: &mut Common, only: Option<Check>) -> Result<Action, String> {
    if common.machine.is_some() {
        return Err("`check` reads files here; run it on the other machine".to_owned());
    }
    let is_strict = args.flag("--strict");
    let mut paths: Vec<_> = args.words()?.into_iter().map(PathBuf::from).collect();
    let is_default = paths.is_empty();
    if is_default {
        paths.push(".".into());
    }
    Ok(action(async move |client, json| {
        let replaced = only.map(|_| {
            let program = program();
            format!(
                "`{program} check` does this and two more checks at once, and replaces this command"
            )
        });
        let replaced: Vec<_> = replaced.into_iter().collect();
        let warnings = say_warnings(client, &replaced, json);
        let checks = only.map_or(Check::ALL.to_vec(), |it| vec![it]);
        let asked = checks.clone();
        // Other calls of the tool go on meanwhile.
        let report = tokio::task::spawn_blocking(move || run(&paths, &asked)).await;
        let mut report = report.map_err(io::Error::other)??;
        let in_dir = is_default
            .then(|| std::env::current_dir().ok())
            .flatten()
            .map(|it| plain_path(&it));
        if is_strict {
            for finding in &mut report.findings {
                finding.severity = Severity::Error;
            }
        }
        let mut errors = report.findings.iter().map(|it| it.severity);
        let code = match errors.any(|it| it == Severity::Error) {
            true => FAILED,
            false => DONE,
        };
        let text = match json {
            true => {
                let mut answer = json!(report);
                answer["warnings"] = json!(replaced);
                answer.to_string()
            }
            false => warnings + &listing::findings(&report, &checks, in_dir.as_deref()),
        };
        Ok(Reply::new(text, json, code))
    }))
}
