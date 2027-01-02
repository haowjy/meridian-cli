//! What the owner has said of what a project gives to every agent in it: the variables in `[env]` of its `meridian.toml`, the folders
//! in `[workspace]`, and those contexts that are in a clone.
//!
//! **A clone can bring them, and a variable can have any program run any code**, so the owner is asked once for each project, and that
//! covers what changes in them later too. They count only after a yes, which [`Daemon::configuration`] sees to for all that reads them.
//! Without an answer everything starts without them, and says so ([`unconfirmed`]).
//!
//! **The start itself raises the question** ([`Daemon::clear`]), and has left no trace by then. With its owner at a terminal the answer is a
//! review instead ([`Daemon::ask_instead`]), and their client asks for the same start again once the answer is kept. So nothing foresees
//! what a start will need, and nothing rests on the question.
//!
//! The values can be secret: they go to the owner's terminal, and into no log, journal, warning or answer to an agent.

use super::Daemon;
use super::requests::Asked;
use crate::config::load::CompiledConfig;
use crate::git::PROJECT_FILE;
use crate::transport::replace_private;
use crate::wire::{ClientResponse, EnvReview, Refusal};
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// More of them say nothing more.
const NAMED: usize = 5;

/// The file, for all projects of this home, by root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    env: BTreeMap<PathBuf, Answer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Answer {
    counts: bool,
}

/// Why this goes without what its project sets: the owner of the project at this root hasn't answered for it.
pub fn unanswered(root: &Path, message: String) -> io::Error {
    let refusal = Refusal {
        unanswered: Some(root.to_owned()),
        ..Refusal::new("not_confirmed", message)
    };
    io::Error::new(io::ErrorKind::PermissionDenied, refusal)
}

fn listed<'a>(names: impl ExactSizeIterator<Item = &'a str>) -> String {
    let more = names.len().saturating_sub(NAMED);
    let named: Vec<_> = names.take(NAMED).collect();
    let named = named.join(", ");
    match more {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

/// What this project sets and waits for its owner to look at it, by name, and how they do that. For everyone, so without the values.
pub fn unconfirmed(root: Option<&Path>, config: &CompiledConfig) -> Option<String> {
    let root = plain_path(root?);
    if config.project_agreed.is_some() {
        return None;
    }
    let mut open = Vec::new();
    if !config.project_env.is_empty() {
        let names = listed(config.project_env.keys().map(String::as_str));
        open.push(format!("`[env]`: {names}"));
    }
    if !config.project_folders.is_empty() {
        let names = config.project_folders.keys();
        let names: Vec<_> = names.map(|it| format!("`[{it}]`")).collect();
        open.push(listed(names.iter().map(String::as_str)));
    }
    (!open.is_empty()).then(|| {
        format!(
            "this in {} doesn't count until the user has looked at it: {}. `meridian-next config confirm` in {} shows it at a \
             terminal, and asks",
            root.join(PROJECT_FILE).display(),
            open.join(", "),
            root.display()
        )
    })
}

fn has_none(config: &CompiledConfig) -> bool {
    config.project_env.is_empty() && config.project_folders.is_empty()
}

impl Daemon {
    fn confirmed_path(&self) -> PathBuf {
        self.home.root.join("state/confirmed.json")
    }

    /// One that can't be read is as good as none: everything in it is asked about again.
    fn confirmed(&self) -> io::Result<Record> {
        match std::fs::read(self.confirmed_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Record::default()),
            text => Ok(serde_json::from_slice(&text?).unwrap_or_default()),
        }
    }

    /// Of the project at this root, with its file as it was last taken in. `None` where it sets none of it. For its owner alone, or
    /// its names for anyone.
    pub fn review(&self, root: &Path) -> io::Result<Option<EnvReview>> {
        let config = self.unanswered_configuration(Some(root))?;
        if has_none(&config) {
            return Ok(None);
        }
        let answer = self.confirmed()?.env.get(root).map(|it| it.counts);
        Ok(Some(EnvReview {
            place: root.to_owned(),
            answer,
            variables: config.project_env.clone(),
            folders: config.project_folders.clone(),
        }))
    }

    /// Where this says what its owner hasn't answered for and they are there, the question.
    pub fn ask_instead(&self, asked: &Asked, why: io::Error) -> io::Result<ClientResponse> {
        let refusal = why.get_ref().and_then(|it| it.downcast_ref::<Refusal>());
        let root = refusal.and_then(|it| it.unanswered.as_ref());
        let Some(root) = root.filter(|_| asked.has_person()) else {
            return Err(why);
        };
        match self.review(root)? {
            Some(review) => Ok(ClientResponse::Unconfirmed(review)),
            // It was put right just now.
            None => Err(why),
        }
    }

    /// Its owner's answer, also for what it sets later.
    pub fn confirm(&self, root: &Path, counts: bool) -> io::Result<()> {
        let mut record = self.confirmed()?;
        record.env.insert(root.to_owned(), Answer { counts });
        replace_private(&self.confirmed_path(), &serde_json::to_vec(&record)?)
    }

    /// The configuration of this root, with the project's own variables and folders in it if its owner has said yes.
    pub fn with_project_env(
        &self,
        root: Option<&Path>,
        config: Arc<CompiledConfig>,
    ) -> io::Result<Arc<CompiledConfig>> {
        let Some(root) = root.filter(|_| !has_none(&config)) else {
            return Ok(config);
        };
        let Some(answer) = self.confirmed()?.env.remove(root) else {
            return Ok(config);
        };
        let mut config = CompiledConfig::clone(&config);
        config.answered(answer.counts);
        Ok(Arc::new(config))
    }
}
