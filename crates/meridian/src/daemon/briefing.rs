//! What an agent is told of Meridian, and what it is given to go by. **All of that text is here**, but for what comes with a fork
//! (`fork.rs`) or a handoff (`from.rs`).
//!
//! **It names only commands that this program has**, by the name `meridian`, which its shell finds first. Each agent reads it in each
//! session, so a line has to change what some agent does.
//!
//! **What differs between two spawns of one agent goes in the first message** ([`opening`]), or they wouldn't share their prompt cache. The
//! rest ([`instructions`]) is made once for a conversation and kept in `inputs/`.

use super::Daemon;
use super::context::ContextFolder;
use super::launch::Profile;
use super::settings::Project;
use super::state::Recipe;
use crate::limits::{Caller, PROJECT_VARIABLE};
use crate::places::Places;
use crate::platform;
use crate::transport::error;
use meridian_engine::adapter::{HarnessKind, capabilities};
use meridian_engine::{LaunchMode, plain_path};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// A person approved the wording of these. Bring them a change to it, and don't make one.
const WORKING_RULES: &str = "\
# Working rules

- Files and changes you didn't make belong to the user or another agent.
  Keep them. If they are in your way, ask.
- Before you delete or overwrite something, check the exact path. Never
  target a home folder or a whole project. If it's unclear what to remove, ask.
- A new message while you work adds to the task, unless it clearly replaces it.
- After the conversation is summarized, carry on from the summary. Don't start over.
- Run tool calls that don't depend on each other at the same time.";

/// The same holds for these.
const WORKING_RULES_ON_CODEX: &str = "

On Codex:
- Edit files with `apply_patch`, not shell commands.
- Your updates are hidden once you finish, so put everything the user needs
  in the final message.";

const WORK_DIR_VARIABLE: &str = "MERIDIAN_ACTIVE_WORK_DIR";
const TASK_DIR_VARIABLE: &str = "MERIDIAN_TASK_DIR";

/// The agent's standing instructions, behind those of its own. `recipe` is as its profile has left it.
pub fn instructions(recipe: &Recipe, project: &Project, profile: Option<&Profile>) -> String {
    let mut parts = Vec::new();
    if recipe.agent.is_some() {
        let on_codex = match recipe.harness {
            HarnessKind::Codex => WORKING_RULES_ON_CODEX,
            _ => "",
        };
        parts.push(format!("{WORKING_RULES}{on_codex}"));
    }
    parts.push(about_meridian(profile));
    parts.push(where_it_works(recipe));
    parts.extend(folders(&project.contexts().0));
    if recipe.limits.may_spawn {
        parts.push(spawns(recipe, profile));
    }
    parts.join("\n\n")
}

fn about_meridian(profile: Option<&Profile>) -> String {
    let mut text = String::from(
        "# Meridian

With `$MERIDIAN_SPAWN_ID` set, you're a spawn: work until you're done or need an answer. \
         Otherwise you're chatting with your user. Run Meridian commands in your shell; `meridian -h` lists them.
"
    );
    if profile.is_none_or(Profile::has_standing_context) {
        text += "
- Run `meridian standing` when you start, and again after the conversation is summarized. It prints the standing orders of this project, and \
         the goal and status of your work item.";
    }
    text += "
- `meridian live` lists the other sessions in this project, and `meridian message <id> \"<text>\"` sends one a message. A message from \
     another agent says whose it is, and isn't from your user.";
    let skills = profile.map(Profile::skill_directories).unwrap_or_default();
    if !skills.is_empty() {
        let skills = skills.iter();
        let skills: Vec<_> = skills.map(|it| shown(&it.join("<skill>"))).collect();
        text += &format!(
            "
- The skills whose text you have here are loaded. The files that one names, such as `resources/`, are in {}.",
            skills.join(" or ")
        );
    }
    text
}

/// A spawn's first message names the directory, and a chat's agent gets no first message.
fn where_it_works(recipe: &Recipe) -> String {
    let Places { task_dir, cwd } = &recipe.places;
    let is_chat = recipe.mode == LaunchMode::NativeTui;
    let (named, named_cwd) = match is_chat {
        true => (shown(task_dir), shown(cwd)),
        false => (
            format!("named in your first message, and `${TASK_DIR_VARIABLE}` holds it"),
            format!(
                "the project's root (`${PROJECT_VARIABLE}`) if set, otherwise your task directory"
            ),
        ),
    };
    let mut text = format!(
        "# Where you work

Your task directory is {named}. What you read, change, build, test and commit is there, unless your task names another place. \
         Notes of the work go to `${WORK_DIR_VARIABLE}`, the directory of your work item, if that is set."
    );
    if !is_chat || task_dir != cwd {
        text += &match is_chat {
            true => format!(" Your shell and tools start elsewhere, in {named_cwd}. So:"),
            false => format!(
                " Your shell and tools start in {named_cwd}, which may be another directory. If it is:"
            ),
        };
        text += &format!(
            "
- Begin each command with `cd \"${TASK_DIR_VARIABLE}\" && `, and give tools that take a path the full one.
- Change nothing where your shell starts: others use that directory too.
- Read the `AGENTS.md` or `CLAUDE.md` of your task directory before you begin. Where it differs from what you were shown, it counts."
        );
    }
    text
}

/// With the variable that holds each one.
fn folders(contexts: &[ContextFolder]) -> Option<String> {
    let each = contexts.iter().map(|it| {
        let (path, name, variable) = (shown(&it.path), &it.name, variable_of(&it.name));
        format!("\n- {name}: {path} (`${variable}`)")
    });
    let each: String = each.collect();
    (!each.is_empty()).then(|| {
        format!(
            "# The project's folders

These paths are from the start of the conversation. Use the variables for their current locations, if set.
{each}"
        )
    })
}

fn spawns(recipe: &Recipe, profile: Option<&Profile>) -> String {
    let agents = profile.map(Profile::subagents).unwrap_or_default();
    let who = match agents {
        [] => "`meridian mars agents list` shows the available agents.".to_owned(),
        _ => format!(
            "Your profile names: {}. `meridian mars agents show <agent>` says what one is for and which models it has.",
            agents.join(", ")
        ),
    };
    let mut text = format!(
        "# Spawns

Unless `meridian standing` says you can't spawn, start another agent with its task in a file:

    meridian spawn --bg --agent <agent> --desc \"<three to five words>\" --prompt-file <file>

- {who} `meridian spawn -h` has the other options, among them `--model`, `--task-dir`, `--from` for an account of another session's work, \
         and `--fork` for a copy of a conversation.
- A fresh spawn knows nothing of this conversation. Give it the goal, what is decided and why, the files that matter, what it may change, and what done \
         looks like. Leave open what it should judge for itself: given a list of problems to look for, it finds only those.
- Write the file with your file tool or a quoted heredoc. In double quotes the shell runs what is in backquotes.
- It works while you do. With nothing else to do, end your turn. Its report wakes you or comes with the user's next prompt. Only if you need \
         the report in this turn, run `meridian spawn wait <id>`, and read its whole output.
- `meridian spawn show <id>` prints how one stands and what it reported, `meridian message <id> \"<text>\"` adds to its task, and \
         `meridian spawn cancel <id>` stops it with all that it started."
    );
    if capabilities(recipe.harness).reports_background {
        text += "

To wait for anything else, run it in the background with a `timeout` that covers it and end your turn. You are woken when it finishes.";
    }
    text
}

/// What a spawn is told ahead of its task. A fork or a takeover replaces what the previous assignment said.
pub fn opening(handle: &str, caller: &Caller, given: &Given, places: &Places) -> String {
    let (who, whose) = match caller.parent_name() {
        None => ("Your user".to_owned(), "your user"),
        Some(_) => (format!("{}, another agent,", caller.name()), "it"),
    };
    let mut text = format!(
        "[Meridian] You are {handle}, a spawn. {who} started you on this task and gets your last message as your report. \
         Say in it what you did and decided, which files changed, what you checked and what came out, and what is left open."
    );
    if let Some(reply) = caller.reply() {
        text += &format!(" Before that ask {whose} only for what you can't go on without: {reply}");
    }
    let task_dir = shown(&places.task_dir);
    text += &format!("\n- Your task directory: {task_dir}");
    if places.task_dir != places.cwd {
        text += &format!(". Your shell starts elsewhere, in {}", shown(&places.cwd));
    }
    if let Some(work) = given.work.path() {
        text += &format!("\n- {}", work_directory(work));
    } else {
        text += "\n- No work directory is available for this task.";
    }
    text
}

/// It is named by the link, which goes on to mean the right one.
fn work_directory(link: &Path) -> String {
    format!(
        "Your work directory: {} (`${WORK_DIR_VARIABLE}`). Keep the notes of this work there, and name files in it by this path",
        shown(link)
    )
}

fn shown(path: &Path) -> String {
    format!("`{}`", plain_path(path).display())
}

fn variable_of(context: &str) -> String {
    let upper = |it: char| match it.is_ascii_alphanumeric() {
        true => it.to_ascii_uppercase(),
        false => '_',
    };
    let name: String = context.chars().map(upper).collect();
    format!("MERIDIAN_CONTEXT_{}_DIR", name.trim_matches('_'))
}

/// What one process of a thread gets beside its instructions.
pub struct Given {
    pub work: WorkLink,
    /// For its environment. **No other variable of Meridian's tells an agent something**, and none of these is a secret.
    pub variables: Vec<(String, String)>,
}

/// A spawn can change work items. Never leave the old link pointing at another item after the journal
/// changes, or publish the new one before it does. A kill between the two leaves no link until the next start.
pub struct WorkLink {
    link: PathBuf,
    target: Option<PathBuf>,
}

impl WorkLink {
    pub fn path(&self) -> Option<&Path> {
        self.target.as_ref().map(|_| self.link.as_path())
    }

    pub fn publish(&self) -> io::Result<()> {
        lead(&self.link, self.target.as_deref())
    }

    pub fn retire_if_changed(&self) -> io::Result<()> {
        if self
            .target
            .as_ref()
            .is_some_and(|path| platform::is_link(path, &self.link))
        {
            return Ok(());
        }
        remove(&self.link)
    }
}

/// The directory of all links to what this project's sessions work on.
pub fn links_of(project: &Project) -> PathBuf {
    let of_project = project.home.join("projects").join(&project.id);
    of_project.join("sessions")
}

impl Daemon {
    /// Make the links of a thread and say what its next process gets. `work_dir_name` is that of its work item.
    ///
    /// Python Meridian makes links of the same names, for threads with other IDs (`ids.rs`), and looks at no directory there that has none of
    /// its own files.
    pub fn give(
        &self,
        project: &Project,
        handle: &str,
        work_dir_name: Option<&str>,
        recipe: &Recipe,
    ) -> io::Result<Given> {
        let links = links_of(project).join(handle);
        fs::create_dir_all(&links)?;
        let task_dir = plain_path(&recipe.places.task_dir);
        lead(&links.join("task"), Some(&task_dir))?;
        let work = WorkLink {
            link: plain_path(&links.join("work")),
            target: work_dir_name.and_then(|it| project.work_dir(it)),
        };
        let root = project.root.as_deref().map(plain_path);
        let is_spawn = recipe.mode != LaunchMode::NativeTui;
        let mut variables = vec![("MERIDIAN_CHAT_ID".to_owned(), handle.to_owned())];
        // Python Meridian's plugin, which Mars lays into projects, then does nothing. It would write into that Meridian's home.
        if recipe.harness == HarnessKind::Agy {
            variables.push(("_MERIDIAN_AGY_RUNNER".to_owned(), "1".to_owned()));
        }
        if is_spawn {
            variables.push(("MERIDIAN_SPAWN_ID".to_owned(), handle.to_owned()));
        }
        let paths = [
            (PROJECT_VARIABLE.to_owned(), root),
            (TASK_DIR_VARIABLE.to_owned(), Some(task_dir)),
            (
                WORK_DIR_VARIABLE.to_owned(),
                work.path().map(Path::to_owned),
            ),
        ];
        let contexts = project.contexts().0.into_iter();
        let contexts = contexts.map(|it| (variable_of(&it.name), Some(it.path)));
        for (name, path) in paths.into_iter().chain(contexts) {
            let Some(path) = path else {
                continue;
            };
            let path = path.into_os_string().into_string();
            let path = path.map_err(|_| error(io::ErrorKind::InvalidData, "a path isn't UTF-8"))?;
            variables.push((name, path));
        }
        Ok(Given { work, variables })
    }
}

/// Have the link lead there from now on, or be gone.
fn lead(link: &Path, target: Option<&Path>) -> io::Result<()> {
    if target.is_some_and(|it| platform::is_link(it, link)) {
        return Ok(());
    }
    let Some(target) = target else {
        return remove(link);
    };
    let temporary = link.with_extension("tmp");
    remove(&temporary)?;
    platform::link(target, &temporary)?;
    // Windows puts no directory in the place of another.
    if cfg!(windows) {
        remove(link)?;
    }
    platform::rename(&temporary, link)
}

/// The link alone. It is a directory on Windows.
fn remove(link: &Path) -> io::Result<()> {
    let removed = match cfg!(windows) {
        true => fs::remove_dir(link),
        false => fs::remove_file(link),
    };
    match removed {
        Err(problem) if problem.kind() != io::ErrorKind::NotFound => Err(problem),
        _ => Ok(()),
    }
}
