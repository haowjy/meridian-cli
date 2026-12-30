//! What the owner has said of each project here that somebody else could have written: which project it is, what Mars goes by when it
//! starts an agent there, and the variables that it gives to every agent.
//!
//! **A sandboxed agent can write `meridian.toml` and `mars.toml`.** The `project.id` in the first says what its grants mean on another
//! machine: with the ID of another project there, it would be given that one's directory. The second says what each agent is held to,
//! and Mars reads it at every launch. So what a project has when a limited agent that may write there is first started is kept, also
//! that it has nothing. Anything else counts once the owner has confirmed it. Until then no agent starts by a profile,
//! whoever asks, since nothing says any longer what its limits are, and for a limited one the root is no project on another machine.
//!
//! **Where no such agent has been, nothing of these two is kept, compared or refused.** One without a sandbox does all that its user
//! can, so it could write this record too. One that only reads writes nothing, and nor does what it starts.
//!
//! **`[env]` of `meridian.toml` is asked about in every project**, since a clone can bring it, and it can have any program run any
//! code. It counts only while it is what the owner has said yes to, which [`Daemon::configuration`] sees to for all that reads it.
//! Without an answer everything starts without it, and says so ([`open_env`]).
//!
//! **The start itself raises the question**, where it would refuse or go without: [`Daemon::confirmed_for_mars`],
//! [`Daemon::check_project`] and [`Daemon::clear`]. None of them has left a trace by then. With its owner at a terminal the answer is a
//! review of that one part of that one place instead ([`Daemon::ask_instead`]), and their client asks for the same start again once
//! the answer is kept. So nothing foresees what a start will need, and nothing rests on the question.
//!
//! **An answer is to one part of one place, and to what was shown.** [`PartReview::seen`] goes back with it, and what is kept of a
//! variable is a hash. So neither a file that changes meanwhile nor one that a reading was too early for makes anything count that
//! nobody saw. The values themselves can be secret: they go to the owner's terminal, and into no log, journal, warning or answer to an
//! agent.
//!
//! **An answer about `mars.toml` is one for all directories that Mars reads the same for** ([`mars_place`]). So the refusal, its question
//! and `config confirm` in any of them mean the same place.
//!
//! **Whatever else a launch takes from a place that an agent can write belongs here too, or has a reason not to**: they are listed in
//! `.context/launch-inputs.md`, and the settings of `meridian.toml` in `JUDGED` in `tests/config.rs`.

use super::Daemon;
use super::requests::Asked;
use super::settings::Project;
use crate::config::load::{CompiledConfig, EnvStanding, place_in_project, resolve_project_root};
use crate::git::PROJECT_FILE;
use crate::limits::{Claim, Limits, refused};
use crate::mars_settings::{MarsSettings, Reading, SettingChange, root_for};
use crate::transport::{error, hash, replace_private};
use crate::wire::{
    ClientResponse, EnvChange, EnvReview, EnvVariable, Part, PartReview, ProjectReview, Refusal,
    Says, refused_as,
};
use meridian_engine::adapter::RootMode;
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// More of them say nothing more.
const NAMED: usize = 5;
/// The code for an answer to something else than what is there.
const CHANGED_MEANWHILE: &str = "changed_meanwhile";

/// By root, or by the directory where that is in no project.
type By<T> = BTreeMap<PathBuf, T>;

/// The file, for all projects of this home. Each part is by itself, as its answers are. **No field has a default**: a file of another
/// form would pass for an empty one, and the next answer would write that down.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    /// Only where a limited agent could write, as the next. `None` where it had none, or one that isn't its owner's word.
    ids: By<Option<String>>,
    /// `None` where whatever is there isn't its owner's word.
    mars: By<Option<MarsSettings>>,
    /// By root, whoever has worked there.
    env: By<EnvAnswer>,
}

/// What the file had for each place before `[env]` was asked about.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Before {
    // Without this one that is missing would be `None` too.
    #[serde(deserialize_with = "Option::deserialize")]
    id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    mars: Option<MarsSettings>,
}

impl Record {
    /// `None` for a form that this build doesn't know.
    fn read(found: Value) -> Option<Self> {
        if let Ok(record) = Self::deserialize(&found) {
            return Some(record);
        }
        let mut record = Self::default();
        for (place, Before { id, mars }) in By::<Before>::deserialize(found).ok()? {
            record.ids.insert(place.clone(), id);
            record.mars.insert(place, mars);
        }
        Some(record)
    }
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

/// What the files of a place say now.
#[derive(Serialize)]
enum Now {
    Id(Option<String>),
    Mars(MarsSettings),
    Env(BTreeMap<String, String>),
}

impl Now {
    fn seen(&self, place: &Path) -> io::Result<String> {
        Ok(hash(serde_json::to_vec(&(place, self))?))
    }
}

/// The nearest at or above a place, with where that is. `None` where no limited agent could write yet. One that works above it can
/// have written all that is there. The owner's home is above everything of theirs, and no limited agent may write there.
fn known<'a, T>(all: &'a By<T>, place: &Path) -> Option<(&'a Path, &'a T)> {
    let home = std::env::home_dir();
    let places = place.ancestors();
    places
        .filter(|it| *it == place || home.as_deref() != Some(it))
        .find_map(|it| all.get_key_value(it))
        .map(|(root, known)| (root.as_path(), known))
}

/// Where Mars is asked about an agent whose start belongs to no project, by the directory it works in. For a linked worktree that is the
/// main checkout, as for a project's own agents. A real path, as the record has them: by a link's an answer wouldn't be found.
pub fn mars_directory(directory: &Path) -> PathBuf {
    let real = directory.canonicalize();
    let directory = real.unwrap_or_else(|_| directory.to_owned());
    match place_in_project(&directory) {
        Some((root, below)) if root.join(&below) != directory => root,
        _ => directory,
    }
}

/// The place that stands for this directory, with what its owner knows there: the deeper one of where Mars finds its `mars.toml` and of
/// the nearest that is known. From there on Mars reads the same, and the same is known. `None` as in [`known`].
fn mars_place<'a>(
    all: &'a By<Option<MarsSettings>>,
    directory: &'a Path,
) -> Option<(&'a Path, Option<&'a MarsSettings>)> {
    let (at, known) = known(all, directory)?;
    let found = root_for(directory).filter(|it| it.starts_with(at));
    Some((found.unwrap_or(at), known.as_ref()))
}

/// What the owner has said of these variables.
fn standing_of(answer: Option<&EnvAnswer>, now: &Hashes) -> EnvStanding {
    match answer.filter(|it| it.variables == *now) {
        Some(it) if it.counts => EnvStanding::Counts,
        Some(_) => EnvStanding::Declined,
        None => EnvStanding::Unanswered,
    }
}

/// The ID that the owner knows a root by. The outer `None` where no limited agent could write yet.
fn known_id<'a>(all: &'a By<Option<String>>, root: &Path) -> Option<Option<&'a str>> {
    let (at, id) = known(all, root)?;
    // What is below it was made a project since.
    Some(id.as_deref().filter(|_| at == root))
}

/// Why this doesn't start, or goes without: its owner hasn't answered for this part of that place.
pub fn unanswered(place: &Path, part: Part, message: String) -> io::Error {
    let refusal = Refusal {
        unanswered: Some((place.to_owned(), part)),
        ..Refusal::new("not_confirmed", message)
    };
    io::Error::new(io::ErrorKind::PermissionDenied, refusal)
}

fn env_review(variables: BTreeMap<String, String>, answer: Option<&EnvAnswer>) -> EnvReview {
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

impl Daemon {
    fn confirmed_path(&self) -> PathBuf {
        self.home.root.join("state/confirmed.json")
    }

    /// One that is damaged is as good as none: each root is known by its next start, and each `[env]` is asked about again. One that a
    /// newer build wrote is not, as what it knows would be lost.
    fn confirmed(&self) -> io::Result<Record> {
        let path = self.confirmed_path();
        let text = match std::fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Record::default()),
            text => text?,
        };
        let Ok(found) = serde_json::from_slice(&text) else {
            return Ok(Record::default());
        };
        Record::read(found).ok_or_else(|| {
            error(
                io::ErrorKind::InvalidData,
                format!(
                    "{} has what the user has confirmed of each project, in a form that this build doesn't know. Run the build that wrote \
                     it. Without that file, what is in each project now would count as confirmed",
                    plain_path(&path).display()
                ),
            )
        })
    }

    fn write_confirmed(&self, record: &Record) -> io::Result<()> {
        replace_private(&self.confirmed_path(), &serde_json::to_vec(record)?)
    }

    /// Where any agent was started, limited or not, and where Mars finds what they are.
    pub fn agents_roots(&self) -> io::Result<BTreeSet<PathBuf>> {
        let roots = self.index.roots()?.into_iter();
        let roots = roots.flat_map(|root| [root_for(&root).map(Path::to_owned), Some(root)]);
        Ok(roots.flatten().collect())
    }

    /// Of a root on this machine that another one means. **One where no limited agent could write yet may be any**: the ID there is
    /// its owner's.
    pub fn may_be(&self, root: &Path, id: &str) -> io::Result<bool> {
        let ids = self.confirmed()?.ids;
        Ok(known_id(&ids, root).is_none_or(|it| it == Some(id)))
    }

    /// Before a request does anything. A session that the released Meridian holds to a sandbox isn't known here until it asks for
    /// something, and may have written all that is there by then. What was started here is known since its own start.
    pub fn remember_session(&self, claim: &Claim) -> io::Result<()> {
        match claim {
            Claim::Python(session) | Claim::PythonWithin { session, .. } => {
                self.remember(&session.limits, false)
            }
            Claim::Owner | Claim::Token(_) | Claim::Elsewhere(_) => Ok(()),
        }
    }

    /// Before an agent works with these limits.
    pub fn remember_projects(&self, limits: &Limits) -> io::Result<()> {
        self.remember(limits, true)
    }

    /// What is known already stays. `is_owners` says whether all that is there is the owner's word.
    ///
    /// The projects further in where agents were started are kept one by one, or each would be a new one later on.
    fn remember(&self, limits: &Limits, is_owners: bool) -> io::Result<()> {
        let grants = limits.held_to().into_iter().flat_map(|it| it.iter());
        let writable = grants.filter(|(_, mode)| *mode == RootMode::Rw);
        let writable: Vec<_> = writable.map(|(path, _)| path).collect();
        if writable.is_empty() {
            return Ok(());
        }
        let mut record = self.confirmed()?;
        let known_before = &record.mars;
        let mut places: BTreeSet<_> = writable
            .iter()
            .map(|path| resolve_project_root(path).unwrap_or_else(|| path.to_path_buf()))
            .collect();
        places.retain(|it| known(known_before, it).is_none());
        if places.is_empty() {
            return Ok(());
        }
        let further_in = self.agents_roots()?.into_iter().filter(|it| {
            it.is_dir()
                && writable.iter().any(|path| it.starts_with(path))
                && known(known_before, it).is_none()
        });
        places.extend(further_in);
        for place in places {
            // With settings that can't be read, nothing says that it has one.
            let project = self.project_at(&place).ok();
            let id = project.as_ref().and_then(Project::shared_id);
            let id = id.filter(|_| is_owners).map(str::to_owned);
            // Where it can't be read, no agent starts by a profile before that is put right.
            let mars = is_owners.then(|| MarsSettings::read(&place).unwrap_or_default());
            record.ids.insert(place.clone(), id);
            record.mars.insert(place, mars);
        }
        self.write_confirmed(&record)
    }

    /// With the files as they were last taken in, except Mars's.
    fn now(&self, place: &Path, part: Part) -> io::Result<Now> {
        Ok(match part {
            Part::Mars => Now::Mars(MarsSettings::read(place)?),
            Part::Id => {
                let config = self.unanswered_configuration(Some(place))?;
                let identity = config.project_identity.as_ref();
                Now::Id(identity.filter(|it| it.shared).map(|it| it.id.clone()))
            }
            Part::Env => {
                let config = self.unanswered_configuration(Some(place))?;
                Now::Env(config.project_env.variables.clone())
            }
        })
    }

    /// `None` where there is nothing to ask.
    fn review_part(
        &self,
        record: &Record,
        directory: &Path,
        part: Part,
    ) -> io::Result<Option<PartReview>> {
        let (place, known_mars) = match part {
            Part::Id | Part::Env => (directory, None),
            Part::Mars => match mars_place(&record.mars, directory) {
                Some(found) => found,
                // What is wrong with its files is of no concern there.
                None => return Ok(None),
            },
        };
        let now = self.now(place, part)?;
        let seen = now.seen(place)?;
        let says = match now {
            Now::Id(id) => known_id(&record.ids, place)
                .filter(|known| *known != id.as_deref())
                .map(|known| {
                    Says::Id(SettingChange {
                        name: format!("`[project] id` in {PROJECT_FILE}"),
                        before: known.map(str::to_owned),
                        now: id,
                    })
                }),
            Now::Mars(mars) => {
                let changes = mars.changes_since(known_mars);
                (!changes.is_empty()).then_some(Says::Mars(changes))
            }
            Now::Env(variables) if variables.is_empty() => None,
            Now::Env(variables) => Some(Says::Env(env_review(variables, record.env.get(place)))),
        };
        Ok(says.map(|says| PartReview {
            place: place.to_owned(),
            seen,
            says,
        }))
    }

    /// What a start in this directory could be asked about: `mars.toml` as Mars finds it from there, and the ID and `[env]` of its project.
    /// Also what has an answer to take back. For its owner alone, or its names for anyone.
    pub fn review(&self, project: &Project, directory: &Path) -> io::Result<ProjectReview> {
        let record = self.confirmed()?;
        let mut parts = vec![self.review_part(&record, &mars_directory(directory), Part::Mars)?];
        if let Some(root) = &project.root {
            for part in [Part::Id, Part::Env] {
                parts.push(self.review_part(&record, root, part)?);
            }
        }
        Ok(ProjectReview {
            parts: parts.into_iter().flatten().collect(),
        })
    }

    /// Where this says what its owner hasn't answered for and they are there, the question.
    pub fn ask_instead(&self, asked: &Asked, why: io::Error) -> io::Result<ClientResponse> {
        let refusal = why.get_ref().and_then(|it| it.downcast_ref::<Refusal>());
        let unanswered = refusal.and_then(|it| it.unanswered.as_ref());
        let Some((place, part)) = unanswered.filter(|_| asked.has_person()) else {
            return Err(why);
        };
        match self.review_part(&self.confirmed()?, place, *part)? {
            Some(review) => Ok(ClientResponse::Unconfirmed(review)),
            // It was put right just now.
            None => Err(why),
        }
    }

    /// Its owner's answer to what they were `seen` of one part.
    pub fn confirm(&self, place: &Path, part: Part, seen: &str, counts: bool) -> io::Result<()> {
        if part != Part::Mars {
            self.reread(Some(place))?;
        }
        let now = self.now(place, part)?;
        if now.seen(place)? != seen {
            return Err(refused_as(
                CHANGED_MEANWHILE,
                "the files of this project have changed since they were shown, so nothing is confirmed",
            ));
        }
        let mut record = self.confirmed()?;
        let place = place.to_owned();
        match now {
            Now::Env(variables) => {
                let variables = hashes(&variables);
                record.env.insert(place, EnvAnswer { counts, variables });
            }
            _ if !counts => return Ok(()),
            Now::Id(id) => drop(record.ids.insert(place, id)),
            Now::Mars(mars) => {
                let before = known(&record.mars, &place).map(|(_, it)| it.as_ref());
                let before = before.map(|it| it.map(|it| it.root().map(Path::to_owned)));
                // Who has gone by the same file, and finds the same one now, would be asked the same.
                for (other, known) in &mut record.mars {
                    let root = known.as_ref().map(|it| it.root().map(Path::to_owned));
                    if before == Some(root) && root_for(other) == mars.root() {
                        *known = Some(mars.clone());
                    }
                }
                record.mars.insert(place, Some(mars));
            }
        }
        self.write_confirmed(&record)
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

    /// What Mars goes by when it is asked at this place, if that is what the owner has confirmed. `None` where nobody has to.
    pub fn confirmed_for_mars(&self, directory: &Path) -> io::Result<Option<Reading>> {
        let all = self.confirmed()?.mars;
        let Some((root, confirmed)) = known(&all, directory) else {
            return Ok(None);
        };
        let from = match confirmed.as_ref().and_then(MarsSettings::root) {
            Some(above) if root.starts_with(above) => above,
            _ => root,
        };
        let reading = MarsSettings::read_to_compare(directory, from)?;
        let changes = reading.settings.changes_since(confirmed.as_ref());
        if changes.is_empty() {
            return Ok(Some(reading));
        }
        let place = mars_place(&all, directory).map_or(directory, |(place, _)| place);
        let shown = plain_path(place);
        let shown = shown.display();
        let why = format!(
            "no agent starts by its profile in {shown}: a sandboxed agent has worked there, and this can say what agents are held to and \
             may be its doing: {}. `meridian-next config confirm` in {shown} shows it to its user at a terminal, and asks",
            listed(changes.names().into_iter())
        );
        Err(unanswered(place, Part::Mars, why))
    }

    /// Before its ID is sent to another machine. The owner is asked about a change, or only told of it where they can't be.
    pub fn check_project(&self, project: &Project, asked: &Asked) -> io::Result<Option<String>> {
        let (Some(root), Some(id)) = (&project.root, project.shared_id()) else {
            return Ok(None);
        };
        let ids = self.confirmed()?.ids;
        let what = match known_id(&ids, root) {
            None => return Ok(None),
            Some(Some(known)) if known == id => return Ok(None),
            Some(Some(_)) => "has changed",
            Some(None) => "isn't one that the user has confirmed",
        };
        let shown = plain_path(root);
        let why = format!(
            "the `project.id` in {} {what}: it is `{id}` now",
            shown.join(PROJECT_FILE).display()
        );
        let how = format!(
            "`meridian-next config confirm` in {} confirms it",
            shown.display()
        );
        if asked.has_person() {
            return Err(unanswered(root, Part::Id, why));
        }
        match asked.caller.is_limited() {
            true => Err(refused(format!(
                "{why}. An agent may have written that, so nothing that is held to a sandbox starts from here on another machine by \
                 it. Your user has to look at it: {how}"
            ))),
            false => Ok(Some(format!("{why}. If that is right, {how}"))),
        }
    }
}
