//! The variables and folders that a project sets, which count only once its owner has seen them: they are shown at their terminal, and
//! they say yes or no.
//!
//! **Values are shown here and nowhere else**, since they can be secret. Without a terminal there are only names.
//!
//! **Whoever wrote the file may want to hide something in it**, so all is shown as TOML has it, on one line, and what a terminal
//! wouldn't show as it is comes escaped ([`visible`]).

use crate::person;
use meridian::git::PROJECT_FILE;
use meridian::wire::{EnvReview, refusal};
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

pub fn without_a_person(review: Option<EnvReview>, here: &str) -> io::Result<String> {
    let names = review.map_or(Vec::new(), |it| it.open());
    let names: Vec<_> = names.iter().map(|it| visible(it)).collect();
    if names.is_empty() {
        return Ok(format!("There is nothing left to confirm in {here}."));
    }
    let message = format!(
        "a person has to look at this, at a terminal and without --json: {}. Run `meridian-next config confirm` in {here} there",
        names.join(", ")
    );
    Err(refusal(message, "not_confirmed".to_owned()))
}

fn about(env: &EnvReview) -> String {
    let file = shown(&env.place.join(PROJECT_FILE));
    let mut text = match env.answer {
        Some(true) => format!("{file} sets this, which you have said yes to:\n\n"),
        Some(false) => format!("{file} sets this, which you have said no to:\n\n"),
        None => format!("{file} sets this for every agent in this project:\n\n"),
    };
    let variables = env.variables.iter();
    let variables = variables.map(|(name, value)| (visible(name), value));
    let folders = env.folders.iter();
    let folders = folders.map(|(name, path)| (format!("[{}]", visible(name)), path));
    for (name, value) in variables.chain(folders) {
        text += &format!("  {name} = {value:?}\n");
    }
    text += "\nWhoever writes that file sets them.";
    if !env.variables.is_empty() {
        text += " A variable can make programs load other code or connect elsewhere.";
    }
    if !env.folders.is_empty() {
        text += " An agent that asks before it acts works in these folders without asking.";
    }
    text + "\nYour answer also holds for what this project sets there later. With no, agents start without them. \
            `meridian-next config confirm` asks again.\nUse them? Type yes or no: "
}

pub fn shown(path: &Path) -> String {
    visible(&plain_path(path).display().to_string())
}

/// Without a character that a terminal obeys, or shows as nothing or in another order.
fn visible(text: &str) -> String {
    let each = text.chars().map(|it| match it {
        '"' | '\'' | '\\' => it.to_string(),
        it => it.escape_debug().to_string(),
    });
    each.collect()
}
