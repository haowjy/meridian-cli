//! Where a project keeps what its agents read and write outside of it: its contexts. Git is never run here: a repository that was never
//! cloned is said to be missing.

use super::Daemon;
use super::briefing::work_link;
use super::requests::{Asked, invalid};
use super::settings::Project;
use crate::clones::{self, instead_of, plain_remote, synced_clone};
use crate::config::load::CompiledConfig;
use crate::config::schema::{
    Access, ContextConfig, ContextPlace, ContextSource, Layer, MeridianConfig, PathWords,
    place_context,
};
use crate::limits::{Audience, refused};
use crate::wire::CallerContext;
use crate::works::{Item, Works};
use meridian_engine::plain_path;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::spawn_blocking;

/// The contexts that count for whoever asks, and what finding them takes.
struct Contexts {
    settings: Arc<CompiledConfig>,
    /// Without those of the project.
    only_users: bool,
    /// Meridian's home.
    home: PathBuf,
    /// The project's.
    root: Option<PathBuf>,
    project_id: String,
}

/// The setting that says so, and where it leads or why nowhere.
type Field = (&'static str, Result<PathBuf, String>);

/// A directory that a context leads to.
#[derive(Clone)]
pub struct ContextFolder {
    /// The context's, or `work archive` for its other one.
    pub name: String,
    pub path: PathBuf,
    /// An agent that asks before it acts works there without a question.
    pub is_open: bool,
}

impl Contexts {
    /// Those that count for what starts in the project.
    fn of(project: &Project) -> Self {
        Self {
            settings: project.config.clone(),
            only_users: false,
            home: project.home.clone(),
            root: project.root.clone(),
            project_id: project.id.clone(),
        }
    }

    /// A caller that is held could name any repository in its project's own files, so for one only the user's
    /// count.
    fn for_caller(asked: &Asked, project: &Project) -> Self {
        Self {
            only_users: asked.caller.is_held(),
            ..Self::of(project)
        }
    }

    fn config(&self) -> &MeridianConfig {
        match self.only_users {
            true => &self.settings.user_config,
            false => &self.settings.effective_config,
        }
    }

    /// `Err` where there is none, with what the user has to do about it if they can.
    fn get(&self, name: &str) -> Result<&ContextConfig, Option<String>> {
        let context = self.config().context.get(name).ok_or(None)?;
        if self.only_users || self.settings.lets_into(name) {
            return Ok(context);
        }
        let place = self
            .root
            .as_deref()
            .map(|it| format!(" in {}", plain_path(it).display()));
        let place = place.unwrap_or_default();
        let confirm = format!("`{} config confirm`{place}", Audience::Person.program());
        Err(Some(match self.settings.project_agreed {
            Some(false) => {
                format!("[context.{name}] was declined ({confirm} asks again)")
            }
            _ => format!(
                "[context.{name}] waits for the user to confirm this project's settings ({confirm})"
            ),
        }))
    }

    /// Where a context's path leads, which needn't be there. `field` is the setting that says so.
    fn locate(
        &self,
        context: &ContextConfig,
        field: &str,
        written: &str,
    ) -> Result<PathBuf, String> {
        let remote = context.clone_remote();
        if remote.is_none() && context.source == ContextSource::Git {
            return Err("it has no `remote`".to_owned());
        }
        let sources = self.settings.provenance.get(field).into_iter().flatten();
        let is_users = self.only_users || sources.last().is_some_and(|it| it.layer == Layer::User);
        let place = self.place(written, remote.is_some(), is_users)?;
        Ok(match (place, remote) {
            (ContextPlace::InClone(below), Some(remote)) => self.clone_of(remote)?.join(below),
            (
                ContextPlace::InClone(path)
                | ContextPlace::InProject(path)
                | ContextPlace::Anywhere(path),
                _,
            ) => path,
        })
    }

    fn place(
        &self,
        written: &str,
        is_in_clone: bool,
        is_users: bool,
    ) -> Result<ContextPlace, String> {
        let os_home = std::env::home_dir();
        let words = PathWords {
            project_id: Some(&self.project_id),
            meridian_home: Some(&self.home),
            os_home: os_home.as_deref(),
        };
        place_context(written, is_in_clone, is_users, self.root.as_deref(), &words)
    }

    /// One of the two that every project has, where its settings say nothing of it: as in Python Meridian.
    fn default(&self, name: &str, field: &str) -> Option<PathBuf> {
        let written = match (name, field) {
            ("work", "path") => "{user_home}/context/{project}/work",
            ("work", "archive") => "{user_home}/context/{project}/archive/work",
            ("kb", "path") => "{user_home}/context/{project}/kb",
            _ => return None,
        };
        match self.place(written, false, true) {
            Ok(ContextPlace::Anywhere(path)) => Some(path),
            _ => None,
        }
    }

    /// The directories of a context, set or by default. `Err` where the
    /// context can't be used.
    fn folders(&self, name: &str) -> Result<Vec<Field>, String> {
        let context = match self.get(name) {
            Ok(context) => Some(context),
            Err(None) => None,
            Err(Some(why)) => return Err(why),
        };
        let each = ["path", "archive"].into_iter().filter_map(|field| {
            let written = context.and_then(|it| match field {
                "path" => it.path.as_deref(),
                _ => it.archive.as_deref(),
            });
            // A whole clone may be one.
            let whole = context.and_then(|it| it.clone_remote()).map(|_| ".");
            let whole = whole.filter(|_| field == "path");
            let key = format!("context.{name}.{field}");
            let found = match (context, written.or(whole)) {
                (Some(context), Some(written)) => self.locate(context, &key, written),
                _ => {
                    if self.only_users
                        && self.settings.effective_config.context.get(name).is_some_and(
                            |it| match field {
                                "path" => it.path.is_some() || it.clone_remote().is_some(),
                                _ => it.archive.is_some(),
                            },
                        )
                    {
                        Err("is set by the project, which doesn't count for this caller".to_owned())
                    } else if let Some(warning) =
                        self.settings.warnings.iter().find(|it| it.key == key)
                    {
                        Err(warning.message.clone())
                    } else {
                        Ok(self.default(name, field)?)
                    }
                }
            };
            Some((field, found))
        });
        Ok(each.collect())
    }

    /// The names of all.
    fn names(&self) -> Vec<&str> {
        let own = self.config().context.keys().map(String::as_str);
        let mut names: Vec<_> = own.chain(["kb", "work"]).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// The project's work items. `patience` is how long a write may wait.
    fn works(&self, patience: Duration) -> Result<Works, String> {
        let mut roots = self.folders("work")?.into_iter().map(|it| it.1);
        let mut next = || roots.next().expect("work has both");
        let roots = next().and_then(|active| Ok((active, next()?)));
        let roots = roots.map_err(|problem| format!("[context.work]: {problem}"))?;
        let root = self.root.as_deref();
        Ok(Works::new(
            &self.home,
            &self.project_id,
            root,
            roots,
            patience,
        ))
    }

    fn clone_of(&self, remote: &str) -> Result<PathBuf, String> {
        let mut own = self.config().git.iter();
        let is_it = |url: &str| plain_remote(url).eq_ignore_ascii_case(plain_remote(remote));
        if let Some((_, path)) = own.find(|(url, _)| is_it(url)) {
            return Ok(path.clone());
        }
        clones::clone_of(&self.home, remote)
    }
}

impl Project {
    pub fn check_spawn_directory(&self, directory: &Path) -> io::Result<()> {
        match synced_clone(&self.home, directory) {
            Some(clone) => Err(refused(instead_of(&clone))),
            None => Ok(()),
        }
    }

    /// Every context of the project's that is on this machine, and why each other one isn't.
    pub fn contexts(&self) -> &(Vec<ContextFolder>, Vec<String>) {
        self.contexts
            .get_or_init(|| Contexts::of(self).on_this_machine())
    }

    /// Its work items. The daemon has one thread for everybody, so it waits for no other program's write for long.
    pub fn works(&self) -> Result<Works, String> {
        Contexts::of(self).works(Duration::from_secs(1))
    }

    /// The item that a thread has: `folder` is what its journal says.
    pub fn work(&self, folder: &str) -> Option<Item> {
        self.works().ok()?.in_folder(folder).ok()?
    }

    /// What that one is called now, for whoever reads of it.
    pub fn name_of_work(&self, folder: &str) -> String {
        let item = self.work(folder);
        item.map_or_else(|| folder.to_owned(), |it| it.name().to_owned())
    }
}

impl Contexts {
    fn on_this_machine(&self) -> (Vec<ContextFolder>, Vec<String>) {
        let (mut found, mut missing) = (Vec::new(), Vec::new());
        for name in self.names() {
            let Ok(folders) = self.folders(name) else {
                continue;
            };
            let context = self.config().context.get(name);
            for (field, path) in folders {
                let real =
                    path.map_err(|it| (io::ErrorKind::Other, it))
                        .and_then(|path| match path.canonicalize() {
                            Ok(real) => Ok(real),
                            // It is made once something is kept there.
                            Err(_) if self.default(name, field).as_ref() == Some(&path) => Ok(path),
                            Err(problem) => {
                                Err((problem.kind(), format!("{}: {problem}", path.display())))
                            }
                        });
                match real {
                    Ok(path) => found.push(ContextFolder {
                        name: match field {
                            "archive" => format!("{name} archive"),
                            _ => name.to_owned(),
                        },
                        path: plain_path(&path),
                        is_open: context.is_none_or(|it| it.access == Access::Rw),
                    }),
                    // The first item makes it. No agent is told of it before, as not every CLI takes a folder that isn't there.
                    Err((io::ErrorKind::NotFound, _)) if name == "work" => {}
                    Err((_, problem)) => missing.push(format!("[context.{name}]: {problem}")),
                }
            }
        }
        (found, missing)
    }
}

impl Daemon {
    /// A work item of this project's, as this caller may have it found.
    pub async fn work_item(
        &self,
        asked: &Asked,
        project: Project,
        folder: &str,
    ) -> io::Result<Option<Item>> {
        let (contexts, folder) = (Contexts::for_caller(asked, &project), folder.to_owned());
        let find = move || {
            let works = contexts.works(Duration::ZERO).ok()?;
            works.in_folder(&folder).ok()?
        };
        Ok(spawn_blocking(find).await?)
    }

    /// What whoever asks goes by. The files themselves are read where it is asked.
    pub fn context(&self, asked: &Asked, directory: Option<PathBuf>) -> io::Result<CallerContext> {
        let directory = directory.ok_or_else(|| invalid("no directory says which project"))?;
        let project = self.project_for(asked, &directory)?;
        let contexts = Contexts::for_caller(asked, &project);
        let (folders, mut problems) = contexts.on_this_machine();
        let works = contexts.works(Duration::ZERO);
        let why = works.as_ref().err().cloned();
        problems.extend(why.filter(|it| !problems.contains(it)));
        // One that is ignored leaves the default, where nobody would look for what is put there.
        let ignored = project.config.warnings.iter();
        let ignored = ignored.filter(|it| it.key.starts_with("context."));
        problems.extend(ignored.map(|it| format!("{}: {}", it.key, it.message)));
        let caller = self.calling_thread(asked)?;
        let mut work = caller
            .as_ref()
            .and_then(|it| it.borrow().state.work_dir_name.clone());
        let mut link = None;
        if let (Some(thread), Some(folder), Ok(works)) = (&caller, &work, &works) {
            let own = work_link(&project, &thread.borrow().handle);
            let item = works.in_folder(folder).unwrap_or_else(|problem| {
                problems.push(problem.to_string());
                None
            });
            // Python Meridian may have renamed it since.
            work = item.as_ref().map(|it| it.folder.clone()).or(work);
            link = item.and_then(|it| {
                own.canonicalize()
                    .is_ok_and(|to| to == it.path)
                    .then_some(own)
            });
        }
        let spot = self.spot(asked, &project, directory)?;
        problems.extend(spot.warning);
        let (agent, is_chat) = match &caller {
            Some(thread) => {
                let state = &thread.borrow().state;
                (state.agent.clone(), state.is_chat())
            }
            None => (None, false),
        };
        let handle = caller.map(|it| it.borrow().handle.clone());
        let root = project.root.as_deref();
        let (spawn_id, chat_id) = match is_chat {
            true => (None, handle),
            false => (handle, None),
        };
        Ok(CallerContext {
            project_name: root.and_then(|it| Some(it.file_name()?.to_string_lossy().into_owned())),
            project_root: root.map(plain_path),
            has_shared_id: project.shared,
            work_roots: works.ok().map(Works::into_roots),
            folders: folders.into_iter().map(|it| (it.name, it.path)).collect(),
            work,
            work_link: link,
            task_dir: spot.place.look().ok().map(|it| plain_path(&it)),
            task_dir_source: spot.source.to_owned(),
            agent,
            may_spawn: (!asked.caller.is_owner()).then(|| asked.caller.may_start().is_ok()),
            spawn_id,
            chat_id,
            problems,
            project_id: project.id,
        })
    }
}
