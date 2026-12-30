//! What a project's files say that counts only once its owner has seen it: it is shown at their terminal, and they say yes or no.
//!
//! **Values are shown here and nowhere else**, since they can be secret. Without a terminal there are only names.
//!
//! **Whoever wrote the files may want to hide something in them**, so all is shown as TOML has it, on one line, and what a terminal
//! wouldn't show as it is comes escaped ([`visible`]).

use crate::person;
use meridian::config::load::EnvStanding;
use meridian::git::PROJECT_FILE;
use meridian::mars_settings::{SettingChange, SettingChanges};
use meridian::wire::{EnvChange, EnvReview, EnvVariable, PartReview, Says};
use meridian_engine::plain_path;
use std::io;
use std::path::Path;

/// Whether it is to count.
pub fn ask(review: &PartReview) -> io::Result<bool> {
    let place = &review.place;
    yes_or_no(&match &review.says {
        Says::Id(change) => about_id(place, change),
        Says::Mars(changes) => about_mars(place, changes),
        Says::Env(env) => about_env(place, env),
    })
}

fn yes_or_no(question: &str) -> io::Result<bool> {
    let mut question = question.to_owned();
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

/// What a sandboxed agent may have written.
fn about_change(place: &Path, lines: &str, means: &str) -> String {
    format!(
        "In {} a sandboxed agent has worked, and it may have changed this since:\n\n{lines}\n{means}\nIs this right? Type yes or no: ",
        shown(place)
    )
}

fn about_id(place: &Path, SettingChange { name, before, now }: &SettingChange) -> String {
    let value = |it: &Option<String>, none: &str| {
        let shown = it.as_ref().map(|it| visible(&format!("{it:?}")));
        shown.unwrap_or(none.to_owned())
    };
    let (now, before) = (
        value(now, "not set"),
        value(before, "none that you confirmed"),
    );
    about_change(
        place,
        &format!("  {}: {now}, was {before}\n", visible(name)),
        "It says which project this is on your other machines.",
    )
}

fn about_mars(place: &Path, changes: &SettingChanges) -> String {
    let file = changes.file.iter().map(|it| format!("  {}\n", visible(it)));
    let mut lines: String = file.collect();
    for SettingChange { name, before, now } in &changes.settings {
        let was = match (before, now) {
            (before, now) if before == now => String::new(),
            (Some(before), _) => format!(", was {}", visible(before)),
            // It is new with its file, which the first line says.
            (None, _) if changes.file.is_some() => String::new(),
            (None, _) => ", was not set".to_owned(),
        };
        let now = now.as_deref().map_or("not set".to_owned(), visible);
        lines += &format!("  {}: {now}{was}\n", visible(name));
    }
    about_change(
        place,
        &lines,
        "It says what your agents may do and what they are told.",
    )
}

fn about_env(root: &Path, env: &EnvReview) -> String {
    let file = shown(&root.join(PROJECT_FILE));
    let has_changed = !env.gone.is_empty() || env.variables.iter().any(|it| it.change.is_some());
    let mut text = match (env.standing, has_changed) {
        (EnvStanding::Counts, _) => {
            format!("{file} sets these variables, which you have said yes to:\n\n")
        }
        (EnvStanding::Declined, _) => {
            format!("{file} sets these variables, which you have said no to:\n\n")
        }
        (EnvStanding::Unanswered, true) => {
            format!("The variables that {file} sets have changed since you were asked:\n\n")
        }
        (EnvStanding::Unanswered, false) => {
            format!("{file} sets variables for every agent in this project:\n\n")
        }
    };
    for EnvVariable {
        name,
        value,
        change,
    } in &env.variables
    {
        let change = match change {
            None => "",
            Some(EnvChange::New) => "   (new)",
            Some(EnvChange::Changed) => "   (changed)",
        };
        text += &format!("  {} = {value:?}{change}\n", visible(name));
    }
    for name in &env.gone {
        text += &format!("  {} is gone\n", visible(name));
    }
    text + "\nWhoever writes that file sets them, and a variable can make programs load other code or connect elsewhere.\n\
            Your answer holds until one of them changes. With no, agents start without them.\n\
            Use them? Type yes or no: "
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
