//! What the owner has said of the variables that a project gives to every agent in it: `[env]` of its `meridian.toml`.
//!
//! **A clone can bring them, and one can have any program run any code**, so they are asked about in every project. They count only while
//! they are what the owner has said yes to, which [`Daemon::configuration`] sees to for all that reads them. Without an answer
//! everything starts without them, and says so ([`open_env`]).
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
use super::settings::Project;
use crate::config::load::{CompiledConfig, EnvStanding};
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

/// To the `[env]` of a project's `meridian.toml`, for exactly these variables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct EnvAnswer {
    counts: bool,
    variables: Hashes,
}

/// Each variable's, by its name.
type Hashes = BTreeMap<String, String>;

fn hashes(variables: &BTreeMap<String, String>) -> Hashes {
    let each = variables.iter();
    each.map(|(name, value)| (name.clone(), hash(format!("{name}={value}"))))
        .collect()
}

/// What the owner has said of these variables.
fn standing_of(answer: Option<&EnvAnswer>, now: &Hashes) -> EnvStanding {
    match answer.filter(|it| it.variables == *now) {
        Some(it) if it.counts => EnvStanding::Counts,
        Some(_) => EnvStanding::Declined,
        None => EnvStanding::Unanswered,
    }
}

/// Why this goes without its variables: the owner of the project at this root hasn't answered for them.
pub fn unanswered(root: &Path, message: String) -> io::Error {
    let refusal = Refusal {
        unanswered: Some(root.to_owned()),
        ..Refusal::new("not_confirmed", message)
    };
    io::Error::new(io::ErrorKind::PermissionDenied, refusal)
}

fn env_review(
    place: &Path,
    seen: String,
    variables: BTreeMap<String, String>,
    answer: Option<&EnvAnswer>,
) -> EnvReview {
    let hashes = hashes(&variables);
    let standing = standing_of(answer, &hashes);
    let last = answer.map(|it| &it.variables);
    let gone = last.into_iter().flat_map(BTreeMap::keys);
    let gone = gone.filter(|it| !variables.contains_key(*it));
    let gone = gone.cloned().collect();
    let change = |name: &String| match last?.get(name) {
        None => Some(EnvChange::New),
        Some(known) => (*known != hashes[name]).then_some(EnvChange::Changed),
    };
    let variables = variables.into_iter().map(|(name, value)| EnvVariable {
        change: change(&name),
        name,
        value,
    });
    EnvReview {
        place: place.to_owned(),
        seen,
        standing,
        variables: variables.collect(),
        gone,
    }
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

/// The variables of this project that wait for its owner to look at them, by name, and how they do that. For everyone, so without
/// the values.
pub fn open_env(project: &Project) -> Option<String> {
    let root = plain_path(project.root.as_ref()?);
    let env = &project.config.project_env;
    env.is_open().then(|| {
        format!(
            "these variables in `[env]` of {} don't count until the user has looked at them: {}. `meridian-next config confirm` in {} \
             shows them at a terminal, and asks",
            root.join(PROJECT_FILE).display(),
            listed(env.variables.keys().map(String::as_str)),
            root.display()
        )
    })
}

fn seen(root: &Path, variables: &BTreeMap<String, String>) -> io::Result<String> {
    Ok(hash(serde_json::to_vec(&(root, variables))?))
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

    /// Of the project at this root, with its file as it was last taken in. `None` where it sets no variables. For its owner alone, or its
    /// names for anyone.
    pub fn review(&self, root: &Path) -> io::Result<Option<EnvReview>> {
        let config = self.unanswered_configuration(Some(root))?;
        let variables = config.project_env.variables.clone();
        if variables.is_empty() {
            return Ok(None);
        }
        let seen = seen(root, &variables)?;
        let record = self.confirmed()?;
        Ok(Some(env_review(
            root,
            seen,
            variables,
            record.env.get(root),
        )))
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
        let variables = &config.project_env.variables;
        if seen(root, variables)? != shown {
            return Err(refused_as(
                CHANGED_MEANWHILE,
                "the files of this project have changed since they were shown, so nothing is confirmed",
            ));
        }
        let mut record = self.confirmed()?;
        let variables = hashes(variables);
        let answer = EnvAnswer { counts, variables };
        record.env.insert(root.to_owned(), answer);
        replace_private(&self.confirmed_path(), &serde_json::to_vec(&record)?)
    }

    /// The configuration of this root, with the project's own variables in it if its owner has said yes to just these.
    pub fn with_project_env(
        &self,
        root: Option<&Path>,
        config: Arc<CompiledConfig>,
    ) -> io::Result<Arc<CompiledConfig>> {
        let variables = &config.project_env.variables;
        let Some(root) = root.filter(|_| !variables.is_empty()) else {
            return Ok(config);
        };
        let standing = standing_of(self.confirmed()?.env.get(root), &hashes(variables));
        if standing == EnvStanding::Unanswered {
            return Ok(config);
        }
        let mut config = CompiledConfig::clone(&config);
        match standing {
            EnvStanding::Counts => config.count_project_env(),
            other => config.project_env.standing = other,
        }
        Ok(Arc::new(config))
    }
}
