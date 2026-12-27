//! What a project keeps for its agents outside of Meridian: its work items and its standing orders. Only
//! read here, and git is never run: a repository that was never cloned is said to be missing.

use super::launch::check_work;
use super::requests::{Asked, invalid};
use super::room::Room;
use super::settings::Project;
use super::{Daemon, Shared};
use crate::config::schema::{ContextConfig, ContextSource, MeridianConfig};
use crate::limits::Sandbox;
use crate::transport::error;
use crate::wire::{StandingFile, StandingOrders, WorkItem, WorkList};
use serde::Deserialize;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;

/// Where Meridian keeps the repositories that it cloned, this build's and then Python's.
fn clones(home: &Path) -> Vec<PathBuf> {
    let python = std::env::home_dir().map(|it| it.join(".meridian"));
    let homes = std::iter::once(home.to_owned()).chain(python);
    homes.map(|it| it.join("git")).collect()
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

/// Where contexts are looked up.
struct Places {
    clones: Vec<PathBuf>,
    /// The project's.
    root: Option<PathBuf>,
}

impl Places {
    /// The real directory that a context's path leads to. `Err` says why there is none.
    fn find(
        &self,
        config: &MeridianConfig,
        context: &ContextConfig,
        path: &str,
    ) -> Result<PathBuf, String> {
        let base = match (&context.remote, context.source) {
            (Some(remote), _) => self.clone_of(config, remote)?,
            (None, ContextSource::Git) => return Err("it has no `remote`".to_owned()),
            (None, ContextSource::Local) => {
                let root = self.root.clone();
                root.ok_or_else(|| "there is no project here".to_owned())?
            }
        };
        let full = base.join(path);
        let real = |it: &Path| {
            let real = it.canonicalize();
            real.map_err(|problem| format!("{}: {problem}", it.display()))
        };
        let (base, found) = (real(&base)?, real(&full)?);
        match found.starts_with(&base) {
            true => Ok(found),
            false => Err(format!("{path} leads out of {}", base.display())),
        }
    }

    fn clone_of(&self, config: &MeridianConfig, remote: &str) -> Result<PathBuf, String> {
        let mut own = config.git.iter();
        let is_it = |url: &str| plain_remote(url).eq_ignore_ascii_case(plain_remote(remote));
        if let Some((_, path)) = own.find(|(url, _)| is_it(url)) {
            return Ok(path.clone());
        }
        let name = clone_name(remote);
        let mut places = self.clones.iter().map(|it| it.join(&name));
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

/// `None` for a directory that is no work item.
fn read_work(directory: &Path) -> io::Result<Option<WorkItem>> {
    let path = directory.join("__status.json");
    let text = match fs::read(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        text => text?,
    };
    let status: StatusFile = serde_json::from_slice(&text)?;
    let filled = |text: Option<String>| text.filter(|it| !it.trim().is_empty());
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

fn list_work(places: &Places, config: &MeridianConfig, done: bool) -> WorkList {
    let mut list = WorkList::default();
    let Some(context) = config.context.get("work") else {
        return list;
    };
    let path = match done {
        true => context.archive.as_deref(),
        false => context.path.as_deref(),
    };
    let Some(path) = path else {
        return list;
    };
    let entries = places.find(config, context, path).and_then(|directory| {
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

fn find_work(places: &Places, config: &MeridianConfig, name: &str) -> Result<WorkItem, String> {
    let context = config.context.get("work");
    let context = context.ok_or("this project has no [context.work]")?;
    for path in [&context.path, &context.archive].into_iter().flatten() {
        let Ok(directory) = places.find(config, context, path) else {
            continue;
        };
        let directory = directory.join(name);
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

fn read_standing(
    places: &Places,
    config: &MeridianConfig,
    agent: Option<&str>,
    orders: &mut StandingOrders,
) {
    let Some(context) = config.context.get("standing") else {
        return;
    };
    let root = match places.find(config, context, context.path.as_deref().unwrap_or(".")) {
        Ok(root) => root,
        Err(problem) => {
            let problem = format!("[context.standing]: {problem}");
            return orders.warnings.push(problem);
        }
    };
    let agents = agent.map(|agent| ("agent", root.join("agents").join(format!("{agent}.md"))));
    let mut room = Room::new(Room::REPLY);
    for (scope, path) in [("project", root.join("project.md"))]
        .into_iter()
        .chain(agents)
    {
        let read = path.canonicalize().and_then(|real| {
            if !real.starts_with(&root) {
                let problem = "it leads out of the standing orders";
                return Err(error(io::ErrorKind::InvalidInput, problem));
            }
            fs::read_to_string(real)
        });
        match read {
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

impl Daemon {
    fn places(&self, root: Option<PathBuf>) -> Places {
        Places {
            clones: clones(&self.home.root),
            root,
        }
    }

    /// A sandboxed agent could name any repository in its project's own files, so for one only the user's
    /// count.
    fn contexts(asked: &Asked, project: &Project) -> MeridianConfig {
        let limits = asked.caller.limits.as_ref();
        let is_sandboxed = limits.is_some_and(|it| it.sandbox <= Sandbox::WorkspaceWrite);
        match is_sandboxed {
            true => project.config.user_config.clone(),
            false => project.config.effective_config.clone(),
        }
    }

    pub async fn list_work(
        &self,
        asked: &Asked,
        directory: Option<PathBuf>,
        done: bool,
    ) -> io::Result<WorkList> {
        let directory = directory.ok_or_else(|| invalid("no directory says which project"))?;
        let project = self.project_at(&directory)?;
        let config = Self::contexts(asked, &project);
        let places = self.places(project.root);
        let list = move || list_work(&places, &config, done);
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
        let caller = self.threads.borrow().get(&asked.caller.name).cloned();
        let own = |thread: &Shared| {
            let thread = thread.borrow();
            let state = &thread.state;
            (
                state.agent.clone(),
                state.work.clone(),
                state.project_root.clone(),
                state.is_chat(),
            )
        };
        let caller = caller.as_ref().map(own);
        let (agent, own_work, own_root, is_chat) = caller.unwrap_or_default();
        // An agent's orders are its project's, wherever it works.
        let directory = own_root
            .or(directory)
            .ok_or_else(|| invalid("no directory says which project"))?;
        let project = self.project_at(&directory)?;
        let name = Some(asked.caller.name.clone());
        let is_thread = self.threads.borrow().contains_key(&asked.caller.name);
        let config = Self::contexts(asked, &project);
        let limits = asked.caller.limits.as_ref();
        let root = project.root.as_ref();
        let mut orders = StandingOrders {
            project: root.and_then(|it| Some(it.file_name()?.to_string_lossy().into_owned())),
            project_id: root.map(|_| project.id),
            may_spawn: limits.map(|it| it.may_start().is_ok()),
            spawn_id: name.clone().filter(|_| is_thread && !is_chat),
            chat_id: name.filter(|_| is_thread && is_chat),
            agent,
            ..StandingOrders::default()
        };
        let places = self.places(project.root);
        let is_asked_for = work.is_some();
        let work = work.or(own_work);
        let read = move || {
            let config = &config;
            let agent = orders.agent.clone();
            read_standing(&places, config, agent.as_deref(), &mut orders);
            if let Some(name) = work {
                match find_work(&places, config, &name) {
                    Ok(work) => orders.work = Some(work),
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
