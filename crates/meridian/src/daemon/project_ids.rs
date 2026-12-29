//! Which project the owner has said that each directory here is.
//!
//! **An agent can write `meridian.toml`, and the `project.id` in it says what its grants mean on another machine.** With the ID of another project
//! there, it would be given that one's directory. So the ID that a root has when an agent is first started there is kept, and also
//! that it has none. Another one counts for a limited agent only once the owner has run `config reload` there. Until then the
//! root is nobody's for it, on this machine and on others.

use super::Daemon;
use super::settings::Project;
use crate::config::load::resolve_project_root;
use crate::limits::{Caller, Limits, refused};
use crate::transport::replace_private;
use meridian_engine::adapter::RootMode;
use meridian_engine::plain_path;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// By root. `None` where it had no ID.
type Ids = BTreeMap<String, Option<String>>;

/// The ID that the owner knows a root by. The outer `None` where no agent was started there yet.
fn known<'a>(ids: &'a Ids, root: &Path) -> Option<Option<&'a str>> {
    let at = |it: &Path| ids.get(it.to_str()?);
    if let Some(id) = at(root) {
        return Some(id.as_deref());
    }
    // An agent that works above it can have made it a project. The owner's home is above everything of theirs, and no limited
    // agent may write there.
    let home = std::env::home_dir();
    let mut above = root.ancestors().skip(1);
    above
        .any(|it| at(it).is_some() && home.as_deref() != Some(it))
        .then_some(None)
}

impl Daemon {
    fn project_ids_path(&self) -> PathBuf {
        self.home.root.join("state/project-ids.json")
    }

    /// One that can't be read is as good as none: each root is known by its next start.
    fn project_ids(&self) -> io::Result<Ids> {
        match std::fs::read(self.project_ids_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Ids::default()),
            text => Ok(serde_json::from_slice(&text?).unwrap_or_default()),
        }
    }

    /// Of a root on this machine that another one means. **One where no agent was started yet may be any**: nobody can have written
    /// the ID there but its owner. An earlier build may have started some there without a note of it.
    pub fn may_be(&self, root: &Path, id: &str) -> io::Result<bool> {
        let ids = self.project_ids()?;
        Ok(known(&ids, root).is_none_or(|it| it == Some(id)))
    }

    /// Before an agent works there with these limits. What is known already stays.
    pub fn remember_projects(&self, project: &Project, limits: &Limits) -> io::Result<()> {
        let mut ids = self.project_ids()?;
        let before = ids.len();
        let mut remember = |root: &Path, id: Option<&str>| {
            if let Some(name) = root.to_str()
                && known(&ids, root).is_none()
            {
                ids.insert(name.to_owned(), id.map(str::to_owned));
            }
        };
        if let Some(root) = &project.root {
            remember(root, project.shared_id());
        }
        let grants = limits.held_to().into_iter().flat_map(|it| it.iter());
        for (path, _) in grants.filter(|(_, mode)| *mode == RootMode::Rw) {
            let root = resolve_project_root(path);
            // With settings that can't be read, nothing says that it has one.
            let there = self.project_at(path).ok();
            let id = there.as_ref().and_then(Project::shared_id);
            remember(root.as_deref().unwrap_or(path), id);
        }
        match ids.len() == before {
            true => Ok(()),
            false => self.write_project_ids(&ids),
        }
    }

    /// The owner has read its settings again.
    pub fn confirm_project(&self, project: &Project) -> io::Result<()> {
        let root = project.root.as_deref().and_then(Path::to_str);
        let Some(root) = root else {
            return Ok(());
        };
        let mut ids = self.project_ids()?;
        let id = project.shared_id().map(str::to_owned);
        if ids.insert(root.to_owned(), id.clone()) == Some(id) {
            return Ok(());
        }
        self.write_project_ids(&ids)
    }

    fn write_project_ids(&self, ids: &Ids) -> io::Result<()> {
        replace_private(&self.project_ids_path(), &serde_json::to_vec(ids)?)
    }

    /// Before its ID is sent to another machine. The owner is only told of a change.
    pub fn check_project(&self, project: &Project, caller: &Caller) -> io::Result<Option<String>> {
        let (Some(root), Some(id)) = (&project.root, project.shared_id()) else {
            return Ok(None);
        };
        let ids = self.project_ids()?;
        let what = match known(&ids, root) {
            Some(Some(known)) if known == id => return Ok(None),
            Some(Some(_)) => "has changed",
            _ => "isn't one that the user has confirmed",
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
