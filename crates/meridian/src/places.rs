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

/// Of one process. Its thread's next ones have the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Recorded")]
pub struct Places {
    pub task_dir: PathBuf,
    pub cwd: PathBuf,
}

/// Before there were two, a CLI started where its agent worked.
#[derive(Deserialize)]
struct Recorded {
    task_dir: Option<PathBuf>,
    cwd: PathBuf,
}

impl From<Recorded> for Places {
    fn from(Recorded { task_dir, cwd }: Recorded) -> Self {
        Self {
            task_dir: task_dir.unwrap_or_else(|| cwd.clone()),
            cwd,
        }
    }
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

/// One that was named for something new.
pub fn real_directory(path: &Path) -> io::Result<PathBuf> {
    look_at(path).map_err(|why| {
        let problem = format!("{why}. Put it back, or name another with --task-dir");
        error(io::ErrorKind::InvalidInput, problem)
    })
}

impl Places {
    /// Of a new thread. `project_root` is absent outside of any project.
    pub fn new(project_root: Option<&Path>, task_dir: PathBuf) -> Self {
        let cwd = choose_cwd(project_root, &task_dir).to_owned();
        Self { task_dir, cwd }
    }

    /// Before another process of the thread, or of a copy: its agent was told of these two and is told nothing new.
    pub fn must_be_there(&self) -> io::Result<()> {
        for path in [&self.task_dir, &self.cwd] {
            let why = match look_at(path) {
                Ok(real) if real == *path => continue,
                Ok(real) => {
                    let (path, real) = (plain_path(path), plain_path(&real));
                    format!(
                        "{} leads somewhere else now, to {}",
                        path.display(),
                        real.display()
                    )
                }
                Err(why) => why,
            };
            let problem = format!(
                "{why}, and this conversation still goes by that path. Put it back, or start a new spawn or chat"
            );
            return Err(error(io::ErrorKind::InvalidInput, problem));
        }
        Ok(())
    }

    /// What its agent has to be told, or it would work in the wrong tree: its commands run in `cwd`. `None` where both are
    /// one directory. It names the files with instructions and doesn't quote them: in a worktree they are mostly the ones that
    /// the CLI has loaded already.
    pub fn instructions(&self) -> Option<String> {
        if self.task_dir == self.cwd {
            return None;
        }
        let (task_dir, cwd) = (plain_path(&self.task_dir), plain_path(&self.cwd));
        let (task, start) = (task_dir.display(), cwd.display());
        Some(format!(
            "# Where you work\n\
             \n\
             Your task directory is {task}\n\
             Do your work there: what you read, change, create, build, test and commit is in that directory, unless your \
             task names another place.\n\
             \n\
             Your commands and tools don't start there. They start in {start}\n\
             That is the root of the project, which others use too: change nothing there unless your task says so. A \
             relative path means a file in it, not in your task directory. So:\n\
             - Begin each command by changing the directory: `cd \"{task}\" && <command>`. Don't count on an earlier `cd`.\n\
             - Give tools that take a path the full one, which begins with {task}\n\
             \n\
             The `AGENTS.md` or `CLAUDE.md` of your task directory, and those of the directories in it, count for your work \
             there. Where they differ from what you were shown, read them before you begin.\n\
             \n\
             A spawn that you start works in your task directory as well, unless you give it another with --task-dir."
        ))
    }
}
