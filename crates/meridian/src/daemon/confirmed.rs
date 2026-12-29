//! What the owner has said of each project here that an agent could have written: which project it is, and what Mars goes by when it
//! starts an agent there.
//!
//! **A sandboxed agent can write `meridian.toml` and `mars.toml`.** The `project.id` in the first says what its grants mean on another
//! machine: with the ID of another project there, it would be given that one's directory. The second says what each agent is held to,
//! and Mars reads it at every launch. So what a project has when a limited agent that may write there is first started is kept, also
//! that it has nothing. Anything else counts once the owner has run `config reload` there. Until then no agent starts by a profile,
//! whoever asks, since nothing says any longer what its limits are, and for a limited one the root is no project on another machine.
//!
//! **Where no such agent has been, nothing is kept, compared or refused.** One without a sandbox does all that its user can, so it
//! could write this record too. One that only reads writes nothing, and nor does what it starts.
//!
//! **Whatever else a launch takes from a place that an agent can write belongs here too, or has a reason not to**: they are listed in
//! `.context/launch-inputs.md`, and the settings of `meridian.toml` in `JUDGED` in `tests/config.rs`.

use super::Daemon;
use super::settings::Project;
use crate::config::load::resolve_project_root;
use crate::limits::{Caller, Claim, Limits, refused};
use crate::mars_settings::{MarsSettings, Reading, root_for};
use crate::transport::replace_private;
use crate::wire::refused_as;
use meridian_engine::adapter::RootMode;
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

/// More of them say nothing more.
const NAMED: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Confirmed {
    /// `None` where it had none, or one that isn't its owner's word.
    id: Option<String>,
    /// `None` where whatever is there isn't its owner's word.
    mars: Option<MarsSettings>,
}

/// By root, or by the directory where that is in no project.
type All = BTreeMap<PathBuf, Confirmed>;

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
fn unconfirmed_of(now: &MarsSettings, confirmed: &Confirmed) -> Vec<String> {
    match (&confirmed.mars, now.manifest()) {
        (Some(known), _) => now.changes_since(known),
        (None, None) => Vec::new(),
        (None, Some(file)) => vec![format!(
            "{} (a sandboxed session of the released Meridian may have written any of it)",
            plain_path(&file).display()
        )],
    }
}

fn listed(changes: &[String]) -> String {
    let named = changes[..changes.len().min(NAMED)].join(", ");
    match changes.len().saturating_sub(NAMED) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}

impl Daemon {
    fn confirmed_path(&self) -> PathBuf {
        self.home.root.join("state/confirmed.json")
    }

    /// One that can't be read is as good as none: each root is known by its next start.
    fn confirmed(&self) -> io::Result<All> {
        match std::fs::read(self.confirmed_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(All::default()),
            text => Ok(serde_json::from_slice(&text?).unwrap_or_default()),
        }
    }

    fn write_confirmed(&self, all: &All) -> io::Result<()> {
        replace_private(&self.confirmed_path(), &serde_json::to_vec(all)?)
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
        let all = self.confirmed()?;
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
        let known_before = self.confirmed()?;
        let mut places: BTreeSet<_> = writable
            .iter()
            .map(|path| resolve_project_root(path).unwrap_or_else(|| path.to_path_buf()))
            .collect();
        places.retain(|it| known(&known_before, it).is_none());
        if places.is_empty() {
            return Ok(());
        }
        let further_in = self.agents_roots()?.into_iter().filter(|it| {
            it.is_dir()
                && writable.iter().any(|path| it.starts_with(path))
                && known(&known_before, it).is_none()
        });
        places.extend(further_in);
        let mut all = known_before;
        for place in places {
            // With settings that can't be read, nothing says that it has one.
            let project = self.project_at(&place).ok();
            let id = project.as_ref().and_then(Project::shared_id);
            let confirmed = Confirmed {
                id: id.filter(|_| is_owners).map(str::to_owned),
                // Where it can't be read, no agent starts by a profile before that is put right.
                mars: is_owners.then(|| MarsSettings::read(&place).unwrap_or_default()),
            };
            all.insert(place, confirmed);
        }
        self.write_confirmed(&all)
    }

    /// What is otherwise there than the owner knows it, by name, and the record as it would be with that.
    fn changed_at(&self, project: &Project, directory: &Path) -> io::Result<(Vec<String>, All)> {
        let mut all = self.confirmed()?;
        let place = project.root.as_deref().unwrap_or(directory);
        let Some((_, confirmed)) = known(&all, place) else {
            return Ok((Vec::new(), all));
        };
        let now = Confirmed {
            id: project.shared_id().map(str::to_owned),
            mars: Some(MarsSettings::read(place)?),
        };
        let mut changes = Vec::new();
        if known_id(&all, place) != Some(now.id.as_deref()) {
            changes.push("`[project] id` in meridian.toml".to_owned());
        }
        let mars = now.mars.iter();
        changes.extend(mars.flat_map(|it| unconfirmed_of(it, confirmed)));
        all.insert(place.to_owned(), now);
        Ok((changes, all))
    }

    /// The names of what [`confirm_project`](Self::confirm_project) would confirm.
    pub fn unconfirmed(&self, project: &Project, directory: &Path) -> io::Result<Vec<String>> {
        Ok(self.changed_at(project, directory)?.0)
    }

    /// The owner has read its settings again. The names of what counts from now on.
    pub fn confirm_project(&self, project: &Project, directory: &Path) -> io::Result<Vec<String>> {
        let (changes, all) = self.changed_at(project, directory)?;
        if all != self.confirmed()? {
            self.write_confirmed(&all)?;
        }
        Ok(changes)
    }

    /// What Mars goes by when it is asked at this place, if that is what the owner has confirmed. `None` where nobody has to.
    pub fn confirmed_for_mars(&self, place: &Path) -> io::Result<Option<Reading>> {
        let all = self.confirmed()?;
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
                     held to and may be its doing: {}. Its user looks at it, and if it is right, `meridian-next config reload` in \
                     {place} confirms it",
                    listed(changes),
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
        let all = self.confirmed()?;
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
            "`meridian-next config reload` in {} confirms it",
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
