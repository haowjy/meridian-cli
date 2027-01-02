//! Work items, as they are on disk. **Python Meridian and this program read and write the same ones**, in turn and beside each other:
//! a folder each, in the project's work root or its archive, with the item's state in `__status.json`.
//!
//! **An item is its folder**, which is what threads and `parent` have of it. What it is called is looked up by reading every item's file,
//! so nothing else has to be kept right. It never moves, but for one that Python Meridian had moved to the archive.
//!
//! Python Meridian drops what it can't read, so a write gives every field that it needs, keeps those that nobody here knows, and is
//! refused where the file can't be read. Both take its lock, `work-store.flock`.

use crate::ShimLock;
use crate::clones::{instead_of, synced_clone};
use crate::config::load::is_shared_project;
use crate::files;
use crate::limits::refused;
use crate::machine::Machine;
use crate::places::look_at;
use crate::platform;
use crate::transport::{Home, error, replace, resolved, usual_home};
use crate::wire::{now_ms, utc};
use meridian_engine::plain_path;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread::sleep;
use std::time::{Duration, Instant, UNIX_EPOCH};

const FILE: &str = "__status.json";
const OPEN: &str = "open";
const DONE: &str = "done";
/// As long as Python Meridian's.
const LONGEST_NAME: usize = 64;
/// The form of the file. Only a later one says so.
const VERSION: u64 = 1;

fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

/// A project's work items, and where the links to them are.
#[derive(Debug, Clone)]
pub struct Works {
    /// Neither has to be there yet.
    active: PathBuf,
    archive: PathBuf,
    /// What Meridian keeps of the project.
    of_project: PathBuf,
    is_adhoc: bool,
    project_root: Option<PathBuf>,
    /// Meridian's.
    home: PathBuf,
    /// How long to wait for another program's write.
    patience: Duration,
}

/// Where an item's work is done.
pub enum TaskDir {
    Here(PathBuf),
    /// It names a directory that isn't one here. Says so, and what to do.
    NotHere(String),
}

#[derive(Debug, Clone)]
pub struct Item {
    pub folder: String,
    /// The real one.
    pub path: PathBuf,
    /// It lies in the archive, where Python Meridian calls everything done.
    is_archived: bool,
    /// Links to it beside it. They find it too.
    links: Vec<String>,
    /// As the file has them, and empty without one: a folder alone is an item too.
    fields: Map<String, Value>,
}

/// The one of these that an item is part of, as [`Works::in_folder`] finds it.
pub fn whole_of<'a>(items: &'a [Item], item: &Item) -> Option<&'a Item> {
    let parent = item.parent()?;
    let by_folder = items.iter().find(|it| it.folder == parent);
    by_folder.or_else(|| items.iter().find(|it| it.names().any(|it| it == parent)))
}

/// What a new item is made with, and one that is there gets where it has none.
#[derive(Debug, Clone, Default)]
pub struct New {
    pub goal: Option<String>,
    pub description: Option<String>,
    pub parent: Option<String>,
    pub task_dir: Option<PathBuf>,
}

/// What is to be another from now on. The outer `None` leaves it as it is.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    /// `done` finishes it, and any other opens it again.
    pub status: Option<String>,
    pub goal: Option<String>,
    pub description: Option<String>,
    /// By folder or name.
    pub parent: Option<Option<String>>,
    pub task_dir: Option<Option<PathBuf>>,
}

pub struct Started {
    pub item: Item,
    pub is_new: bool,
    /// It was done, and is open again.
    pub is_reopened: bool,
    /// What it had already, and so wasn't given.
    pub kept: Vec<&'static str>,
}

/// As it may be a folder's name. Empty where nothing of the text can be.
pub fn slug(text: &str) -> String {
    let mut slug = String::new();
    for letter in text.trim().chars().flat_map(char::to_lowercase) {
        match letter {
            'a'..='z' | '0'..='9' => slug.push(letter),
            _ if slug.ends_with('-') => {}
            '-' | '_' => slug.push('-'),
            _ if letter.is_whitespace() => slug.push('-'),
            _ => {}
        }
    }
    let slug = slug.trim_matches('-');
    let end = slug.len().min(LONGEST_NAME);
    slug[..end].trim_end_matches('-').to_owned()
}

/// A name for a new item, or a new one for an old.
pub fn new_name(text: &str) -> io::Result<String> {
    if text.contains(['/', '\\']) {
        return Err(invalid(format!(
            "{text:?} looks like a path, not a work item name"
        )));
    }
    match slug(text) {
        name if name.is_empty() => Err(invalid(format!(
            "{text:?} can't name a work item: it needs a letter or a digit"
        ))),
        // Python Meridian's word for the one that a session is in.
        name if name == "current" => Err(invalid("no work item can be called `current`")),
        name => Ok(name),
    }
}

impl Item {
    fn text(&self, field: &str) -> Option<&str> {
        let text = self.fields.get(field)?.as_str()?;
        (!text.trim().is_empty()).then_some(text)
    }

    /// Every name it has had, the one it has now first. Its folder's always counts. **A renamed item's file has the name of its folder
    /// too**, so where it hasn't, Python Meridian renamed it since, by moving the folder.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let names = self.fields.get("names").and_then(Value::as_array);
        let names = names.into_iter().flatten().filter_map(Value::as_str);
        let is_moved = !names.clone().any(|it| it == self.folder);
        let moved = is_moved.then_some(&*self.folder);
        let links = self.links.iter().map(String::as_str);
        moved.into_iter().chain(names).chain(links)
    }

    pub fn name(&self) -> &str {
        self.names().next().expect("its folder has one")
    }

    pub fn is_done(&self) -> bool {
        self.is_archived || self.text("status") == Some(DONE)
    }

    pub fn status(&self) -> &str {
        match self.is_done() {
            true => DONE,
            false => self.text("status").unwrap_or(OPEN),
        }
    }

    pub fn goal(&self) -> Option<&str> {
        self.text("goal")
    }

    pub fn description(&self) -> Option<&str> {
        self.text("description")
    }

    pub fn archived_at(&self) -> Option<&str> {
        self.text("archived_at")
    }

    /// The folder of the item that this one is part of.
    pub fn parent(&self) -> Option<&str> {
        self.text("parent")
    }

    pub fn created_at(&self) -> String {
        let of_folder = || {
            let changed = fs::metadata(&self.path).and_then(|it| it.modified()).ok()?;
            let since = changed.duration_since(UNIX_EPOCH).ok()?;
            Some(utc(since.as_millis() as u64))
        };
        let own = self.text("created_at").map(str::to_owned);
        own.or_else(of_folder).unwrap_or_default()
    }

    fn set(&mut self, field: &str, value: impl Into<Value>) {
        self.fields.insert(field.to_owned(), value.into());
    }

    /// Whether Python Meridian takes what is in the file, with what it needs added where that is missing. **It makes up what it can't
    /// read**, so a file like that is left for a person.
    fn complete(&mut self) -> io::Result<()> {
        let path = self.path.join(FILE);
        let problem = |what: String| {
            let problem = format!("{} {what}", plain_path(&path).display());
            error(io::ErrorKind::InvalidData, problem)
        };
        if let Some(version) = self.fields.get("v")
            && version.as_u64().is_none_or(|it| it > VERSION)
        {
            return Err(problem(
                "was written by a newer Meridian; upgrade this one".to_owned(),
            ));
        }
        let status = self.status().to_owned();
        let needed = [
            ("status", json!(status), false),
            ("description", json!(""), false),
            ("goal", Value::Null, true),
            ("created_at", json!(self.created_at()), false),
            ("archived_at", Value::Null, true),
            ("task_dir", Value::Null, true),
        ];
        for (field, default, may_be_null) in needed {
            let value = self.fields.entry(field).or_insert(default.clone());
            match value {
                Value::String(text) if !text.is_empty() || field == "description" => {}
                Value::String(_) | Value::Null if !may_be_null => *value = default,
                Value::String(_) | Value::Null => {}
                _ => {
                    return Err(problem(format!(
                        "has a `{field}` that is no text, so it isn't changed. Correct it by hand"
                    )));
                }
            }
        }
        let worktree = self.fields.entry("worktree").or_insert(Value::Null);
        if worktree.is_null() {
            *worktree = json!({"path": null, "branch": null, "repo_path": null, "name": null, "pending": false, "managed": false});
        }
        match worktree.is_object() {
            true => Ok(()),
            false => Err(problem(
                "has a `worktree` that is no object, so it isn't changed. Correct it by hand"
                    .to_owned(),
            )),
        }
    }
}

/// In the order that Python Meridian writes them in, as the file may be in a repository.
struct InOrder<'a>(&'a Map<String, Value>, &'a [&'a str]);

const ORDER: &[&str] = &[
    "status",
    "description",
    "goal",
    "created_at",
    "archived_at",
    "task_dir",
    "task_dir_machine",
    "worktree",
];
const WORKTREE_ORDER: &[&str] = &[
    "path",
    "path_machine",
    "branch",
    "repo_path",
    "repo_path_machine",
    "name",
    "pending",
    "managed",
];

#[derive(Serialize)]
#[serde(untagged)]
enum Written<'a> {
    Worktree(InOrder<'a>),
    Other(&'a Value),
}

impl Serialize for InOrder<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(fields, order) = self;
        let place = |name: &String| order.iter().position(|it| it == name);
        let mut fields: Vec<_> = fields.iter().collect();
        fields.sort_by_key(|(name, _)| place(name).unwrap_or(order.len()));
        serializer.collect_map(fields.into_iter().map(|(name, value)| match value {
            Value::Object(inner) if name == "worktree" => {
                (name, Written::Worktree(InOrder(inner, WORKTREE_ORDER)))
            }
            value => (name, Written::Other(value)),
        }))
    }
}

impl Works {
    /// Where new ones are made, and where Python Meridian puts done ones.
    pub fn into_roots(self) -> (PathBuf, PathBuf) {
        (self.active, self.archive)
    }

    /// `home` is Meridian's, and the two roots are where the project's `[context.work]` leads.
    pub fn new(
        home: &Path,
        project_id: &str,
        project_root: Option<&Path>,
        (active, archive): (PathBuf, PathBuf),
        patience: Duration,
    ) -> Self {
        let real = |it: PathBuf| resolved(&it).unwrap_or(it);
        Self {
            active: real(active),
            archive: real(archive),
            of_project: home.join("projects").join(project_id),
            is_adhoc: !is_shared_project(project_id),
            project_root: project_root.map(Path::to_owned),
            home: real(home.to_owned()),
            patience,
        }
    }

    /// Each with whether it is the archive.
    fn roots(&self) -> [(&Path, bool); 2] {
        [(&self.active, false), (&self.archive, true)]
    }

    /// One entry of a root, which is a real path: of hundreds of items each is then found with a look or two. `None` where that is no item.
    fn entry(root: &Path, is_archived: bool, name: &str) -> io::Result<Option<Item>> {
        let named = root.join(name);
        let wrong = |problem: String| {
            let problem = format!("{}: {problem}", plain_path(&named.join(FILE)).display());
            error(io::ErrorKind::InvalidData, problem)
        };
        let path = match named.symlink_metadata() {
            Ok(it) if it.is_dir() => Ok(named.clone()),
            // Whoever links one in means it to be one.
            Ok(it) if it.is_symlink() => named.canonicalize(),
            _ => return Ok(None),
        };
        let path = match path {
            Ok(path) if path.is_dir() => path,
            Ok(_) => return Ok(None),
            Err(problem) => {
                return Err(wrong(format!(
                    "its folder is a link that leads nowhere ({problem})"
                )));
            }
        };
        let fields = match files::read_in(&path, &path.join(FILE)) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|problem| wrong(format!("it has to be corrected by hand ({problem})")))?,
            // Python Meridian has such items too, and one is left when a start is killed halfway.
            Err(problem) if problem.kind() == io::ErrorKind::NotFound => {
                if slug(name) != name {
                    return Ok(None);
                }
                Map::new()
            }
            Err(problem) => return Err(wrong(problem.to_string())),
        };
        Ok(Some(Item {
            folder: name.to_owned(),
            path,
            is_archived,
            links: Vec::new(),
            fields,
        }))
    }

    /// All of them, done ones too, and what is wrong with those that can't be read. One that is reached twice is there once.
    pub fn all(&self) -> (Vec<Item>, Vec<String>) {
        let (items, problems) = self.read();
        (items, problems.into_iter().map(|it| it.1).collect())
    }

    /// The same, and each problem has the folder that it is of, if it is of one.
    fn read(&self) -> (Vec<Item>, Vec<(String, String)>) {
        let (mut items, mut problems) = (Vec::<Item>::new(), Vec::new());
        let mut entries = Vec::new();
        for (root, is_archived) in self.roots() {
            let real = root.canonicalize();
            match real.and_then(|it| Ok((fs::read_dir(&it)?, Rc::new(it)))) {
                Ok((found, root)) => {
                    let found = found.flatten();
                    entries.extend(found.map(|it| (Rc::clone(&root), is_archived, it)));
                }
                Err(problem) if problem.kind() == io::ErrorKind::NotFound => {}
                Err(problem) => {
                    let problem = format!("{}: {problem}", plain_path(root).display());
                    problems.push((String::new(), problem));
                }
            }
        }
        // Its own place says more of it than a link does.
        let is_link = |it: &fs::DirEntry| it.file_type().is_ok_and(|it| it.is_symlink());
        entries.sort_by_key(|(.., it)| (is_link(it), it.file_name()));
        for (root, is_archived, entry) in entries {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            match Self::entry(&root, is_archived, name) {
                Ok(None) => {}
                Ok(Some(item)) => match items.iter_mut().find(|it| it.path == item.path) {
                    Some(known) => known.links.push(item.folder),
                    None => items.push(item),
                },
                Err(problem) => problems.push((name.to_owned(), problem.to_string())),
            }
        }
        (items, problems)
    }

    /// The item in a folder directly, without scanning all items.
    pub fn at_folder(&self, folder: &str) -> io::Result<Option<Item>> {
        // Threads have names that nobody checked.
        if Path::new(folder).file_name() == Some(folder.as_ref()) {
            for (root, is_archived) in self.roots() {
                let Ok(root) = root.canonicalize() else {
                    continue;
                };
                if let Some(item) = Self::entry(&root, is_archived, folder)? {
                    return Ok(Some(item));
                }
            }
        }
        Ok(None)
    }

    /// The item in a folder, as a thread or a `parent` names it. Python Meridian renames folders, and then a name leads there.
    pub fn in_folder(&self, folder: &str) -> io::Result<Option<Item>> {
        if let Some(item) = self.at_folder(folder)? {
            return Ok(Some(item));
        }
        self.find(folder)
    }

    /// By its folder, by any name that it has had, or by the path of its folder. **Whoever names an item has it found here.**
    pub fn find(&self, word: &str) -> io::Result<Option<Item>> {
        let path = Some(word).filter(|it| it.contains(std::path::is_separator));
        let path = path.and_then(|it| Path::new(it).canonicalize().ok());
        let split = path
            .as_ref()
            .and_then(|it| it.parent().zip(it.file_name()?.to_str()));
        if let Some((above, folder)) = split {
            for (root, is_archived) in self.roots() {
                if root.canonicalize().is_ok_and(|it| it == above) {
                    return Self::entry(above, is_archived, folder);
                }
            }
        }
        let (mut items, problems) = self.read();
        if let Some(at) = items.iter().position(|it| Some(&it.path) == path.as_ref()) {
            return Ok(Some(items.swap_remove(at)));
        }
        let slug = slug(word);
        for name in [word, &slug] {
            let is_it = |it: &Item| it.names().any(|it| it == name);
            let (mut found, others): (Vec<_>, Vec<_>) = items.into_iter().partition(is_it);
            items = others;
            if found.len() > 1 {
                let paths = found
                    .iter()
                    .map(|it| format!("\n  {}", plain_path(&it.path).display()));
                return Err(invalid(format!(
                    "{} work items are called {name}. Give the path of the one you mean:{}",
                    found.len(),
                    paths.collect::<String>()
                )));
            }
            if let Some(item) = found.pop() {
                return Ok(Some(item));
            }
            // Nothing is made in the place of one that can't be read.
            if let Some((_, problem)) = problems.iter().find(|(folder, _)| folder == name) {
                return Err(error(io::ErrorKind::InvalidData, problem.clone()));
            }
        }
        Ok(None)
    }

    /// One that has to be there.
    pub fn get(&self, word: &str) -> io::Result<Item> {
        self.find(word)?.ok_or_else(|| {
            let problem = format!(
                "there is no work item {word}. `work list --all` lists them, and `work start {word}` makes one"
            );
            error(io::ErrorKind::NotFound, problem)
        })
    }

    /// Its directory, where that is one on this machine. The file may come from another one.
    pub fn task_dir(&self, item: &Item) -> Option<TaskDir> {
        let path = item.text("task_dir")?;
        let record = item.fields.get("task_dir_machine");
        let of_record = |field: &str| record.and_then(|it| it[field].as_str());
        let name = item.name();
        let set = format!("`work task-dir {name} <directory>` names one");
        let not_here = |why: String| {
            Some(TaskDir::NotHere(format!(
                "the task directory of work item {name}, {path}, {why}. {set}"
            )))
        };
        if record.is_some_and(Value::is_object) {
            if of_record("path") != Some(path) {
                return not_here("was set by a build that didn't say on which machine".to_owned());
            }
            if !self.is_this_machine(of_record("id").unwrap_or_default()) {
                let machine = of_record("name").unwrap_or("another machine");
                return not_here(format!("is on {machine}"));
            }
        }
        match look_at(Path::new(path)) {
            Ok(_) => Some(TaskDir::Here(PathBuf::from(path))),
            Err(_) => not_here("can't be found".to_owned()),
        }
    }

    /// By either home's word for it, until they are one.
    fn is_this_machine(&self, id: &str) -> bool {
        let homes = std::iter::once(self.home.clone()).chain(usual_home());
        let mut homes = homes.filter_map(|it| Machine::read(&Home::find(&it).ok()?).ok()?);
        homes.any(|it| it.id == id)
    }

    fn turn(&self) -> io::Result<ShimLock> {
        fs::create_dir_all(&self.of_project)?;
        self.write_origin()?;
        let path = self.of_project.join("work-store.flock");
        let begun = Instant::now();
        loop {
            if let Some(turn) = ShimLock::try_acquire_first_byte(&path)? {
                return Ok(turn);
            }
            if begun.elapsed() > self.patience {
                let problem = format!(
                    "another program is changing this project's work items: it holds {}. Try again",
                    path.display()
                );
                return Err(error(io::ErrorKind::TimedOut, problem));
            }
            sleep(Duration::from_millis(10));
        }
    }

    /// Python Meridian's `doctor --prune` treats an ad-hoc project without `origin.json` as gone and deletes its items.
    fn write_origin(&self) -> io::Result<()> {
        let Some(root) = self.project_root.as_deref().filter(|_| self.is_adhoc) else {
            return Ok(());
        };
        let path = self.of_project.join("origin.json");
        if path.exists() {
            return Ok(());
        }
        let root = plain_path(root).to_string_lossy().replace('\\', "/");
        let text = serde_json::to_vec(&json!({"path": root, "created_at": utc(now_ms())}))?;
        replace(&path, &text)
    }

    /// Until this program's home is the usual one, the two have a lock each, so nobody would be kept from writing at the same time.
    fn must_be_ours(&self, path: &Path) -> io::Result<()> {
        let path = resolved(path).unwrap_or_else(|_| path.to_owned());
        let usual = usual_home().and_then(|it| resolved(&it).ok());
        match usual.filter(|it| *it != self.home && path.starts_with(it)) {
            None => Ok(()),
            Some(usual) => Err(refused(format!(
                "{} belongs to your own Meridian, in {}, which alone changes work items there. Nothing was changed",
                plain_path(&path).display(),
                plain_path(&usual).display()
            ))),
        }
    }

    /// While it is this program's turn.
    fn write(&self, item: &mut Item) -> io::Result<()> {
        self.must_be_ours(&item.path)?;
        item.complete()?;
        let mut text = serde_json::to_vec_pretty(&InOrder(&item.fields, ORDER))?;
        text.push(b'\n');
        let path = item.path.join(FILE);
        replace(&path, &text)?;
        self.set_links(item)
    }

    /// The links by which sessions of both programs reach an item, and where each is to lead. Python Meridian makes them for no other
    /// folder.
    fn links(&self, item: &Item) -> Option<[(PathBuf, Option<PathBuf>); 2]> {
        if slug(&item.folder) != item.folder {
            return None;
        }
        let links = self.of_project.join("work-items").join(&item.folder);
        let task = match self.task_dir(item) {
            Some(TaskDir::Here(path)) => Some(path),
            _ => self.project_root.as_deref().map(plain_path),
        };
        Some([
            (links.join("work"), Some(plain_path(&item.path))),
            (links.join("task"), task),
        ])
    }

    fn set_links(&self, item: &Item) -> io::Result<()> {
        let links = self.links(item).into_iter().flatten();
        links
            .into_iter()
            .try_for_each(|(link, target)| set_link(&link, target.as_deref()))
    }

    /// What a session's link is to lead to, which goes on to mean the item when either program moves it.
    pub fn link_path(&self, item: &Item) -> PathBuf {
        let links = self.links(item);
        links.map_or_else(|| plain_path(&item.path), |[(work, _), _]| work)
    }

    /// The same, and it is there.
    pub fn link(&self, item: &Item) -> io::Result<PathBuf> {
        let links = self.links(item).into_iter().flatten();
        let is_right = |(link, target): &(PathBuf, Option<PathBuf>)| match target {
            Some(target) => platform::is_link(target, link),
            None => !link.is_symlink(),
        };
        if !links.collect::<Vec<_>>().iter().all(is_right) {
            let _turn = self.turn()?;
            self.set_links(item)?;
        }
        Ok(self.link_path(item))
    }

    /// One that is done is open again, where Python Meridian looks for such.
    fn reopen(&self, item: &mut Item) -> io::Result<()> {
        item.set("status", OPEN);
        item.set("archived_at", Value::Null);
        if !item.is_archived {
            return Ok(());
        }
        let (from, to) = (
            self.archive.join(&item.folder),
            self.active.join(&item.folder),
        );
        self.must_be_ours(&self.active)?;
        if fs::symlink_metadata(&to).is_ok() {
            return Err(invalid(format!(
                "{} can't go back to {}, where there is something already. Move one of the two away",
                plain_path(&from).display(),
                plain_path(&to).display()
            )));
        }
        // Killed between the two, it is still done, and this can be asked for again.
        self.write(item)?;
        fs::create_dir_all(&self.active)?;
        match fs::read_link(&from) {
            Ok(_) => {
                platform::link(&item.path, &to)?;
                remove(&from)?;
            }
            Err(_) => {
                platform::rename(&from, &to)?;
                item.path = to.canonicalize()?;
            }
        }
        item.is_archived = false;
        Ok(())
    }

    fn finish(item: &mut Item) {
        item.set("status", DONE);
        if item.archived_at().is_none() {
            item.set("archived_at", utc(now_ms()));
        }
        if let Some(Value::Object(worktree)) = item.fields.get_mut("worktree") {
            worktree.insert("pending".to_owned(), false.into());
        }
    }

    /// It has to be one here, and nothing that Meridian changes by itself.
    pub fn usable(&self, directory: &Path) -> io::Result<PathBuf> {
        let real = look_at(directory).map_err(invalid)?;
        match synced_clone(&self.home, &real) {
            Some(clone) => Err(refused(instead_of(&clone))),
            None => Ok(plain_path(&real)),
        }
    }

    fn set_task_dir(&self, item: &mut Item, directory: Option<&Path>) -> io::Result<()> {
        item.fields.remove("task_dir_machine");
        let Some(directory) = directory else {
            item.set("task_dir", Value::Null);
            return Ok(());
        };
        let path = self.usable(directory)?;
        let path = path.to_str().ok_or_else(|| invalid("a path isn't UTF-8"))?;
        let machine = Machine::read_or_create(&Home::find(&self.home)?)?;
        let record =
            json!({"id": machine.id, "name": machine.name, "path": path, "task_dir": path});
        item.set("task_dir", path);
        item.set("task_dir_machine", record);
        Ok(())
    }

    fn set_parent(&self, item: &mut Item, parent: Option<&str>) -> io::Result<()> {
        let Some(parent) = parent else {
            item.fields.remove("parent");
            return Ok(());
        };
        let parent = self.get(parent)?;
        let (mut above, mut seen) = (Some(parent.clone()), Vec::new());
        while let Some(it) = above {
            if it.path == item.path {
                let (name, parent) = (item.name(), parent.name());
                return Err(invalid(match seen.is_empty() {
                    true => format!("{name} can't be part of itself"),
                    false => format!("{parent} is part of {name}, so {name} can't be part of it"),
                }));
            }
            seen.push(it.folder.clone());
            let next = it.parent().filter(|it| !seen.iter().any(|seen| seen == it));
            above = next.map(|it| self.in_folder(it)).transpose()?.flatten();
        }
        item.set("parent", parent.folder);
        Ok(())
    }

    /// The item of this name, which is made where there is none.
    pub fn start(&self, text: &str, new: &New) -> io::Result<Started> {
        let _turn = self.turn()?;
        let found = self.find(text)?;
        let is_new = found.is_none();
        let mut item = match found {
            Some(item) => item,
            None => {
                let folder = new_name(text)?;
                self.must_be_ours(&self.active)?;
                fs::create_dir_all(&self.active)?;
                let path = self.active.canonicalize()?.join(&folder);
                Item {
                    folder,
                    path,
                    is_archived: false,
                    links: Vec::new(),
                    fields: Map::new(),
                }
            }
        };
        let (had, mut kept) = (item.fields.clone(), Vec::new());
        for (field, value) in [("goal", &new.goal), ("description", &new.description)] {
            let own = item.text(field);
            match value {
                Some(value) if own.is_some_and(|it| it != value) => kept.push(field),
                Some(value) if own.is_none() => item.set(field, value.as_str()),
                _ => {}
            }
        }
        if new.parent.is_some() {
            self.set_parent(&mut item, new.parent.as_deref())?;
        }
        if new.task_dir.is_some() {
            self.set_task_dir(&mut item, new.task_dir.as_deref())?;
        }
        let is_reopened = item.is_done();
        if is_new {
            item.set("created_at", utc(now_ms()));
            fs::create_dir(&item.path)?;
        }
        if is_reopened {
            self.reopen(&mut item)?;
        }
        if item.fields != had || had.is_empty() {
            self.write(&mut item)?;
        }
        Ok(Started {
            item,
            is_new,
            is_reopened,
            kept,
        })
    }

    pub fn update(&self, word: &str, changes: &Changes) -> io::Result<Item> {
        let _turn = self.turn()?;
        let mut item = self.get(word)?;
        for (field, value) in [
            ("goal", &changes.goal),
            ("description", &changes.description),
        ] {
            match value {
                Some(text) if text.trim().is_empty() && field == "goal" => {
                    item.set(field, Value::Null);
                }
                Some(text) => item.set(field, text.as_str()),
                None => {}
            }
        }
        if let Some(parent) = &changes.parent {
            self.set_parent(&mut item, parent.as_deref())?;
        }
        if let Some(directory) = &changes.task_dir {
            self.set_task_dir(&mut item, directory.as_deref())?;
        }
        match changes.status.as_deref().map(str::trim) {
            Some("") => return Err(invalid("a status is a few words, or `done`")),
            Some(DONE) => Self::finish(&mut item),
            Some(status) => {
                if item.is_done() {
                    self.reopen(&mut item)?;
                }
                item.set("status", status);
            }
            None => {}
        }
        self.write(&mut item)?;
        Ok(item)
    }

    /// Its folder stays, so nothing that works there is disturbed, and its old names go on finding it.
    pub fn rename(&self, word: &str, text: &str) -> io::Result<Item> {
        let _turn = self.turn()?;
        let mut item = self.get(word)?;
        let name = new_name(text)?;
        if let Some(other) = self.find(&name)?.filter(|it| it.path != item.path) {
            return Err(invalid(format!(
                "work item {} has or had the name {name}. Take another",
                other.name()
            )));
        }
        let mut names = vec![name];
        for old in item.names() {
            if !names.iter().any(|it| it == old) {
                names.push(old.to_owned());
            }
        }
        item.set("names", names);
        self.write(&mut item)?;
        Ok(item)
    }
}

/// Have the link lead there from now on, or be gone.
pub fn set_link(link: &Path, target: Option<&Path>) -> io::Result<()> {
    if target.is_some_and(|it| platform::is_link(it, link)) {
        return Ok(());
    }
    let Some(target) = target else {
        return remove(link);
    };
    if let Some(directory) = link.parent() {
        fs::create_dir_all(directory)?;
    }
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
pub fn remove(link: &Path) -> io::Result<()> {
    let removed = match cfg!(windows) {
        true => fs::remove_dir(link),
        false => fs::remove_file(link),
    };
    match removed {
        Err(problem) if problem.kind() != io::ErrorKind::NotFound => Err(problem),
        _ => Ok(()),
    }
}
