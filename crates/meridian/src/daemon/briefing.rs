//! What an agent is told of Meridian, and what it is given to go by. **All of that text is here**, but for what comes with a fork
//! (`fork.rs`) or a handoff (`from.rs`).
//!
//! **It names only commands that this program has**, by the name `meridian`, which its shell finds first. Each agent reads it in each
//! session, so a line has to change what some agent does.
//!
//! **What differs between two spawns of one agent goes in the first message** ([`opening`]), or they wouldn't share their prompt cache. The
//! rest ([`instructions`]) is made once for a conversation and kept in `inputs/`.

use super::context::ContextFolder;
use super::launch::Profile;
use super::settings::Project;
use super::state::Recipe;
use crate::limits::{Caller, PROJECT_VARIABLE};
use crate::places::Places;
use crate::platform;
use crate::skills::SKILLS;
use crate::transport::error;
use crate::works::{Item, Works, remove, set_link};
use meridian_engine::adapter::HarnessKind;
use meridian_engine::{LaunchMode, plain_path};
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
    parts.push(about_meridian(profile, recipe.limits.may_spawn));
    parts.push(where_it_works(recipe));
    parts.extend(folders(&project.contexts().0));
    if recipe.limits.may_spawn {
        parts.push(spawns(recipe.subagents.as_deref().unwrap_or_default()));
    }
    parts.join("\n\n")
}

fn about_meridian(profile: Option<&Profile>, is_lead: bool) -> String {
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
- `meridian live` lists the other sessions in this project, and `meridian message <id> \"<text>\"` sends one a message.
- Meridian has guides, which you read with `meridian skills <name>`:";
    let guides = SKILLS.iter().filter(|it| is_lead || !it.for_leads);
    text.extend(guides.map(|it| format!("\n  - `{}` {}", it.name, it.when)));
    let skills = profile.map(Profile::skill_directories).unwrap_or_default();
    if !skills.is_empty() {
        let skills = skills.iter();
        let skills: Vec<_> = skills.map(|it| shown(&it.join("<skill>"))).collect();
        text += &format!(
            "
- The files that a skill names, such as `resources/`, are in {}.",
            skills.join(" or ")
        );
    }
    text
}

/// A spawn's first message names the directory, and a chat's agent gets no first message.
fn where_it_works(recipe: &Recipe) -> String {
    // Also of one that is gone: the text stays the same, and with it the cache. `place_notice` says the rest.
    let Places { task_dir, cwd, .. } = &recipe.places;
    let is_chat = recipe.mode == LaunchMode::NativeTui;
    let named = match is_chat {
        true => shown(task_dir),
        false => format!("named in your first message, and `${TASK_DIR_VARIABLE}` holds it"),
    };
    let mut text = format!(
        "# Where you work

Your task directory is {named}. What you read, change, build, test and commit is there, unless your task names another place."
    );
    // A spawn's first message names it.
    if is_chat {
        text += &format!(
            " Notes of the work go to `${WORK_DIR_VARIABLE}`, the directory of your work item, if that is set."
        );
    }
    if !is_chat || task_dir != cwd {
        text += &match is_chat {
            true => format!(
                " Your shell and tools start elsewhere, in {}. So:",
                shown(cwd)
            ),
            false => " Your shell and tools may start in another directory. If they do:".to_owned(),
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
{each}"
        )
    })
}

fn spawns(agents: &[String]) -> String {
    let who = match agents {
        [] => "`meridian spawn subagents` lists the agents, what each is for, and its models."
            .to_owned(),
        _ => format!(
            "Your profile names: {}. `meridian spawn subagents` says what each is for, and which model to pick when.",
            agents.join(", ")
        ),
    };
    format!(
        "# Spawns

Unless `meridian standing` says you can't spawn, start another agent with its task in a file:

    meridian spawn --bg --agent <agent> --desc \"<three to five words>\" --prompt-file <file>

- {who} `meridian spawn -h` has the other options, among them `--model`, `--task-dir`, `--from` for an account of another session's work, \
         and `--fork` for a copy of a conversation.
- Write that file with your file tool or a quoted heredoc, or your shell may run parts of the text.
- It works while you do. With nothing else to do, end your turn. Its report wakes you or comes with the user's next prompt. Only if you need \
         the report in this turn, run `meridian spawn wait <id>`, and read its whole output."
    )
}

/// What a spawn is told ahead of its task. A fork or a takeover replaces what the previous assignment said.
pub fn opening(handle: &str, caller: &Caller, given: &Given, places: &Places) -> String {
    let (who, whose) = match caller.parent_name() {
        None => ("Your user".to_owned(), "your user"),
        Some(_) => (format!("{}, another agent,", caller.name()), "it"),
    };
    let mut text = format!(
        "[Meridian] You are {handle}, a spawn. {who} started you on this task and gets your last message as your report. \
         Say in it what you did and decided, which files changed, what you checked and what came out, and what is left open. \
         Your newest message is the report, so if woken again restate what still holds, and never send your report by `meridian message`."
    );
    if let Some(reply) = caller.reply() {
        text += &format!(" Before that ask {whose} only for what you can't go on without: {reply}");
    }
    if places.task_dir_gone {
        text += &format!("\n- {}", gone(places));
    } else {
        text += &format!("\n- Your task directory: {}", shown(&places.task_dir));
    }
    if places.works_in() != places.cwd {
        text += &format!(". Your shell starts elsewhere, in {}", shown(&places.cwd));
    }
    if let Some(work) = given.links.work() {
        text += &format!("\n- {}", work_directory(work));
    } else {
        text += "\n- No work directory is available for this task.";
    }
    text
}

fn gone(places: &Places) -> String {
    let (task_dir, cwd) = (shown(&places.task_dir), shown(&places.cwd));
    format!(
        "Your task directory {task_dir} is gone. You work in {cwd} now, and `${TASK_DIR_VARIABLE}` holds that. Others use that directory \
         too, and it may be another repository than the one you worked in. You can answer from there. Before you change a file, make a \
         worktree of the right repository, and change it there. Each start tells you this while your task directory is gone."
    )
}

/// For an agent that goes on, at each start while its task directory is gone.
pub fn place_notice(places: &Places) -> Option<String> {
    let is_gone = places.task_dir_gone;
    is_gone.then(|| format!("[Meridian] {}", gone(places)))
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
    pub links: Links,
    /// For its environment. **No other variable of Meridian's tells an agent something**, and none of these is a secret.
    pub variables: Vec<(String, String)>,
    /// Why an inherited work item has no directory.
    pub warning: Option<String>,
}

/// A session can change work items. Never leave the old link pointing at another item after the journal
/// changes, or publish the new one before it does. A kill between the two leaves no link until the next start.
pub struct Links {
    link: PathBuf,
    /// What the work link(s) are to lead to.
    item: Option<(Works, Item)>,
    /// Links that the transcript of an imported Python session names: `(work, (task, task_dir))`.
    old: Option<(PathBuf, (PathBuf, PathBuf))>,
    warning: Option<String>,
}

impl Links {
    /// `folder` is the item's. Nothing is on disk before [`publish`](Self::publish).
    pub fn new(
        project: &Project,
        handle: &str,
        old_chat: Option<&str>,
        task_dir: Option<PathBuf>,
        folder: Option<&str>,
    ) -> Self {
        let (item, warning) = match folder {
            None => (None, None),
            Some(folder) => match project.works() {
                Err(why) => (None, Some(format!("no work directory for {folder}: {why}"))),
                Ok(works) => match works.in_folder(folder) {
                    Ok(Some(item)) => (Some((works, item)), None),
                    Ok(None) => (None, None),
                    Err(problem) => (
                        None,
                        Some(format!("no work directory for {folder}: {problem}")),
                    ),
                },
            },
        };
        let old = old_chat.zip(task_dir).map(|(chat, task_dir)| {
            let work = work_link(project, chat);
            let task = work.with_file_name("task");
            (work, (task, task_dir))
        });
        Self {
            link: work_link(project, handle),
            item,
            old,
            warning,
        }
    }

    pub fn work(&self) -> Option<&Path> {
        self.item.as_ref().map(|_| self.link.as_path())
    }

    pub fn publish(&self) -> io::Result<()> {
        let target = self
            .item
            .as_ref()
            .map(|(works, it)| works.link(it))
            .transpose()?;
        set_link(&self.link, target.as_deref())?;
        if let Some((old_work, (old_task, task_dir))) = &self.old {
            set_link(old_work, target.as_deref())?;
            set_link(old_task, Some(task_dir.as_path()))?;
        }
        Ok(())
    }

    pub fn retire_if_changed(&self) -> io::Result<()> {
        let target = self.item.as_ref().map(|(works, it)| works.link_path(it));
        let retire = |at: &Path, wanted: Option<&Path>| {
            if wanted.is_some_and(|it| platform::is_link(it, at)) {
                return Ok(());
            }
            remove(at)
        };
        retire(&self.link, target.as_deref())?;
        if let Some((old_work, (old_task, task_dir))) = &self.old {
            retire(old_work, target.as_deref())?;
            retire(old_task, Some(task_dir.as_path()))?;
        }
        Ok(())
    }
}

/// The directory of all links to what this project's sessions work on.
pub fn links_of(project: &Project) -> PathBuf {
    let of_project = project.home.join("projects").join(&project.id);
    of_project.join("sessions")
}

/// A link to the work item that a thread has now, which stays as it is when that changes.
pub fn work_link(project: &Project, handle: &str) -> PathBuf {
    plain_path(&links_of(project).join(handle).join("work"))
}

/// What the next process of a thread gets. `work_dir_name` is that of its work item. Nothing is on disk before [`Links::publish`].
///
/// Python Meridian makes links of the same name, for threads with other IDs (`ids.rs`), and looks at no directory there that has none of
/// its own files. A session that was its own has the links under `old_chat` too, and both programs point them to the same places.
pub fn give(
    project: &Project,
    handle: &str,
    old_chat: Option<&str>,
    work_dir_name: Option<&str>,
    recipe: &Recipe,
) -> io::Result<Given> {
    let task_dir = plain_path(recipe.places.works_in());
    let links = Links::new(
        project,
        handle,
        old_chat,
        Some(task_dir.clone()),
        work_dir_name,
    );
    let root = project.root.as_deref().map(plain_path);
    let is_spawn = recipe.mode != LaunchMode::NativeTui;
    let mut variables = vec![("MERIDIAN_CHAT_ID".to_owned(), handle.to_owned())];
    if is_spawn {
        variables.push(("MERIDIAN_SPAWN_ID".to_owned(), handle.to_owned()));
    }
    let paths = [
        (PROJECT_VARIABLE.to_owned(), root),
        (TASK_DIR_VARIABLE.to_owned(), Some(task_dir)),
        (
            WORK_DIR_VARIABLE.to_owned(),
            links.work().map(Path::to_owned),
        ),
    ];
    let contexts = project.contexts().0.iter();
    let contexts = contexts.map(|it| (variable_of(&it.name), Some(it.path.clone())));
    for (name, path) in paths.into_iter().chain(contexts) {
        let Some(path) = path else {
            continue;
        };
        let path = path.into_os_string().into_string();
        let path = path.map_err(|_| error(io::ErrorKind::InvalidData, "a path isn't UTF-8"))?;
        variables.push((name, path));
    }
    let warning = links.warning.clone();
    Ok(Given {
        links,
        variables,
        warning,
    })
}
