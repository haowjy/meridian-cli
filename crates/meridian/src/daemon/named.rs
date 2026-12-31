//! Which thread an ID means. A new one is given out once on a machine, but Python Meridian's older ones once in each project, so what
//! such an ID means depends on who asks.

use super::Daemon;
use super::import::left_behind;
use super::index::Named;
use super::requests::{Asked, invalid};
use crate::limits::is_handle;
use std::io;

impl Daemon {
    /// The thread that an ID means to this caller. **First what it meant in their own project**, whether as a handle, as what Python Meridian
    /// called it there, or as one that was left behind; then the thread with that handle, then the only one that was ever called so.
    /// `None` where nothing is known of it.
    pub fn resolve(&self, asked: &Asked, id: &str) -> io::Result<Option<String>> {
        let named = self.index.named(id)?;
        if let [only] = &named[..]
            && !only.is_imported
        {
            return Ok(Some(only.handle.clone()));
        }
        if is_handle(id) {
            let is_callers = |it: &Named| -> io::Result<bool> {
                let caller = &asked.caller;
                let is_own = it.handle == id && !caller.is_owner() && self.is_own(caller, id)?;
                Ok(is_own || caller.handle() == Some(id))
            };
            for it in &named {
                // Its own spawn may be in another project, and it goes by the handle that it was told.
                if is_callers(it)? {
                    return Ok(Some(it.handle.clone()));
                }
            }
            // Where that can't be told, as in a folder that is gone, it is asked of all of them.
            let project = match &asked.directory {
                Some(directory) => self.project_for(asked, directory).ok(),
                None => self.base(asked).ok().and_then(|it| it.project),
            };
            if let Some(project) = project.map(|it| it.id) {
                if let Some(it) = named.iter().find(|it| it.project == project) {
                    return Ok(Some(it.handle.clone()));
                }
                if let Some(why) = left_behind::why(&self.home.root, Some(&project), id)? {
                    return Err(why);
                }
            }
        }
        if let Some(it) = named.iter().find(|it| it.handle == id) {
            return Ok(Some(it.handle.clone()));
        }
        match &named[..] {
            [] => match self.index.resolve_native(id)? {
                None if is_handle(id) => match left_behind::why(&self.home.root, None, id)? {
                    Some(why) => Err(why),
                    None => Ok(None),
                },
                found => Ok(found),
            },
            [only] => Ok(Some(only.handle.clone())),
            several => {
                let several = several.iter();
                let several = several.map(|it| format!("{} in {}", it.handle, it.project));
                Err(invalid(format!(
                    "{id} was the ID of sessions in several projects: {}. Name one of them",
                    several.collect::<Vec<_>>().join(", ")
                )))
            }
        }
    }
}
