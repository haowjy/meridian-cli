//! Where an agent works, where its CLI starts, and what the agent is told when those are two directories.
//!
//! A thread has three paths: its project's root, its **task directory**, where it works, and `cwd`, where its CLI's
//! process starts. Limits, lists and what a spawn of its own gets go by the task directory. `cwd` counts for the CLI
//! alone: it looks there for skills, agents, hooks and trust, and keeps its sessions by it.

use crate::transport::error;
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Of one process. Its thread's next ones have the same two paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Places {
    /// The thread's own. [`Self::works_in`] says where this process works.
    pub task_dir: PathBuf,
    pub cwd: PathBuf,
    /// The task directory couldn't be found when this process started, so it works in `cwd`. Each start looks again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub task_dir_gone: bool,
}

/// The one place that picks where a CLI starts. In a project that is its root, whatever the agent works on: skills, agents
/// and hooks are found where Mars lays them, and no worktree or other repository has its own hooks run. A thread keeps what
/// was picked for it, so another rule here is one for new threads alone.
fn choose_cwd<'a>(project_root: Option<&'a Path>, task_dir: &'a Path) -> &'a Path {
    project_root.unwrap_or(task_dir)
}

/// Every directory that a CLI starts or an agent works in goes through here.
pub fn look_at(path: &Path) -> Result<PathBuf, String> {
    let shown = plain_path(path);
    let shown = shown.display();
    let real = path.canonicalize();
    let real = real.map_err(|problem| match problem.kind() {
        io::ErrorKind::NotFound => format!("{shown} can't be found"),
        _ => format!("{shown} can't be read: {problem}"),
    })?;
    match real.is_dir() {
        true => Ok(real),
        false => Err(format!("{shown} isn't a directory")),
    }
}

/// One that was saved. An agent was told of it, so a link that took its place is never followed.
fn look_again_at(path: &Path) -> Result<(), String> {
    let real = look_at(path)?;
    if real == path {
        return Ok(());
    }
    let (path, real) = (plain_path(path), plain_path(&real));
    let (path, real) = (path.display(), real.display());
    Err(format!("{path} leads somewhere else now, to {real}"))
}

/// Where something new is to work. It keeps where its path is from for as long as it can still be looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// Just now, by whoever asks. It may be a link.
    Named(PathBuf),
    /// What a thread works in, and what it starts with it.
    Saved(PathBuf),
}

impl Place {
    pub fn look(&self) -> io::Result<PathBuf> {
        let real = match self {
            Self::Named(path) => look_at(path),
            Self::Saved(path) => look_again_at(path).map(|()| path.clone()),
        };
        real.map_err(|why| {
            let problem = format!("{why}. Put it back, or name another with --task-dir");
            error(io::ErrorKind::InvalidInput, problem)
        })
    }
}

impl Places {
    /// Of a new thread, whose `task_dir` was looked at. `project_root` is absent outside of any project, and else may be one
    /// that was saved.
    pub fn new(project_root: Option<&Path>, task_dir: PathBuf) -> io::Result<Self> {
        let cwd = choose_cwd(project_root, &task_dir).to_owned();
        look_again_at(&cwd).map_err(|why| {
            let problem = format!("{why}, and this project is there. Put it back first");
            error(io::ErrorKind::InvalidInput, problem)
        })?;
        Ok(Self {
            task_dir,
            cwd,
            task_dir_gone: false,
        })
    }

    pub fn works_in(&self) -> &Path {
        match self.task_dir_gone {
            true => &self.cwd,
            false => &self.task_dir,
        }
    }

    /// Before another process of the thread, or of a copy. **Without its task directory it works in `cwd`**, where its CLI finds the
    /// conversation, and its agent is told (`briefing::place_notice`). It never works where another thing has taken a path's place.
    pub fn settle(&mut self) -> io::Result<()> {
        // Not through a link: one that leads nowhere is still in its place.
        let task_dir = self.task_dir.symlink_metadata();
        self.task_dir_gone = task_dir.is_err_and(|it| it.kind() == io::ErrorKind::NotFound);
        for path in [&*self.cwd, self.works_in()] {
            look_again_at(path).map_err(|why| {
                let problem = format!(
                    "{why}, and this conversation still goes by that path. Put it back, or start a new session from this one with `--from`, in another directory"
                );
                error(io::ErrorKind::InvalidInput, problem)
            })?;
        }
        Ok(())
    }
}
