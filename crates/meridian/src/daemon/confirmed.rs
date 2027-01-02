//! What the owner has said of what a project gives to every agent in it: the variables in `[env]` of its `meridian.toml`, the folders
//! in `[workspace]`, and those contexts that are in a clone.
//!
//! **A clone can bring them. A variable can have any program run any code, and in a folder an agent works without a question**, so they
//! are asked about in every project, the folders only where the agent asks before it acts. They count only while they are what the owner has said
//! yes to, which [`Daemon::configuration`] sees to for all that reads them. Without an answer everything starts without them, and says
//! so ([`unconfirmed`]).
//!
//! **The start itself raises the question** ([`Daemon::clear`]), and has left no trace by then. With its owner at a terminal the answer is a
//! review instead ([`Daemon::ask_instead`]), and their client asks for the same start again once the answer is kept. So nothing foresees
//! what a start will need, and nothing rests on the question.
//!
//! **An answer is to what was shown.** [`EnvReview::seen`] goes back with it, and what is kept of a variable is a hash. So neither a file
//! that changes meanwhile nor one that a reading was too early for makes anything count that nobody saw. The values themselves can be
//! secret: they go to the owner's terminal, and into no log, journal, warning or answer to an agent.

use super::Daemon;
use super::requests::Asked;
use crate::config::load::{Aside, CompiledConfig, EnvStanding};
use crate::git::PROJECT_FILE;
use crate::transport::{hash, replace_private};
use crate::wire::{ClientResponse, EnvChange, EnvReview, EnvVariable, Refusal, refused_as};
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// More of them say nothing more.
const NAMED: usize = 5;
/// The code for an answer to something else than what is there.
const CHANGED_MEANWHILE: &str = "changed_meanwhile";

/// The file, for all projects of this home, by root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    env: BTreeMap<PathBuf, EnvAnswer>,
}

/// To the `[env]` and the folders of a project's `meridian.toml`, for exactly these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EnvAnswer {
    counts: bool,
    variables: Hashes,
    #[serde(default, skip_serializing_if = "Hashes::is_empty")]
    folders: Hashes,
}

/// Each one's, by its name.
type Hashes = BTreeMap<String, String>;

fn hashes(variables: &BTreeMap<String, String>) -> Hashes {
    let each = variables.iter();
    each.map(|(name, value)| (name.clone(), hash(format!("{name}={value}"))))
        .collect()
}

/// What the owner has said, where that is about these.
fn standing_of(answer: Option<&EnvAnswer>, is_about: impl Fn(&EnvAnswer) -> bool) -> EnvStanding {
    match answer.filter(|it| is_about(it)) {
        Some(it) if it.counts => EnvStanding::Counts,
        Some(_) => EnvStanding::Declined,
        None => EnvStanding::Unanswered,
    }
}

/// Why this goes without what its project sets: the owner of the project at this root hasn't answered for it.
pub fn unanswered(root: &Path, message: String) -> io::Error {
    let refusal = Refusal {
        unanswered: Some(root.to_owned()),
        ..Refusal::new("not_confirmed", message)
    };
    io::Error::new(io::ErrorKind::PermissionDenied, refusal)
}

/// What of one part of the file is new or another than the last answer was about, and the names of what is gone.
fn compared(now: &Aside, last: Option<&Hashes>) -> (Vec<EnvVariable>, Vec<String>) {
    let hashes = hashes(&now.values);
    let gone = last.into_iter().flat_map(BTreeMap::keys);
    let gone = gone.filter(|it| !hashes.contains_key(*it));
    let change = |name: &String| match last?.get(name) {
        None => Some(EnvChange::New),
        Some(known) => (*known != hashes[name]).then_some(EnvChange::Changed),
    };
    let each = now.values.iter().map(|(name, value)| EnvVariable {
        change: change(name),
        name: name.clone(),
        value: value.clone(),
    });
    (each.collect(), gone.cloned().collect())
}

fn env_review(
    root: &Path,
    config: &CompiledConfig,
    answer: Option<&EnvAnswer>,
) -> io::Result<EnvReview> {
    let (env, folders) = (&config.project_env, &config.project_folders);
    let standing = standing_of(answer, |it| {
        it.variables == hashes(&env.values) && it.folders == hashes(&folders.values)
    });
    let (variables, mut gone) = compared(env, answer.map(|it| &it.variables));
    let (folders, no_folders) = compared(folders, answer.map(|it| &it.folders));
    gone.extend(no_folders.iter().map(|it| format!("[{it}]")));
    Ok(EnvReview {
        place: root.to_owned(),
        seen: seen(root, config)?,
        standing,
        variables,
        folders,
        gone,
    })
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
/// The folders matter only to an agent that `asks` before it acts.
pub fn unconfirmed(root: Option<&Path>, config: &CompiledConfig, asks: bool) -> Option<String> {
    let root = plain_path(root?);
    let (env, folders) = (&config.project_env, &config.project_folders);
    let mut open = Vec::new();
    if env.is_open() {
        let names = listed(env.values.keys().map(String::as_str));
        open.push(format!("`[env]`: {names}"));
    }
    if asks && folders.is_open() {
        let names: Vec<_> = folders
            .values
            .keys()
            .map(|it| format!("`[{it}]`"))
            .collect();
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

fn seen(root: &Path, config: &CompiledConfig) -> io::Result<String> {
    let env = &config.project_env.values;
    let folders = &config.project_folders.values;
    Ok(hash(serde_json::to_vec(&(root, env, folders))?))
}

fn has_none(config: &CompiledConfig) -> bool {
    config.project_env.values.is_empty() && config.project_folders.values.is_empty()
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
        let record = self.confirmed()?;
        env_review(root, &config, record.env.get(root)).map(Some)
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

    /// Its owner's answer to what they were `shown`.
    pub fn confirm(&self, root: &Path, shown: &str, counts: bool) -> io::Result<()> {
        self.reread(Some(root))?;
        let config = self.unanswered_configuration(Some(root))?;
        if seen(root, &config)? != shown {
            return Err(refused_as(
                CHANGED_MEANWHILE,
                "the files of this project have changed since they were shown, so nothing is confirmed",
            ));
        }
        let mut record = self.confirmed()?;
        let answer = EnvAnswer {
            counts,
            variables: hashes(&config.project_env.values),
            folders: hashes(&config.project_folders.values),
        };
        record.env.insert(root.to_owned(), answer);
        replace_private(&self.confirmed_path(), &serde_json::to_vec(&record)?)
    }

    /// The configuration of this root, with the project's own variables and folders in it if its owner has said yes to just these.
    pub fn with_project_env(
        &self,
        root: Option<&Path>,
        config: Arc<CompiledConfig>,
    ) -> io::Result<Arc<CompiledConfig>> {
        let Some(root) = root.filter(|_| !has_none(&config)) else {
            return Ok(config);
        };
        let record = self.confirmed()?;
        let answer = record.env.get(root);
        // By itself each, as an answer to one holds while the other changes.
        let env = hashes(&config.project_env.values);
        let env = standing_of(answer, |it| it.variables == env);
        let folders = hashes(&config.project_folders.values);
        let folders = standing_of(answer, |it| it.folders == folders);
        if (env, folders) == (EnvStanding::Unanswered, EnvStanding::Unanswered) {
            return Ok(config);
        }
        let mut config = CompiledConfig::clone(&config);
        (config.project_env.standing, config.project_folders.standing) = (env, folders);
        if env == EnvStanding::Counts {
            config.count_project_env();
        }
        if folders == EnvStanding::Counts {
            config.count_project_folders();
        }
        Ok(Arc::new(config))
    }
}
