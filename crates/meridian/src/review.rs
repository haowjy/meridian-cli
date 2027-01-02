//! The variables and folders that a project sets, which count only once its owner has seen them: they are shown at their terminal, and
//! they say yes or no.
//!
//! **Values are shown here and nowhere else**, since they can be secret. Without a terminal there are only names.
//!
//! **Whoever wrote the file may want to hide something in it**, so all is shown as TOML has it, on one line, and what a terminal
//! wouldn't show as it is comes escaped ([`visible`]).

use crate::person;
use meridian::config::load::EnvStanding;
use meridian::git::PROJECT_FILE;
use meridian::wire::{EnvChange, EnvReview, EnvVariable};
use meridian_engine::plain_path;
use std::io;
use std::path::Path;

/// Whether it is to count.
pub fn ask(env: &EnvReview) -> io::Result<bool> {
    let mut question = about(env);
    loop {
        match person::answer(&question)?.as_deref() {
            Some("yes" | "y") => return Ok(true),
            Some("no" | "n") => return Ok(false),
            // An answer is remembered, so none is made up.
            None => return Err(io::Error::other("there was no answer, so nothing was done")),
            Some(_) => question = "Type yes or no: ".to_owned(),
        }
    }
}

fn about(env: &EnvReview) -> String {
    let file = shown(&env.place.join(PROJECT_FILE));
    let mut all = env.variables.iter().chain(&env.folders);
    let has_changed = !env.gone.is_empty() || all.any(|it| it.change.is_some());
    let mut text = match (env.standing, has_changed) {
        (EnvStanding::Counts, _) => {
            format!("{file} sets this, which you have said yes to:\n\n")
        }
        (EnvStanding::Declined, _) => {
            format!("{file} sets this, which you have said no to:\n\n")
        }
        (EnvStanding::Unanswered, true) => {
            format!("What {file} sets has changed since you were asked:\n\n")
        }
        (EnvStanding::Unanswered, false) => {
            format!("{file} sets this for every agent in this project:\n\n")
        }
    };
    let variables = env.variables.iter();
    let variables = variables.map(|it| (visible(&it.name), it));
    let folders = env.folders.iter();
    let folders = folders.map(|it| (format!("[workspace.{}] path", visible(&it.name)), it));
    for (name, EnvVariable { value, change, .. }) in variables.chain(folders) {
        let change = match change {
            None => "",
            Some(EnvChange::New) => "   (new)",
            Some(EnvChange::Changed) => "   (changed)",
        };
        text += &format!("  {name} = {value:?}{change}\n");
    }
    for name in &env.gone {
        text += &format!("  {} is gone\n", visible(name));
    }
    text += "\nWhoever writes that file sets them.";
    if !env.variables.is_empty() {
        text += " A variable can make programs load other code or connect elsewhere.";
    }
    if !env.folders.is_empty() {
        text += " An agent that asks before it acts works in these folders without asking.";
    }
    text + "\nYour answer holds until one of them changes. With no, agents start without them.\nUse them? Type yes or no: "
}

pub fn shown(path: &Path) -> String {
    visible(&plain_path(path).display().to_string())
}

/// Without a character that a terminal obeys, or shows as nothing or in another order.
pub fn visible(text: &str) -> String {
    let each = text.chars().map(|it| match it {
        '"' | '\'' | '\\' => it.to_string(),
        it => it.escape_debug().to_string(),
    });
    each.collect()
}
