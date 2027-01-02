//! Where the caller is and what it goes by: `context`, `task-dir`, `scratch` and `standing`. The daemon says which project and session
//! that is, and the files are read and made in this process, as whoever runs it may.

use super::args::{Args, absolute, here};
use super::{Action, Common, DONE, Entry, Reply, action, done};
use crate::client::{Client, program, unexpected};
use crate::listing::{self, StandingFile, StandingOrders, WorkItem, shown_path, with_warnings};
use meridian::files;
use meridian::transport::{Home, error, temporary_directory};
use meridian::wire::{CallerContext, ClientRequest, ClientResponse, PlaceChange};
use meridian::works::{Item, Works, whole_of};
use meridian_engine::plain_path;
use serde_json::json;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const COMMANDS: &[Entry] = &[
    Entry {
        name: "context",
        summary: "show this project's folders and your work item",
        usage: "\
usage:
  meridian-next context [<name>] [--verbose]

  The project, its context folders, and the work item and task directory of this session.
  With a name (or --name <name>), only that folder's path: work (your work item's directory), work.root, work.archive, kb,
  or any [context.<name>] of the project.",
        parse: parse_context,
    },
    Entry {
        name: "task-dir",
        summary: "show or set where your spawns work",
        usage: "\
usage:
  meridian-next task-dir
  meridian-next task-dir set <directory>
  meridian-next task-dir clear

  Print where a spawn of this session works unless you name a directory: the one you set, else your work item's (`work
  task-dir`), else the one this session works in. Setting it doesn't move this session.",
        parse: parse_task_dir,
    },
    Entry {
        name: "scratch",
        summary: "make a folder for throwaway files",
        usage: "\
usage:
  meridian-next scratch

  Print a private temporary folder of this work item, or of this session without one, and make it if it is missing. The
  system may empty it: keep notes in `work path`.",
        parse: parse_scratch,
    },
    Entry {
        name: "standing",
        summary: "show standing orders and current work item",
        usage: "\
usage:
  meridian-next standing [--work <name>]

  Print standing orders for agents in this project and the goal/status of your work item (or --work).",
        parse: parse_standing,
    },
];

/// Another program's write takes an instant. One that takes longer hangs.
const PATIENCE: Duration = Duration::from_secs(10);

/// What the caller goes by, and its project's work items.
pub struct Here {
    pub context: CallerContext,
    home: PathBuf,
    works: Option<Works>,
}

impl Here {
    pub async fn ask(client: &Client, directory: Option<PathBuf>) -> io::Result<Self> {
        let request = ClientRequest::Context {
            project_root: directory.clone(),
        };
        let context = match client.ask(request).await? {
            ClientResponse::Context(context) => context,
            other => return Err(unexpected(&other)),
        };
        let home = Home::from_environment()?.root;
        let root = context.project_root.as_deref();
        let origin = directory.as_deref().or(context.task_dir.as_deref());
        let works = context.work_roots.clone().map(|roots| {
            Works::new(&home, &context.project_id, root, roots, PATIENCE).with_origin(origin)
        });
        Ok(Self {
            context,
            home,
            works,
        })
    }

    pub fn works(&self) -> io::Result<&Works> {
        self.works.as_ref().ok_or_else(|| {
            let why = self.context.problems.join("\n");
            error(
                ErrorKind::NotFound,
                format!("this project's work items can't be reached: {why}"),
            )
        })
    }

    pub fn is_session(&self) -> bool {
        self.handle().is_some()
    }

    pub fn handle(&self) -> Option<&str> {
        let context = &self.context;
        context.spawn_id.as_deref().or(context.chat_id.as_deref())
    }

    /// The caller's own. `None` for one that has none.
    pub fn own_item(&self) -> io::Result<Option<Item>> {
        match &self.context.work {
            Some(folder) => Ok(self.works()?.in_folder(folder)?),
            None => Ok(None),
        }
    }

    /// The one that is named, or the caller's own.
    pub fn item(&self, named: Option<&str>) -> io::Result<Item> {
        match named {
            Some(name) => self.works()?.get(name),
            None => self.must_have_own(),
        }
    }

    pub fn must_have_own(&self) -> io::Result<Item> {
        self.own_item()?
            .ok_or_else(|| error(ErrorKind::NotFound, self.no_item()))
    }

    pub fn no_item(&self) -> String {
        match self.is_session() {
            true => format!(
                "No work item attached; start one with `{} work start <name>`",
                program()
            ),
            false => format!(
                "Meridian started no session here, so there is no work item of its own. Name one: `{} work list` has them",
                program()
            ),
        }
    }

    /// By the session's own link where it is the session's own: that goes on to lead to it.
    pub fn directory_of(&self, item: &Item) -> PathBuf {
        let Some(handle) = self.handle() else {
            return item.path.clone();
        };
        let own = self
            .home
            .join("projects")
            .join(&self.context.project_id)
            .join("sessions")
            .join(handle)
            .join("work");
        match own.canonicalize().is_ok_and(|to| to == item.path) {
            true => plain_path(&own),
            false => item.path.clone(),
        }
    }
}

impl Here {
    pub fn listed(&self, item: &Item) -> WorkItem {
        let works = self.works.as_ref().zip(item.parent());
        let parent = works.map(|(works, it)| match works.in_folder(it) {
            Ok(Some(parent)) => parent.name().to_owned(),
            _ => it.to_owned(),
        });
        WorkItem::new(item, self.directory_of(item), parent)
    }

    pub fn listed_in(&self, item: &Item, all: &[Item]) -> WorkItem {
        let parent = item.parent().map(|it| {
            whole_of(all, item).map_or_else(|| it.to_owned(), |parent| parent.name().to_owned())
        });
        WorkItem::new(item, self.directory_of(item), parent)
    }
}

fn folder_label(name: &str) -> String {
    match name {
        "work" => "work.root".to_owned(),
        other => other.replace(' ', "."),
    }
}

/// Only what the name stands for, for a shell to take.
fn path_called(here: &Here, name: &str) -> io::Result<PathBuf> {
    let folders = &here.context.folders;
    if name == "work" {
        return here.item(None).map(|it| here.directory_of(&it));
    }
    let wanted = match name {
        "work.root" => "work".to_owned(),
        "archive" | "work_archive" | "work.archive" => "work archive".to_owned(),
        name => name.replace('.', " "),
    };
    folders.get(&wanted).cloned().ok_or_else(|| {
        let names = folders.keys().map(|it| folder_label(it));
        let names = names.collect::<Vec<_>>().join(", ");
        let problems = here.context.problems.iter();
        let problems: String = problems.map(|it| format!("\n{it}")).collect();
        let problem = format!("there is no context {name}, but {names}{problems}");
        error(ErrorKind::NotFound, problem)
    })
}

fn parse_context(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let named = args.value("--name")?;
    // All of it is there anyway.
    args.flag("--verbose");
    let words = args.words()?;
    let name = match (named, &words[..]) {
        (name, []) => name,
        (None, [name]) => Some(name.clone()),
        _ => return Err("expected one name at most".to_owned()),
    };
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        if let Some(name) = name {
            let path = path_called(&here, &name)?;
            let text = match json {
                true => json!(path).to_string(),
                false => shown_path(&path),
            };
            return Ok(Reply::new(text, json, DONE));
        }
        let mut problems = here.context.problems.clone();
        let item = match here.own_item() {
            Ok(item) => item,
            Err(problem) => {
                problems.push(problem.to_string());
                None
            }
        };
        let item = item.as_ref();
        let context = &here.context;
        if json {
            let mut told = json!(context);
            let mut folders: serde_json::Map<String, serde_json::Value> = context
                .folders
                .iter()
                .map(|(name, path)| (folder_label(name), json!(path)))
                .collect();
            let active_dir = item.map(|it| here.directory_of(it));
            folders.insert("work".to_owned(), json!(active_dir));
            told["folders"] = serde_json::Value::Object(folders);
            told["work"] = json!(item.map(Item::name));
            told["active_work_dir"] = json!(active_dir);
            told["problems"] = json!(problems);
            return Ok(Reply::new(told.to_string(), json, DONE));
        }
        let mut lines = vec![format!("project_id: {}", context.project_id)];
        let root = context.project_root.as_deref();
        let about = [
            ("project_name", context.project_name.clone()),
            ("project_root", root.map(shown_path)),
            ("session", here.handle().map(str::to_owned)),
            ("agent", context.agent.clone()),
            ("task_dir", context.task_dir.as_deref().map(shown_path)),
        ];
        let about = about.into_iter().filter_map(|(what, it)| Some((what, it?)));
        lines.extend(about.map(|(what, it)| format!("{what}: {it}")));
        lines.push(match item {
            Some(item) => format!(
                "work: {} ({})",
                shown_path(&here.directory_of(item)),
                item.name()
            ),
            None => format!("work: none (`{} work start <name>` makes one)", program()),
        });
        let folders = context.folders.iter();
        lines.extend(
            folders.map(|(name, path)| format!("{}: {}", folder_label(name), shown_path(path))),
        );
        let text = with_warnings(lines.join("\n") + "\n", &problems);
        Ok(Reply::new(text, json, DONE))
    }))
}

fn parse_task_dir(args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let words = args.words()?;
    let words: Vec<_> = words.iter().map(String::as_str).collect();
    let change = match words[..] {
        [] => None,
        ["clear"] => Some(PlaceChange::ClearTaskDir),
        ["set", path] | [path] if path != "set" => Some(PlaceChange::TaskDir(absolute(path)?)),
        _ => return Err("expected set <directory>, clear or nothing".to_owned()),
    };
    Ok(action(async move |client, json| {
        if let Some(change) = change {
            done(client, ClientRequest::ThreadPlace { change }).await?;
        }
        let here = Here::ask(client, directory).await?;
        let context = &here.context;
        if json {
            let told = json!({
                "task_dir": context.task_dir, "spawn_id": context.spawn_id,
                "warning": (!context.problems.is_empty()).then(|| context.problems.join("\n")),
            });
            return Ok(Reply::new(told.to_string(), json, DONE));
        }
        let warnings = super::say_warnings(client, &context.problems, json);
        let path = context.task_dir.as_deref();
        let path = path.ok_or_else(|| {
            error(
                ErrorKind::NotFound,
                "the directory that this session works in isn't there any more. Name one with `task-dir set`",
            )
        })?;
        Ok(Reply::new(warnings + &shown_path(path), json, DONE))
    }))
}

fn parse_scratch(args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let [] = args.positional("nothing more")?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let of = here.context.work.as_deref().or(here.handle());
        let path = temporary_directory(&[&here.context.project_id, of.unwrap_or("no-session")])
            .map_err(|problem| {
                let program = program();
                let problem = format!(
                    "no folder for throwaway files can be made: {problem}. If this command is in a sandbox, allow it to write \
                     there, or ask for it with the `meridian` tool if you have that. Keep notes in `{program} work path`"
                );
                error(ErrorKind::PermissionDenied, problem)
            })?;
        let text = match json {
            true => json!({ "path": path }).to_string(),
            false => shown_path(&path),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}

/// The orders that a project's people have for its agents, as their files have them.
fn orders(here: &Here) -> (Vec<StandingFile>, Vec<String>) {
    let (mut found, mut problems) = (Vec::new(), Vec::new());
    let Some(root) = here.context.folders.get("standing") else {
        return (found, problems);
    };
    let agent = here.context.agent.as_deref();
    let agents = agent.map(|it| ("agent", root.join("agents").join(format!("{it}.md"))));
    for (scope, path) in [("project", root.join("project.md"))]
        .into_iter()
        .chain(agents)
    {
        match read_order(root, &path) {
            Ok(text) if text.trim().is_empty() => {}
            Ok(text) => {
                found.push(StandingFile {
                    scope,
                    store: "standing",
                    path,
                    text,
                });
            }
            Err(problem) if problem.kind() == ErrorKind::NotFound => {}
            Err(problem) => problems.push(format!("{}: {problem}", shown_path(&path))),
        }
    }
    (found, problems)
}

fn read_order(root: &Path, path: &Path) -> io::Result<String> {
    files::read_in(&root.canonicalize()?, path)
}

fn parse_standing(mut args: Args, _: &mut Common) -> Result<Action, String> {
    let directory = here()?;
    let work = args.value("--work")?;
    let [] = args.positional("only options")?;
    Ok(action(async move |client, json| {
        let here = Here::ask(client, directory).await?;
        let (standing, problems) = orders(&here);
        let mut warnings = here.context.problems.clone();
        warnings.extend(problems);
        let item = match &work {
            Some(name) => Some(here.works()?.get(name)?),
            None => here.own_item().unwrap_or_else(|problem| {
                warnings.push(problem.to_string());
                None
            }),
        };
        let context = &here.context;
        let orders = StandingOrders {
            project: context.project_name.clone(),
            project_id: context
                .project_root
                .as_ref()
                .map(|_| context.project_id.clone()),
            agent: context.agent.clone(),
            may_spawn: context.may_spawn,
            spawn_id: context.spawn_id.clone(),
            chat_id: context.chat_id.clone(),
            standing,
            warnings,
            work: item.map(|it| here.listed(&it)),
        };
        let text = match json {
            true => json!(orders).to_string(),
            false => listing::standing(&orders),
        };
        Ok(Reply::new(text, json, DONE))
    }))
}
