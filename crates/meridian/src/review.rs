//! What a project's files say that counts only once its owner has seen it: it is shown at their terminal, and they say yes or no.
//!
//! **Values are shown here and nowhere else**, since they can be secret. Without a terminal there are only names.
//!
//! **Whoever wrote the files may want to hide something in them**, so all is shown as TOML has it, on one line, and what a terminal
//! wouldn't show as it is comes escaped ([`visible`]).

use crate::person;
use meridian::config::load::EnvStanding;
use meridian::git::PROJECT_FILE;
use meridian::mars_settings::SettingChange;
use meridian::wire::{ClientRequest, EnvChange, EnvReview, EnvVariable, ProjectReview};
use meridian_engine::plain_path;
use std::io;
use std::path::Path;

/// What they have said. `None` of what they weren't asked.
pub struct Answers {
    pub changed: Option<bool>,
    pub env: Option<bool>,
}

impl Answers {
    /// To have them kept, for just what was shown.
    pub fn to(&self, review: ProjectReview) -> ClientRequest {
        ClientRequest::ConfigConfirm {
            project_root: review.project_root,
            seen: review.seen,
            changed: self.changed == Some(true),
            env: self.env,
        }
    }
}

/// Before something starts. What there is to keep then, or an error, which means that nothing is to start.
pub fn before_start(review: ProjectReview) -> io::Result<ClientRequest> {
    let answers = ask(&review)?;
    // Else its next look would ask about the same again.
    if answers.changed == Some(false) {
        return Err(io::Error::other(format!(
            "nothing was started, as you didn't confirm what changed. Undo it, or run `meridian-next config confirm` in {} once it is \
             right",
            shown(&review.project_root)
        )));
    }
    Ok(answers.to(review))
}

pub fn ask(review: &ProjectReview) -> io::Result<Answers> {
    let root = &review.project_root;
    let changed =
        (!review.changed.is_empty()).then(|| yes_or_no(&about_changes(root, &review.changed)));
    let changed = changed.transpose()?;
    let env = review.env.as_ref();
    let env = env.map(|it| yes_or_no(&about_env(root, it))).transpose()?;
    Ok(Answers { changed, env })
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

fn about_changes(root: &Path, changes: &[SettingChange]) -> String {
    let mut text = format!(
        "In {} a sandboxed agent has worked, and it may have changed this since:\n\n",
        shown(root)
    );
    let value = |it: &Option<String>| it.as_deref().map_or("not set".to_owned(), visible);
    for it in changes {
        let name = visible(&it.name);
        text += &match (&it.before, &it.now) {
            (None, None) => format!("  {name}\n"),
            (before, now) => format!("  {name}: {}, was {}\n", value(now), value(before)),
        };
    }
    text + "\nThese settings say what your agents may do, and which project this is on your other machines.\n\
            Are they right? Type yes or no: "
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
