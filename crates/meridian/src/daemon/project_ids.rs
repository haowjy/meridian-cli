//! Which project the owner has said that each directory here is.
//!
//! **An agent can write `meridian.toml`, and the `project.id` in it says what its grants mean on another machine.** With the ID of another project
//! there, it would be given that one's directory. So the ID that a root has when its owner first starts something in it is kept, and
//! another one counts for a limited agent only once the owner has run `config reload` there. Until then the root is nobody's for
//! it, on this machine and on others.

use super::Daemon;
use super::settings::Project;
use crate::limits::{Caller, refused};
use crate::transport::replace_private;
use meridian_engine::plain_path;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

type Ids = BTreeMap<String, String>;

impl Daemon {
    fn project_ids_path(&self) -> PathBuf {
        self.home.root.join("state/project-ids.json")
    }

    /// One that can't be read is as good as none: the owner is asked again.
    fn project_ids(&self) -> io::Result<Ids> {
        match std::fs::read(self.project_ids_path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Ids::default()),
            text => Ok(serde_json::from_slice(&text?).unwrap_or_default()),
        }
    }

    /// Whether the ID that this root has now is another one than its owner knows it by. `None` where they haven't said any.
    fn is_renamed(&self, root: &Path, id: &str) -> io::Result<Option<bool>> {
        let ids = self.project_ids()?;
        let known = root.to_str().and_then(|it| ids.get(it));
        Ok(known.map(|known| known != id))
    }

    /// Of a root on this machine that another one means.
    pub fn may_be(&self, root: &Path, id: &str) -> io::Result<bool> {
        Ok(self.is_renamed(root, id)? != Some(true))
    }

    /// The owner starts something there, or has read its settings again (`is_reload`), which confirms a change too.
    pub fn confirm_project(&self, project: &Project, is_reload: bool) -> io::Result<()> {
        let root = project.root.as_deref().and_then(Path::to_str);
        let Some(root) = root.filter(|_| project.shared) else {
            return Ok(());
        };
        let mut ids = self.project_ids()?;
        let known = ids.get(root);
        if known == Some(&project.id) || known.is_some() && !is_reload {
            return Ok(());
        }
        ids.insert(root.to_owned(), project.id.clone());
        replace_private(&self.project_ids_path(), &serde_json::to_vec(&ids)?)
    }

    /// Before its ID is sent to another machine. The owner is only told of a change.
    pub fn check_project(&self, project: &Project, caller: &Caller) -> io::Result<Option<String>> {
        let (Some(root), id) = (&project.root, &project.id) else {
            return Ok(None);
        };
        let renamed = self.is_renamed(root, id)?;
        if renamed == Some(false) {
            return Ok(None);
        }
        let what = match renamed {
            Some(_) => "has changed",
            None => "isn't one that the user has confirmed",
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
            false => Ok(renamed.map(|_| format!("{why}. If that is right, {how}"))),
        }
    }
}
