//! Where what a session starts is to work, and the two things of its own that a session changes while it runs: its work item and the
//! task directory of what it starts.

use super::briefing::WorkLink;
use super::context::ContextFolder;
use super::requests::{Asked, invalid};
use super::settings::Project;
use super::state::Fact;
use super::{Daemon, Shared};
use crate::places::{Place, look_at};
use crate::wire::PlaceChange;
use crate::works::{Item, New, TaskDir, Works, new_name};
use meridian_engine::plain_path;
use std::fs;
use std::io;
use std::path::PathBuf;

/// Where a new thread begins.
pub struct Placed {
    pub project: Project,
    pub place: Place,
    /// Whoever asked said so. What it starts itself goes there too.
    pub is_named: bool,
    pub warning: Option<String>,
}

/// Where that would be, when nobody says it.
pub struct Spot {
    pub place: Place,
    pub warning: Option<String>,
}

impl Daemon {
    /// The project that a new thread is to begin in, and where it is to work. **The project never follows from `--task-dir`**,
    /// which may name another repository. `work` is the item that it is asked to be for.
    pub fn placed(
        &self,
        asked: &Asked,
        caller_dir: Option<PathBuf>,
        named: Option<PathBuf>,
        work: Option<&str>,
    ) -> io::Result<Placed> {
        let nowhere = || invalid("no directory says where it is to work");
        let stands_in = caller_dir.or_else(|| named.clone()).ok_or_else(nowhere)?;
        let project = self.project_for(asked, &stands_in)?;
        if let Some(named) = named {
            return Ok(Placed {
                project,
                place: Place::Named(named),
                is_named: true,
                warning: None,
            });
        }
        let works = work.and_then(|_| project.works().ok());
        let item = match (work, &works) {
            (Some(word), Some(works)) => works.find(word)?,
            // Whoever gives it the item says what is wrong.
            _ => None,
        };
        let spot = match (&works, item) {
            (Some(works), item) => Spot::of_item(&project, Some(works), item.as_ref(), stands_in),
            (None, _) => self.spot(asked, &project, stands_in)?,
        };
        Ok(Placed {
            project,
            place: spot.place,
            is_named: false,
            warning: spot.warning,
        })
    }

    /// Where a spawn of whoever asks works, when nothing is said of it.
    pub fn spot(&self, asked: &Asked, project: &Project, stands_in: PathBuf) -> io::Result<Spot> {
        let base = self.base(asked)?;
        if let Some(place) = base.declared {
            return Ok(Spot::new(Place::Named(place)));
        }
        let (mut work_folder, mut named) = (None, None);
        if let Some(thread) = self.calling_thread(asked)? {
            let state = &thread.borrow().state;
            named.clone_from(&state.task_dir_named);
            work_folder.clone_from(&state.work_dir_name);
        }
        if let Some(named) = named {
            return Ok(Spot::new(Place::Saved(named)));
        }
        let works = work_folder.as_ref().and_then(|_| project.works().ok());
        let item = works
            .as_ref()
            .zip(work_folder.as_deref())
            .and_then(|(works, folder)| works.in_folder(folder).ok()?);
        let (here, warning) = of_item(works.as_ref(), item.as_ref());
        let spot = match (here, base.place) {
            (Some(place), _) => Spot::new(place),
            (None, Some(place)) => Spot::new(place),
            (None, None) => Spot::new(Place::Named(stands_in)),
        };
        Ok(Spot { warning, ..spot })
    }

    /// Of the calling session itself, and of no other: a session's own is for it alone to say.
    pub fn change_place(&self, asked: &Asked, change: PlaceChange) -> io::Result<()> {
        let thread = self.calling_thread(asked)?.ok_or_else(|| {
            invalid("only a session that Meridian started has a work item or a task directory")
        })?;
        let project = self.project_of(&thread)?;
        let task_dir = match change {
            PlaceChange::Work(word) => {
                let works = project.works().map_err(invalid)?;
                return self.put_into(asked, &thread, &project, &works.get(&word)?);
            }
            PlaceChange::TaskDir(path) => {
                let real = look_at(&path).map_err(invalid)?;
                project.check_spawn_directory(&real)?;
                Some(plain_path(&real))
            }
            PlaceChange::ClearTaskDir => None,
        };
        if thread.borrow().state.task_dir_named != task_dir {
            let change = Fact::TaskDirNamed { task_dir };
            thread.borrow_mut().record(vec![change])?;
        }
        Ok(())
    }

    fn put_into(
        &self,
        asked: &Asked,
        thread: &Shared,
        project: &Project,
        item: &Item,
    ) -> io::Result<()> {
        // Its own, and that of the process that it runs in, whose variable names it: a person may have begun this conversation there
        // after another.
        let mut handles = vec![thread.borrow().handle.clone()];
        handles.extend(self.process_of(asked)?);
        handles.dedup();
        let links = handles.iter();
        let links: Vec<_> = links
            .map(|it| WorkLink::new(project, it, Some(&item.folder)))
            .collect();
        links.iter().try_for_each(WorkLink::retire_if_changed)?;
        let work_dir_name = Some(item.folder.clone());
        if thread.borrow().state.work_dir_name != work_dir_name {
            let change = Fact::WorkChanged { work_dir_name };
            thread.borrow_mut().record(vec![change])?;
        }
        links.iter().try_for_each(WorkLink::publish)
    }

    /// The folder of the work item that something is to be for, by the word it is asked for with, and what to tell whoever asked. **One
    /// that isn't there is made**, so nothing may refuse the start after this. Where the work context isn't confirmed or reachable, the
    /// start goes on without the item and warns.
    pub fn work_called(
        &self,
        asked: &Asked,
        project: &Project,
        word: &str,
        dry_run: bool,
    ) -> io::Result<(Option<String>, Option<String>)> {
        let works = match project.works() {
            Ok(works) => works,
            Err(why) => {
                let note = format!("starting without work item {word}: {why}");
                return Ok((None, Some(note)));
            }
        };
        // That machine has the item, and this one may have nothing of it.
        if asked.caller.machine.is_some() {
            let folder = works
                .find(word)?
                .map_or_else(|| word.to_owned(), |it| it.folder);
            return Ok((Some(folder), None));
        }
        if let Some(item) = works.find(word)? {
            return Ok((Some(item.folder), None));
        }
        if dry_run {
            let name = new_name(word)?;
            let note = format!("it would make the work item {name}");
            return Ok((Some(name), Some(note)));
        }
        let folder = works.start(word, &New::default())?.item.folder;
        let note = format!("made the work item {folder}, as there was none of this name");
        Ok((Some(folder), Some(note)))
    }

    /// The folder of an item that is known by this word, or the word itself.
    pub fn folder_called(&self, project: &Project, word: String) -> io::Result<String> {
        let found = project.works().ok().map(|it| it.find(&word)).transpose()?;
        Ok(found.flatten().map_or(word, |it| it.folder))
    }

    /// The work item of whoever asks.
    pub fn work_of(&self, asked: &Asked) -> io::Result<Option<String>> {
        let caller = self.calling_thread(asked)?;
        Ok(caller.and_then(|it| it.borrow().state.work_dir_name.clone()))
    }
}

/// An item's own directory, or why it isn't that.
fn of_item(works: Option<&Works>, item: Option<&Item>) -> (Option<Place>, Option<String>) {
    match works.zip(item).and_then(|(works, it)| works.task_dir(it)) {
        Some(TaskDir::Here(path)) => (Some(Place::Named(path)), None),
        Some(TaskDir::NotHere(why)) => (None, Some(why)),
        None => (None, None),
    }
}

impl Spot {
    fn new(place: Place) -> Self {
        Self {
            place,
            warning: None,
        }
    }

    /// Of what is to be for this item, or for one that is still to be made: not where whoever asks works, which may be for another.
    fn of_item(
        project: &Project,
        works: Option<&Works>,
        item: Option<&Item>,
        stands_in: PathBuf,
    ) -> Self {
        let (here, warning) = of_item(works, item);
        let root = || project.root.clone().unwrap_or(stands_in);
        let spot = match here {
            Some(place) => Self::new(place),
            None => Self::new(Place::Named(root())),
        };
        Self { warning, ..spot }
    }
}

impl Project {
    /// The folders that every project has, if they are still missing: a CLI is told of them, and may let its agent make nothing outside.
    pub fn make_folders(&self) -> io::Result<()> {
        let of_ours = plain_path(&self.home.join("context"));
        let folders = self.contexts().0.iter();
        let missing = folders.filter(|it: &&ContextFolder| it.path.starts_with(&of_ours));
        for folder in missing {
            fs::create_dir_all(&folder.path)?;
        }
        Ok(())
    }
}
