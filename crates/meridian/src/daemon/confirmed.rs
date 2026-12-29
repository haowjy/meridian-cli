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
//! **An answer is to what was shown.** [`ProjectReview::seen`] goes back with it, and what is kept is a hash of each variable. So
//! neither a file that changes meanwhile nor one that a reading was too early for makes anything count that nobody saw. The values
//! themselves can be secret: they go to the owner's terminal, and into no log, journal, warning or answer to an agent.
//!
//! **Whatever else a launch takes from a place that an agent can write belongs here too, or has a reason not to**: they are listed in
//! `.context/launch-inputs.md`, and the settings of `meridian.toml` in `JUDGED` in `tests/config.rs`.

use super::Daemon;
use super::requests::Asked;
use super::settings::Project;
use crate::config::load::{CompiledConfig, EnvStanding, resolve_project_root};
use crate::git::PROJECT_FILE;
use crate::limits::{Caller, Claim, Limits, refused};
use crate::mars_settings::{MarsSettings, Reading, SettingChange, root_for};
use crate::transport::{hash, replace_private};
use crate::wire::{
    ChatStartRequest, ClientRequest, EnvChange, EnvReview, EnvVariable, ForkOf, ProjectReview,
    SpawnFrom, SpawnRequest, refused_as,
};
use meridian_engine::adapter::RootMode;
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// More of them say nothing more.
const NAMED: usize = 5;
/// The code for an answer to something else than what is there.
const CHANGED_MEANWHILE: &str = "changed_meanwhile";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Confirmed {
    /// `None` where it had none, or one that isn't its owner's word.
    id: Option<String>,
    /// `None` where whatever is there isn't its owner's word.
    mars: Option<MarsSettings>,
}

/// By root, or by the directory where that is in no project.
type All = BTreeMap<PathBuf, Confirmed>;

/// The file, for all projects of this home.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    /// Only where a limited agent could write.
    #[serde(default)]
    projects: All,
    /// By root, whoever has worked there.
    #[serde(default)]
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

/// What of a project is otherwise than its owner knows it.
#[derive(Default)]
struct Changes {
    id: Option<SettingChange>,
    mars: Vec<SettingChange>,
    /// The project's entry once all of that is confirmed.
    now: Option<Confirmed>,
}

impl Changes {
    fn all(self) -> Vec<SettingChange> {
        self.id.into_iter().chain(self.mars).collect()
    }
}

/// The nearest at or above a place, with where that is. `None` where no limited agent could write yet. One that works above it can
/// have written all that is there. The owner's home is above everything of theirs, and no limited agent may write there.
fn known<'a>(all: &'a All, place: &Path) -> Option<(&'a Path, &'a Confirmed)> {
    let home = std::env::home_dir();
    let places = place.ancestors();
    places
        .filter(|it| *it == place || home.as_deref() != Some(it))
        .find_map(|it| all.get_key_value(it))
        .map(|(root, confirmed)| (root.as_path(), confirmed))
}

/// The ID that the owner knows a root by. The outer `None` where no limited agent could write yet.
fn known_id<'a>(all: &'a All, root: &Path) -> Option<Option<&'a str>> {
    let (at, confirmed) = known(all, root)?;
    // What is below it was made a project since.
    Some(confirmed.id.as_deref().filter(|_| at == root))
}

/// What of these is only the word of whoever wrote it.
fn unconfirmed_of(now: &MarsSettings, confirmed: &Confirmed) -> Vec<SettingChange> {
    match (&confirmed.mars, now.manifest()) {
        (Some(known), _) => now.changes_since(known),
        (None, None) => Vec::new(),
        (None, Some(file)) => vec![SettingChange::of(format!(
            "{} (a sandboxed session of the released Meridian may have written any of it)",
            plain_path(&file).display()
        ))],
    }
}

fn listed<'a>(names: impl ExactSizeIterator<Item = &'a String>) -> String {
    let more = names.len().saturating_sub(NAMED);
    let named: Vec<_> = names.take(NAMED).map(String::as_str).collect();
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
            listed(env.variables.keys()),
            root.display()
        )
    })
}

impl Daemon {
    fn confirmed_path(&self) -> PathBuf {
        self.home.root.join("state/confirmed.json")
    }

    /// One that can't be read is as good as none: each root is known by its next start, and each `[env]` is asked about again.
    fn confirmed(&self) -> io::Result<Record> {
        match std::fs::read(self.confirmed_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Record::default()),
            text => Ok(serde_json::from_slice(&text?).unwrap_or_default()),
        }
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
        let all = self.confirmed()?.projects;
        Ok(known_id(&all, root).is_none_or(|it| it == Some(id)))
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
        let known_before = &record.projects;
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
            let confirmed = Confirmed {
                id: id.filter(|_| is_owners).map(str::to_owned),
                // Where it can't be read, no agent starts by a profile before that is put right.
                mars: is_owners.then(|| MarsSettings::read(&place).unwrap_or_default()),
            };
            record.projects.insert(place, confirmed);
        }
        self.write_confirmed(&record)
    }

    fn changes_at(&self, all: &All, project: &Project, place: &Path) -> io::Result<Changes> {
        let Some((_, confirmed)) = known(all, place) else {
            return Ok(Changes::default());
        };
        let id = project.shared_id();
        let known_id = known_id(all, place).flatten();
        let mars = MarsSettings::read(place)?;
        Ok(Changes {
            id: (known_id != id).then(|| SettingChange {
                name: "`[project] id` in meridian.toml".to_owned(),
                before: known_id.map(str::to_owned),
                now: id.map(str::to_owned),
            }),
            mars: unconfirmed_of(&mars, confirmed),
            now: Some(Confirmed {
                id: id.map(str::to_owned),
                mars: Some(mars),
            }),
        })
    }

    /// What of these files has no answer yet, by name.
    pub fn unconfirmed(&self, project: &Project, directory: &Path) -> io::Result<Vec<String>> {
        let place = project.root.as_deref().unwrap_or(directory);
        let changes = self.changes_at(&self.confirmed()?.projects, project, place)?;
        let mut names: Vec<_> = changes.all().into_iter().map(|it| it.name).collect();
        let env = &project.config.project_env;
        if env.is_open() {
            names.push(format!(
                "`[env]` in meridian.toml ({})",
                listed(env.variables.keys())
            ));
        }
        Ok(names)
    }

    fn look_over(
        &self,
        project: &Project,
        directory: &Path,
    ) -> io::Result<(ProjectReview, Changes)> {
        let place = project.root.as_deref().unwrap_or(directory);
        let record = self.confirmed()?;
        let changes = self.changes_at(&record.projects, project, place)?;
        let env = &project.config.project_env;
        let last = record.env.get(place).map(|it| &it.variables);
        let hashes = hashes(&env.variables);
        let seen = serde_json::to_vec(&(place, &changes.now, &hashes))?;
        let change = |name: &String| match last?.get(name) {
            None => Some(EnvChange::New),
            Some(known) => (*known != hashes[name]).then_some(EnvChange::Changed),
        };
        let variables = env.variables.iter().map(|(name, value)| EnvVariable {
            name: name.clone(),
            value: value.clone(),
            change: change(name),
        });
        let gone = last.into_iter().flat_map(BTreeMap::keys);
        let gone = gone.filter(|it| !env.variables.contains_key(*it));
        let review = ProjectReview {
            project_root: place.to_owned(),
            seen: hash(seen),
            changed: Vec::new(),
            env: (!env.variables.is_empty()).then(|| EnvReview {
                standing: env.standing,
                variables: variables.collect(),
                gone: gone.cloned().collect(),
            }),
        };
        Ok((review, changes))
    }

    /// For its owner alone.
    pub fn review(&self, project: &Project, directory: &Path) -> io::Result<ProjectReview> {
        let (review, changes) = self.look_over(project, directory)?;
        Ok(ProjectReview {
            changed: changes.all(),
            ..review
        })
    }

    /// Its owner's answer to what they were `seen`. `changed` when all of that is right, and `env` when they were asked about that.
    pub fn confirm(
        &self,
        project: &Project,
        directory: &Path,
        seen: &str,
        changed: bool,
        env: Option<bool>,
    ) -> io::Result<()> {
        let (review, changes) = self.look_over(project, directory)?;
        if review.seen != seen {
            return Err(refused_as(
                CHANGED_MEANWHILE,
                "the files of this project have changed since they were shown, so nothing is confirmed",
            ));
        }
        let mut record = self.confirmed()?;
        let place = review.project_root;
        if let Some(now) = changes.now.filter(|_| changed) {
            record.projects.insert(place.clone(), now);
        }
        if let Some(counts) = env {
            let variables = hashes(&project.config.project_env.variables);
            record.env.insert(place, EnvAnswer { counts, variables });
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
        let record = self.confirmed()?;
        let answer = record.env.get(root);
        let Some(answer) = answer.filter(|it| it.variables == hashes(variables)) else {
            return Ok(config);
        };
        let mut config = CompiledConfig::clone(&config);
        match answer.counts {
            true => config.count_project_env(),
            false => config.project_env.standing = EnvStanding::Declined,
        }
        Ok(Arc::new(config))
    }

    /// What the owner has to be asked before this starts something, if they are there to be asked. **Nothing rests on it**: what isn't
    /// confirmed doesn't count, or is refused, also where this finds nothing. What can't be looked at, the start itself says.
    pub fn review_before(&self, asked: &Asked, request: &ClientRequest) -> Option<ProjectReview> {
        let caller = &asked.caller;
        if !asked.asks_person || !caller.is_owner() || caller.machine.is_some() {
            return None;
        }
        let (project, directory, asks_mars) = self.starts_in(asked, request)?;
        let (review, changes) = self.look_over(&project, &directory).ok()?;
        // Its files there are that machine's to ask about.
        let is_here = asked.runs_on.is_none();
        let is_open = project.config.project_env.is_open();
        let is_due = match is_here {
            true => is_open || asks_mars && !changes.mars.is_empty(),
            false => changes.id.is_some(),
        };
        is_due.then(|| ProjectReview {
            changed: changes.all(),
            env: review.env.filter(|_| is_open),
            ..review
        })
    }

    /// The project of what this would start, the directory that counts outside of any, and whether Mars is asked about its agent.
    fn starts_in(
        &self,
        asked: &Asked,
        request: &ClientRequest,
    ) -> Option<(Project, PathBuf, bool)> {
        let new =
            |caller_dir: &Option<PathBuf>, named: &Option<PathBuf>, agent: &Option<String>| {
                let placed = self.placed(asked, caller_dir.clone(), named.clone());
                let (project, place) = placed.ok()?;
                Some((project, place.look().ok()?, agent.is_some()))
            };
        let (handle, model) = match request {
            ClientRequest::Spawn(SpawnRequest { from, .. }) => match from {
                SpawnFrom::New(it) => return new(&it.caller_dir, &it.task_dir, &it.agent),
                SpawnFrom::Continued(it) => (&it.handle, it.model.as_ref()),
                SpawnFrom::Fork(ForkOf::Thread(parent)) => {
                    let thread = self.thread(parent).ok()?;
                    let project = self.project_of(&thread).ok()?;
                    let directory = thread.borrow().state.process.recipe()?.places.cwd.clone();
                    return Some((project, directory, false));
                }
                SpawnFrom::Fork(ForkOf::Caller) => return None,
            },
            ClientRequest::ChatStart(it @ ChatStartRequest { resume, .. }) => match resume {
                None => return new(&it.caller_dir, &it.task_dir, &it.agent),
                Some(handle) => (handle, it.model.as_ref()),
            },
            ClientRequest::Message { handle, .. } => (handle, None),
            _ => return None,
        };
        let thread = self.thread(handle).ok()?;
        let project = self.project_of(&thread).ok()?;
        let state = &thread.borrow().state;
        // One that runs is only told something.
        state.process.ended.as_ref()?;
        let recipe = state.process.recipe()?;
        let is_anew = state.rebuild_recipe_on_next_start || model.is_some();
        let asks_mars = recipe.agent.is_some() && is_anew;
        Some((project, recipe.places.cwd.clone(), asks_mars))
    }

    /// What Mars goes by when it is asked at this place, if that is what the owner has confirmed. `None` where nobody has to.
    pub fn confirmed_for_mars(&self, place: &Path) -> io::Result<Option<Reading>> {
        let all = self.confirmed()?.projects;
        let Some((root, confirmed)) = known(&all, place) else {
            return Ok(None);
        };
        let from = match confirmed.mars.as_ref().and_then(MarsSettings::root) {
            Some(above) if root.starts_with(above) => above,
            _ => root,
        };
        let reading = MarsSettings::read_to_compare(place, from)?;
        match &unconfirmed_of(&reading.settings, confirmed)[..] {
            [] => Ok(Some(reading)),
            changes => Err(refused_as(
                "not_confirmed",
                format!(
                    "no agent starts by its profile in {place}: a sandboxed agent has worked there, and this can say what agents are \
                     held to and may be its doing: {}. `meridian-next config confirm` in {place} shows it to its user at a terminal, \
                     and asks",
                    listed(changes.iter().map(|it| &it.name)),
                    place = plain_path(place).display(),
                ),
            )),
        }
    }

    /// Before its ID is sent to another machine. The owner is only told of a change.
    pub fn check_project(&self, project: &Project, caller: &Caller) -> io::Result<Option<String>> {
        let (Some(root), Some(id)) = (&project.root, project.shared_id()) else {
            return Ok(None);
        };
        let all = self.confirmed()?.projects;
        let what = match known_id(&all, root) {
            None => return Ok(None),
            Some(Some(known)) if known == id => return Ok(None),
            Some(Some(_)) => "has changed",
            Some(None) => "isn't one that the user has confirmed",
        };
        let root = plain_path(root);
        let why = format!(
            "the `project.id` in {} {what}: it is `{id}` now",
            root.join("meridian.toml").display()
        );
        let how = format!(
            "`meridian-next config confirm` in {} confirms it",
            root.display()
        );
        match caller.is_limited() {
            true => Err(refused(format!(
                "{why}. An agent may have written that, so nothing that is held to a sandbox starts from here on another machine by \
                 it. Your user has to look at it: {how}"
            ))),
            false => Ok(Some(format!("{why}. If that is right, {how}"))),
        }
    }
}
