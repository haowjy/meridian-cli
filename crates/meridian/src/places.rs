//! Where an agent works, where its CLI starts, and what the agent is told when those are two directories.
//!
//! A thread has three paths: its project's root, its **task directory**, where it works, and `cwd`, where its CLI's
//! process starts. Limits, lists and what a spawn of its own gets go by the task directory. `cwd` counts for the CLI
//! alone: it looks there for skills, agents, hooks and trust, and keeps its sessions by it.

use crate::transport::error;
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The files with a directory's instructions for agents. The first that is there counts, as the other often only names it.
const INSTRUCTIONS: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
/// A longer one the agent reads itself.
const LONGEST_INSTRUCTIONS: u64 = 32 * 1024;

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

pub fn real_directory(path: &Path) -> io::Result<PathBuf> {
    let real = path.canonicalize();
    real.map_err(|problem| error(problem.kind(), format!("{}: {problem}", path.display())))
}

impl Places {
    /// Of a new thread. `project_root` is absent outside of any project.
    pub fn new(project_root: Option<&Path>, task_dir: PathBuf) -> Self {
        let cwd = choose_cwd(project_root, &task_dir).to_owned();
        Self { task_dir, cwd }
    }

    /// As they are now: a link in one may lead elsewhere by then. Looked up for every process.
    pub fn real(&self) -> io::Result<Self> {
        Ok(Self {
            task_dir: real_directory(&self.task_dir)?,
            cwd: real_directory(&self.cwd)?,
        })
    }

    /// What its agent has to be told, or it would work in the wrong tree: its commands run in `cwd`. `None` where both are
    /// one directory. Without `quotes_file` the text only names the file with the directory's instructions.
    pub fn instructions(&self, quotes_file: bool) -> Option<String> {
        if self.task_dir == self.cwd {
            return None;
        }
        let (task_dir, cwd) = (plain_path(&self.task_dir), plain_path(&self.cwd));
        let (task, start) = (task_dir.display(), cwd.display());
        let mut text = format!(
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
             A spawn that you start works in your task directory as well, unless you give it another with --task-dir. \
             Instructions for agents in directories above and below your task directory aren't shown to you by \
             themselves: read those for what you change."
        );
        if let Some(own) = self.own_instructions(quotes_file) {
            text += "\n\n";
            text += &own;
        }
        Some(text)
    }

    fn own_instructions(&self, quotes_file: bool) -> Option<String> {
        let mut files = INSTRUCTIONS.iter().map(|name| self.task_dir.join(name));
        let file = files.find(|it| it.exists())?;
        let shown = plain_path(&file);
        let shown = shown.display();
        let text = quotes_file.then(|| self.read_inside(&file)).flatten();
        Some(match text {
            Some(text) => format!("# Instructions of your task directory, from {shown}\n\n{text}"),
            None => format!(
                "Your task directory has instructions for you in {shown}\nRead that file before you begin."
            ),
        })
    }

    /// `None` for a file that is really somewhere else: a link that somebody put there would bring a private file into a
    /// prompt. And for one that is too long, or no text.
    fn read_inside(&self, file: &Path) -> Option<String> {
        let real = file.canonicalize().ok()?;
        let about = fs::metadata(&real).ok()?;
        let is_fit = real.starts_with(&self.task_dir)
            && about.is_file()
            && about.len() <= LONGEST_INSTRUCTIONS;
        is_fit.then(|| fs::read_to_string(&real).ok())?
    }
}
