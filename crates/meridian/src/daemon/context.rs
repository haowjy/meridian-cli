//! What a project keeps for its agents outside of Meridian: its contexts, and in two of those its work items and its standing orders.
//! Only read here, and git is never run: a repository that was never cloned is said to be missing.

use super::briefing::links_of;
use super::launch::check_work;
use super::requests::{Asked, invalid};
use super::room::{Rest, Room};
use super::settings::Project;
use super::{Daemon, Shared};
use crate::config::load::EnvStanding;
use crate::config::schema::{
    Access, ContextConfig, ContextPlace, ContextSource, FileSource, Layer, MeridianConfig,
    PathWords, place_context,
};
use crate::files;
use crate::git::{Linked, is_checkout};
use crate::limits::{Audience, refused};
use crate::platform;
use crate::transport::{error, usual_home};
use crate::wire::{StandingFile, StandingOrders, WorkItem, WorkList};
use meridian_engine::plain_path;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;

/// Where Meridian keeps the repositories that it cloned: in this home, and then in the usual one, which clones them for all
/// until this program's home is that one.
fn clones(home: &Path) -> Vec<PathBuf> {
    let homes = std::iter::once(home.to_owned()).chain(usual_home());
    homes.map(|it| it.join("git")).collect()
}

/// The clone of ours that this real directory is in. Python Meridian commits, pulls and pushes there by itself, so nobody else works
/// in one. A worktree of it is no such place.
pub fn synced_clone(home: &Path, directory: &Path) -> Option<PathBuf> {
    let checkout = directory.ancestors().find(|it| is_checkout(it))?;
    let all = clones(home).into_iter();
    let mut all = all.filter_map(|it| it.canonicalize().ok());
    let is_ours = all.any(|it| checkout != it && checkout.starts_with(it));
    (is_ours && Linked::read(checkout).is_none()).then(|| plain_path(checkout))
}

/// What to do instead, of a start that is to work in one.
pub fn instead_of(clone: &Path) -> String {
    let clone = clone.display();
    format!(
        "{clone} is a clone that Meridian keeps in sync by itself: it commits, pulls and pushes there while an agent works. Work in a \
         worktree of it: `git -C {clone} worktree add {clone}.worktrees/<name> -b <branch>`, then --task-dir {clone}.worktrees/<name>"
    )
}

/// `git@host:owner/name.git` and `https://host/owner/name` are both kept in `owner-name`.
fn clone_name(remote: &str) -> String {
    const LONGEST: usize = 100;
    let remote = plain_remote(remote);
    let path = match remote.split_once("://") {
        Some((_, rest)) => rest.split_once('/').map(|(_, path)| path),
        None => remote.split_once(':').map(|(_, path)| path),
    };
    let mut parts = path.unwrap_or(remote).rsplit('/');
    let name = match (parts.next(), parts.next(), path) {
        (Some(name), Some(owner), Some(_)) => format!("{owner}-{name}"),
        _ => remote.to_owned(),
    };
    let plain = |it: char| match it.is_ascii_alphanumeric() || matches!(it, '-' | '_' | '.') {
        true => it.to_ascii_lowercase(),
        false => '-',
    };
    let name: String = name.chars().map(plain).take(LONGEST).collect();
    name.trim_start_matches('.').to_owned()
}

fn plain_remote(remote: &str) -> &str {
    let remote = remote.trim().trim_end_matches('/');
    remote.strip_suffix(".git").unwrap_or(remote)
}

/// The contexts that count for whoever asks, and what finding them takes.
struct Contexts {
    config: MeridianConfig,
    /// Project contexts not yet active because their settings wait for confirmation (or were declined).
    unconfirmed: BTreeMap<String, EnvStanding>,
    /// The layer of each setting. Absent where all of them are the user's.
    provenance: Option<BTreeMap<String, Vec<FileSource>>>,
    /// Meridian's home.
    home: PathBuf,
    /// The project's.
    root: Option<PathBuf>,
    project_id: String,
}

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
        let mut config = project.config.effective_config.clone();
        let mut unconfirmed = BTreeMap::new();
        let standing = project.config.project_folders.standing;
        config.context.retain(|name, _| {
            if project.config.lets_into(name) {
                true
            } else {
                unconfirmed.insert(name.clone(), standing);
                false
            }
        });
        Self {
            config,
            unconfirmed,
            provenance: Some(project.config.provenance.clone()),
            home: project.home.clone(),
            root: project.root.clone(),
            project_id: project.id.clone(),
        }
    }

    /// A caller that is held could name any repository in its project's own files, so for one only the user's
    /// count.
    fn for_caller(asked: &Asked, project: &Project) -> Self {
        let all = Self::of(project);
        match asked.caller.is_held() {
            true => Self {
                config: project.config.user_config.clone(),
                unconfirmed: BTreeMap::new(),
                provenance: None,
                ..all
            },
            false => all,
        }
    }

    fn unconfirmed_reason(&self, name: &str) -> Option<String> {
        let standing = *self.unconfirmed.get(name)?;
        let place = self
            .root
            .as_deref()
            .map(|it| format!(" in {}", plain_path(it).display()))
            .unwrap_or_default();
        let program = Audience::Person.program();
        Some(match standing {
            EnvStanding::Unanswered => format!(
                "[context.{name}] waits for the user to confirm this project's settings (`{program} config confirm`{place})"
            ),
            EnvStanding::Declined => format!(
                "[context.{name}] was declined (`{program} config confirm`{place} asks again)"
            ),
            EnvStanding::Counts => return None,
        })
    }

    /// The real directory that a context's path leads to. `field` is the setting that says so. `Err` says why
    /// there is none.
    fn find(&self, context: &ContextConfig, field: &str, written: &str) -> Result<PathBuf, String> {
        let remote = context.clone_remote();
        if remote.is_none() && context.source == ContextSource::Git {
            return Err("it has no `remote`".to_owned());
        }
        let is_users = self.provenance.as_ref().is_none_or(|it| {
            let sources = it.get(field).into_iter().flatten();
            sources.last().is_some_and(|it| it.layer == Layer::User)
        });
        let os_home = std::env::home_dir();
        let words = PathWords {
            project_id: Some(&self.project_id),
            meridian_home: Some(&self.home),
            os_home: os_home.as_deref(),
        };
        let root = self.root.as_deref();
        let place = place_context(written, remote.is_some(), is_users, root, &words)?;
        let (base, full) = match (place, remote) {
            (ContextPlace::InClone(below), Some(remote)) => {
                let clone = self.clone_of(remote)?;
                let full = clone.join(below);
                (Some(clone), full)
            }
            (ContextPlace::InClone(path) | ContextPlace::InProject(path), _) => {
                (self.root.clone(), path)
            }
            (ContextPlace::Anywhere(path), _) => (None, path),
        };
        let real = |it: &Path| {
            let real = it.canonicalize();
            real.map_err(|problem| format!("{}: {problem}", it.display()))
        };
        let found = real(&full)?;
        match base {
            Some(base) if !found.starts_with(real(&base)?) => {
                Err(format!("{written} leads out of {}", base.display()))
            }
            _ => Ok(found),
        }
    }

    fn clone_of(&self, remote: &str) -> Result<PathBuf, String> {
        let mut own = self.config.git.iter();
        let is_it = |url: &str| plain_remote(url).eq_ignore_ascii_case(plain_remote(remote));
        if let Some((_, path)) = own.find(|(url, _)| is_it(url)) {
            return Ok(path.clone());
        }
        let name = clone_name(remote);
        // It would be the directory of all clones.
        if name.is_empty() {
            return Err(format!("{remote:?} is no repository"));
        }
        let mut places = clones(&self.home).into_iter().map(|it| it.join(&name));
        let found = places.find(|it| it.is_dir());
        found.ok_or_else(|| format!("{name} isn't cloned on this machine"))
    }
}

/// The parts of `__status.json` that matter here. Everything else in it is skipped.
#[derive(Default, Deserialize)]
#[serde(default)]
struct StatusFile {
    status: Option<String>,
    goal: Option<String>,
    description: Option<String>,
    created_at: Option<String>,
    archived_at: Option<String>,
}

/// `None` for a directory that is no work item. Agents write there.
fn read_work(directory: &Path) -> io::Result<Option<WorkItem>> {
    let path = directory.join("__status.json");
    let text = match files::read_in(directory, &path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        text => text?,
    };
    let status: StatusFile = serde_json::from_str(&text)?;
    let filled = |text: Option<String>| text.filter(|it| !it.trim().is_empty());
    // It has no other so far.
    let name = directory.file_name().unwrap_or_default();
    Ok(Some(WorkItem {
        name: name.to_string_lossy().into_owned(),
        status: filled(status.status),
        goal: filled(status.goal),
        description: filled(status.description),
        created_at: filled(status.created_at),
        archived_at: filled(status.archived_at),
        work_dir: directory.to_owned(),
    }))
}

fn list_work(contexts: &Contexts, done: bool) -> WorkList {
    let mut list = WorkList::default();
    let Some(context) = contexts.config.context.get("work") else {
        if let Some(why) = contexts.unconfirmed_reason("work") {
            list.warnings.push(why);
        }
        return list;
    };
    let (field, path) = match done {
        true => ("context.work.archive", &context.archive),
        false => ("context.work.path", &context.path),
    };
    let Some(path) = path else {
        return list;
    };
    let entries = contexts.find(context, field, path).and_then(|directory| {
        let entries = fs::read_dir(&directory);
        entries.map_err(|problem| format!("{}: {problem}", directory.display()))
    });
    let entries = match entries {
        Ok(entries) => entries,
        Err(problem) => {
            list.warnings.push(format!("[context.work]: {problem}"));
            return list;
        }
    };
    for entry in entries.flatten() {
        // A link could lead anywhere.
        if !entry.file_type().is_ok_and(|it| it.is_dir()) {
            continue;
        }
        match read_work(&entry.path()) {
            Ok(None) => {}
            Ok(Some(work)) => list.items.push(work),
            Err(problem) => {
                let path = entry.path();
                list.warnings.push(format!("{}: {problem}", path.display()));
            }
        }
    }
    // The latest first, as in every list.
    list.items
        .sort_by(|a, b| (&b.created_at, &a.name).cmp(&(&a.created_at, &b.name)));
    list
}

/// By its directory's name, which is all that a thread has of it. An active one counts over an archived one.
fn find_work(contexts: &Contexts, dir_name: &str) -> Result<WorkItem, String> {
    let context = contexts.config.context.get("work").ok_or_else(|| {
        contexts
            .unconfirmed_reason("work")
            .unwrap_or_else(|| "this project has no [context.work]".to_owned())
    })?;
    let places = [
        ("context.work.path", &context.path),
        ("context.work.archive", &context.archive),
    ];
    for (field, path) in places {
        let Some(path) = path else {
            continue;
        };
        let Ok(directory) = contexts.find(context, field, path) else {
            continue;
        };
        let directory = directory.join(dir_name);
        let is_link = fs::symlink_metadata(&directory).is_ok_and(|it| it.is_symlink());
        let found = match is_link {
            true => Ok(None),
            false => read_work(&directory),
        };
        match found {
            Ok(None) => {}
            Ok(Some(work)) => return Ok(work),
            Err(problem) => return Err(format!("{}: {problem}", directory.display())),
        }
    }
    Err("nothing is known of it".to_owned())
}

fn read_standing(contexts: &Contexts, agent: Option<&str>, orders: &mut StandingOrders) {
    let Some(context) = contexts.config.context.get("standing") else {
        if let Some(why) = contexts.unconfirmed_reason("standing") {
            orders.warnings.push(why);
        }
        return;
    };
    let path = context.path.as_deref().unwrap_or(".");
    let root = match contexts.find(context, "context.standing.path", path) {
        Ok(root) => root,
        Err(problem) => {
            let problem = format!("[context.standing]: {problem}");
            return orders.warnings.push(problem);
        }
    };
    let agents = agent.map(|agent| ("agent", root.join("agents").join(format!("{agent}.md"))));
    let mut room = Room::new(Room::REPLY, Rest::InFiles);
    for (scope, path) in [("project", root.join("project.md"))]
        .into_iter()
        .chain(agents)
    {
        match files::read_in(&root, &path) {
            Ok(text) if text.trim().is_empty() => {}
            Ok(text) => orders.standing.push(StandingFile {
                scope: scope.to_owned(),
                store: "standing".to_owned(),
                text: room.fit(&text, &path),
                path,
            }),
            Err(problem) if problem.kind() == io::ErrorKind::NotFound => {}
            Err(problem) => {
                let problem = format!("{}: {problem}", path.display());
                orders.warnings.push(problem);
            }
        }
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
        self.contexts.get_or_init(|| {
            let contexts = Contexts::of(self);
            let (mut found, mut missing) = (Vec::new(), Vec::new());
            for (name, context) in &contexts.config.context {
                // A whole clone may be one.
                let path = context.path.as_deref();
                let path = path.or_else(|| context.clone_remote().map(|_| "."));
                let parts = [
                    ("path", path, name.clone()),
                    (
                        "archive",
                        context.archive.as_deref(),
                        format!("{name} archive"),
                    ),
                ];
                for (field, path, name_here) in parts {
                    let Some(path) = path else {
                        continue;
                    };
                    match contexts.find(context, &format!("context.{name}.{field}"), path) {
                        Ok(path) => found.push(ContextFolder {
                            name: name_here,
                            path: plain_path(&path),
                            is_open: context.access == Access::Rw,
                        }),
                        Err(problem) => missing.push(format!("[context.{name}]: {problem}")),
                    }
                }
            }
            (found, missing)
        })
    }

    /// The directory of its work item that is in one of this name.
    pub fn work_dir(&self, dir_name: &str) -> Option<PathBuf> {
        let found = find_work(&Contexts::of(self), dir_name).ok();
        found.map(|it| plain_path(&it.work_dir))
    }
}

impl Daemon {
    /// A work item of this project's, if it has one in a directory of this name.
    pub async fn work_item(
        &self,
        asked: &Asked,
        project: Project,
        dir_name: &str,
    ) -> io::Result<Option<WorkItem>> {
        let (contexts, dir_name) = (Contexts::for_caller(asked, &project), dir_name.to_owned());
        Ok(spawn_blocking(move || find_work(&contexts, &dir_name).ok()).await?)
    }

    pub async fn list_work(
        &self,
        asked: &Asked,
        directory: Option<PathBuf>,
        done: bool,
    ) -> io::Result<WorkList> {
        let directory = directory.ok_or_else(|| invalid("no directory says which project"))?;
        let project = self.project_for(asked, &directory)?;
        let contexts = Contexts::for_caller(asked, &project);
        let list = move || list_work(&contexts, done);
        Ok(spawn_blocking(list).await?)
    }

    pub async fn standing(
        &self,
        asked: &Asked,
        directory: Option<PathBuf>,
        work: Option<String>,
    ) -> io::Result<StandingOrders> {
        if let Some(work) = &work {
            check_work(work)?;
        }
        let caller = self.calling_thread(asked)?;
        let is_thread = caller.is_some();
        let directory = directory.ok_or_else(|| invalid("no directory says which project"))?;
        let project = self.project_for(asked, &directory)?;
        let own = |thread: Shared| {
            let thread = thread.borrow();
            let state = &thread.state;
            (
                state.agent.clone(),
                state.work_dir_name.clone(),
                state.is_chat(),
            )
        };
        let (agent, own_work, is_chat) = caller.map(own).unwrap_or_default();
        let name = asked.caller.handle().map(str::to_owned);
        let is_own_work = work.is_none() || work == own_work;
        let work_link = name
            .as_deref()
            .filter(|_| is_thread && is_own_work)
            .map(|handle| plain_path(&links_of(&project).join(handle).join("work")));
        let root = project.root.as_ref();
        let mut orders = StandingOrders {
            project: root.and_then(|it| Some(it.file_name()?.to_string_lossy().into_owned())),
            project_id: root.map(|_| project.id.clone()),
            may_spawn: (!asked.caller.is_owner()).then(|| asked.caller.may_start().is_ok()),
            spawn_id: name.clone().filter(|_| is_thread && !is_chat),
            chat_id: name.filter(|_| is_thread && is_chat),
            agent,
            ..StandingOrders::default()
        };
        let contexts = Contexts::for_caller(asked, &project);
        let is_asked_for = work.is_some();
        let work = work.or(own_work);
        let read = move || {
            let agent = orders.agent.clone();
            read_standing(&contexts, agent.as_deref(), &mut orders);
            if let Some(name) = work {
                match find_work(&contexts, &name) {
                    Ok(mut found) => {
                        if let Some(link) =
                            work_link.filter(|it| platform::is_link(&found.work_dir, it))
                        {
                            found.work_dir = link;
                        }
                        orders.work = Some(found);
                    }
                    Err(problem) if is_asked_for => {
                        let problem = format!("work item {name}: {problem}");
                        return Err(error(io::ErrorKind::NotFound, problem));
                    }
                    Err(problem) => {
                        let problem = format!("work item {name}: {problem}");
                        orders.warnings.push(problem);
                    }
                }
            }
            Ok(orders)
        };
        spawn_blocking(read).await?
    }
}
