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
        if let Some(project) = project.map(|it| it.id) {
            let local = named.iter().find(|it| it.project == project);
            if let Some(it) = local.filter(|it| it.is_own) {
                return Ok(Some(it.handle.clone()));
            }
            if let Some(why) = left_behind::why_own(&self.home.root, Some(&project), id)? {
                return Err(why);
            }
            if let Some(it) = local {
                return Ok(Some(it.handle.clone()));
            }
            if let Some(why) = left_behind::why(&self.home.root, Some(&project), id)? {
                return Err(why);
            }
        }
        if by_handle.is_some() {
            return Ok(Some(id.to_owned()));
        }
        if named.is_empty() {
            return left_behind::why(&self.home.root, None, id)?.map_or(Ok(None), Err);
        }
        // Within each project `Index::named` already put the winning thread first (own ID, then most recently used).
        let left_by_project = left_behind::projects(&self.home.root, id)?;
        let mut per_project = Vec::new();
        for it in &named {
            if per_project
                .iter()
                .all(|seen: &&super::index::Named| seen.project != it.project)
            {
                // A left-behind session's own ID outranks another thread's alias in that project.
                if !it.is_own && left_by_project.get(&it.project).copied().unwrap_or(false) {
                    continue;
                }
                per_project.push(it);
            }
        }
        let left: Vec<_> = left_by_project
            .into_keys()
            .filter(|project| per_project.iter().all(|it| it.project != *project))
            .collect();
        if per_project.is_empty() {
            return left_behind::why(&self.home.root, None, id)?.map_or(Ok(None), Err);
        }
        if let [only] = &per_project[..]
            && left.is_empty()
        {
            return Ok(Some(only.handle.clone()));
        }
        let mut several: Vec<_> = per_project
            .iter()
            .map(|it| format!("{} in {}", it.handle, it.project))
            .collect();
        several.extend(left.into_iter().map(|p| format!("left behind in {p}")));
        Err(invalid(format!(
            "{id} was the ID of sessions in several projects: {}. Name one of them",
            several.join(", ")
        )))
    }
}
