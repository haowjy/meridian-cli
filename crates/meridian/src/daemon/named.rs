//! Which thread an ID means. A new one is given out once on a machine, but Python Meridian's older ones once in each project, so what
//! such an ID means depends on who asks.

use super::Daemon;
use super::import::left_behind;
use super::requests::{Asked, invalid};
use crate::limits::is_handle;
use std::io;

impl Daemon {
    /// The thread that an ID means to this caller. **First what it meant in their own project**, whether as a handle, as what Python Meridian
    /// called it there, or as one that was left behind; then the thread with that handle, then the only one that was ever called so.
    /// `None` where nothing is known of it. **A CLI's own ID means none**, as two stores may have the same one: only `session log` looks for that.
    pub fn resolve(&self, asked: &Asked, id: &str) -> io::Result<Option<String>> {
        if !is_handle(id) {
            return Ok(None);
        }
        let named = self.index.named(id)?;
        if let [only] = &named[..]
            && !only.is_imported
        {
            return Ok(Some(only.handle.clone()));
        }
        let by_handle = named.iter().find(|it| it.handle == id);
        if by_handle.is_some() {
            // Its own spawn may be in another project, and it goes by the handle that it was told.
            let caller = &asked.caller;
            let is_own = !caller.is_owner() && self.is_own(caller, id)?;
            if is_own || caller.handle() == Some(id) {
                return Ok(Some(id.to_owned()));
            }
        }
        // Where that can't be told, as in a folder that is gone, it is asked of all of them.
        let project = match &asked.directory {
            Some(directory) => self.project_for(asked, directory).ok(),
            None => self.base(asked).ok().and_then(|it| it.project),
        };
        let local = project
            .as_ref()
            .and_then(|project| named.iter().find(|it| it.project == project.id));
        if let Some(it) = local.filter(|it| it.is_own) {
            return Ok(Some(it.handle.clone()));
        }
        if self.left_behind.borrow().is_none() {
            *self.left_behind.borrow_mut() = Some(left_behind::names(&self.home.root)?);
        }
        let loaded = self.left_behind.borrow();
        let left = loaded.as_ref().and_then(|it| it.get(id));
        if let Some(project) = project {
            let local_left = left.and_then(|it| it.get(&project.id)).copied();
            if local_left == Some(true) {
                return Err(left_behind::why(
                    &self.home.root,
                    Some(&project.id),
                    id,
                    true,
                )?);
            }
            if let Some(it) = local {
                return Ok(Some(it.handle.clone()));
            }
            if local_left.is_some() {
                return Err(left_behind::why(
                    &self.home.root,
                    Some(&project.id),
                    id,
                    false,
                )?);
            }
        }
        if by_handle.is_some() {
            return Ok(Some(id.to_owned()));
        }
        if named.is_empty() {
            return match left {
                None => Ok(None),
                Some(_) => Err(left_behind::why(&self.home.root, None, id, false)?),
            };
        }
        // Within each project `Index::named` already put the winning thread first (own ID, then most recently used).
        let mut per_project = Vec::new();
        for it in &named {
            if per_project
                .iter()
                .all(|seen: &&super::index::Named| seen.project != it.project)
            {
                // A left-behind session's own ID outranks another thread's alias in that project.
                if !it.is_own
                    && left
                        .and_then(|m| m.get(&it.project))
                        .copied()
                        .unwrap_or(false)
                {
                    continue;
                }
                per_project.push(it);
            }
        }
        let left_only: Vec<_> = left
            .into_iter()
            .flat_map(|m| m.keys())
            .filter(|project| per_project.iter().all(|it| it.project != **project))
            .collect();
        if per_project.is_empty() {
            return Err(left_behind::why(&self.home.root, None, id, false)?);
        }
        if let [only] = &per_project[..]
            && left_only.is_empty()
        {
            return Ok(Some(only.handle.clone()));
        }
        let mut several: Vec<_> = per_project
            .iter()
            .map(|it| format!("{} in {}", it.handle, it.project))
            .collect();
        several.extend(left_only.into_iter().map(|p| format!("left behind in {p}")));
        Err(invalid(format!(
            "{id} was the ID of sessions in several projects: {}. Name one of them",
            several.join(", ")
        )))
    }
}
