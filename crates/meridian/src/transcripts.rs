//! Finds a conversation in what its CLI keeps, and opens it for the reader that the engine has for that CLI. **Nothing here changes what
//! is kept**: it is all the CLI's own, which may be writing it now, so a database is read in one short transaction that keeps nobody from
//! writing. SQLite itself may put its `-shm` and `-wal` beside a database that no program has open, as it can't read one with a WAL without.
//! (`immutable=1` would do without, and read a wrong state as soon as somebody writes.)
//!
//! It all blocks: walking through a store takes some milliseconds, and a database may be busy.

use crate::files;
use crate::stores;
use crate::transport::error;
use meridian_engine::adapter::{HarnessKind, Surroundings, conversations, store_variables};
use meridian_engine::transcript::{
    Builder, Content, Conversations, Database, Kept, Speaker, Step, Summary, ToolCall, head,
    preview, squeezed,
};
use meridian_engine::{HOME_VARIABLE, plain_path};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// A CLI that writes to its database makes nobody wait for longer.
const BUSY: Duration = Duration::from_millis(100);

pub const INCOMPLETE: &str = "Part of this conversation couldn't be read.";

/// Of the text of a message, by its CLI, and then without needless space.
pub struct Readable(pub fn(&str) -> String);

impl Readable {
    pub fn of(&self, text: &str) -> String {
        let text = (self.0)(&text.replace("\r\n", "\n"));
        let mut short = String::with_capacity(text.len());
        let mut breaks = 0;
        for it in text.trim().chars() {
            breaks = if it == '\n' { breaks + 1 } else { 0 };
            if breaks <= 2 {
                short.push(it);
            }
        }
        short
    }
}

/// `verb target`.
pub fn call(tool: &ToolCall, limit: Option<usize>) -> String {
    let about = match limit {
        Some(limit) => preview(&tool.body, limit),
        None => squeezed(&tool.body),
    };
    match (tool.name.as_str(), about.is_empty()) {
        ("stdin", _) => "(stdin)".to_owned(),
        (name, true) => name.to_owned(),
        (name, false) => format!("{name} {about}"),
    }
}

/// Who an item is by, as the JSON calls it.
pub fn role_of(content: &Content) -> &'static str {
    match content {
        Content::Setup(_) => "system",
        Content::Said { by, .. } => match by {
            Speaker::User => "user",
            Speaker::Injected => "injected",
            Speaker::Assistant | Speaker::Unseen => "assistant",
        },
        Content::Call(_) | Content::Output => "tool",
        Content::Note(_) => "annotation",
    }
}

pub fn count(count: usize, one: &str) -> String {
    let more = if count == 1 { "" } else { "s" };
    format!("{count} {one}{more}")
}

/// For a shell, also of a path with spaces.
pub fn quoted(word: &str) -> String {
    let is_plain = |it: char| it.is_ascii_alphanumeric() || "@%+=:,./_-".contains(it);
    match word.is_empty()
        || !word
            .chars()
            .all(|it| is_plain(it) || cfg!(windows) && it == '\\')
    {
        true if cfg!(windows) => format!("\"{word}\""),
        true => format!("'{}'", word.replace('\'', "'\"'\"'")),
        false => word.to_owned(),
    }
}

/// A conversation that is there, opened.
pub struct Transcript {
    pub cli: HarnessKind,
    /// Its ID, by its CLI (or filename fallback for `--file` until `read` sees the file's own ID).
    pub id: String,
    check_id: bool,
    kept_in: KeptIn,
    how: &'static Conversations,
}

enum KeptIn {
    File(PathBuf, File),
    Database(Snapshot),
}

/// Whether Meridian can read what this CLI keeps.
pub fn is_readable(cli: HarnessKind) -> bool {
    conversations(cli).is_some()
}

/// Where a store has a conversation.
pub enum Place {
    /// More than one file where a person copied it.
    Files(Vec<PathBuf>),
    /// In the store itself, and how it stands there.
    Database(String),
}

impl Place {
    /// Something that is another as soon as the conversation has changed. `None` where it is gone by now.
    pub fn stamp(&self) -> Option<String> {
        match self {
            Self::Files(files) => {
                let stamps: Option<Vec<_>> = files.iter().map(|it| stamp_of(it)).collect();
                stamps.map(|it| it.join(" "))
            }
            Self::Database(stamp) => Some(stamp.clone()),
        }
    }
}

/// Of a file with a conversation: see [`Place::stamp`].
pub fn stamp_of(file: &Path) -> Option<String> {
    let found = file.metadata().ok()?;
    let changed = found.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{}-{}", found.len(), changed.as_nanos()))
}

/// `None` where that store has no such conversation.
pub fn find(cli: HarnessKind, store: &Path, id: &str) -> io::Result<Option<Transcript>> {
    let Some(how) = conversations(cli) else {
        return Ok(None);
    };
    let files = how.files_of(store, id);
    let files = files.map_err(|why| cannot_read(store, &why))?;
    open_in(cli, how, store, id, &files)
}

/// The same of one whose place is known from [`places`], without going through the store.
pub fn find_at(
    cli: HarnessKind,
    store: &Path,
    id: &str,
    place: &Place,
) -> io::Result<Option<Transcript>> {
    let Some(how) = conversations(cli) else {
        return Ok(None);
    };
    let files: &[PathBuf] = match place {
        Place::Files(files) => files,
        Place::Database(_) => &[],
    };
    open_in(cli, how, store, id, files)
}

fn open_in(
    cli: HarnessKind,
    how: &'static Conversations,
    store: &Path,
    id: &str,
    files: &[PathBuf],
) -> io::Result<Option<Transcript>> {
    let kept_in = match &how.kept {
        Kept::InFiles { .. } => {
            // One that a link leads to as well is one, and one that was deleted just now is none.
            let files = files.iter().filter_map(|it| it.canonicalize().ok());
            let mut files: Vec<_> = files.map(|it| plain_path(&it)).collect();
            files.sort();
            files.dedup();
            let Some(path) = files.pop() else {
                return Ok(None);
            };
            if !files.is_empty() {
                files.push(path);
                return Err(several(id, &files));
            }
            let file = files::open(&path).map_err(|why| cannot_read(&path, &why))?;
            KeptIn::File(path, file)
        }
        Kept::InDatabase { has, .. } => {
            if !store.is_file() {
                return Ok(None);
            }
            let database = Snapshot::open(store).map_err(|why| cannot_read(store, &why))?;
            if !has(&database, id).map_err(|why| cannot_read(store, &why))? {
                return Ok(None);
            }
            KeptIn::Database(database)
        }
    };
    Ok(Some(Transcript {
        cli,
        id: id.to_owned(),
        check_id: true,
        kept_in,
        how,
    }))
}

/// The IDs of all conversations in this store.
pub fn all(cli: HarnessKind, store: &Path) -> io::Result<HashSet<String>> {
    places(cli, store).map(|it| it.into_keys().collect())
}

/// Where each conversation of this store is. For whoever looks for many: [`find`] goes through the store each time.
pub fn places(cli: HarnessKind, store: &Path) -> io::Result<HashMap<String, Place>> {
    let mut places = HashMap::new();
    let Some(how) = conversations(cli) else {
        return Ok(places);
    };
    match &how.kept {
        Kept::InFiles { files, id_of, .. } => {
            for file in files(store).map_err(|why| cannot_read(store, &why))? {
                let Some(id) = id_of(&file) else {
                    continue;
                };
                let place = places.entry(id).or_insert_with(|| Place::Files(Vec::new()));
                if let Place::Files(files) = place {
                    files.push(file);
                }
            }
        }
        Kept::InDatabase { .. } if !store.is_file() => {}
        Kept::InDatabase { all, .. } => {
            let found = Snapshot::open(store).and_then(|it| all(&it));
            let found = found.map_err(|why| cannot_read(store, &why))?;
            places.extend(found.into_iter().map(|it| (it.0, Place::Database(it.1))));
        }
    }
    Ok(places)
}

/// In the store of every CLI that gives such IDs, as this program's environment says where that is.
pub fn find_anywhere(id: &str) -> io::Result<Option<Transcript>> {
    let mut all = Vec::new();
    for cli in HarnessKind::ALL {
        if conversations(cli).is_some_and(|it| (it.gives)(id))
            && let Some(store) = own_store(cli)?
        {
            all.extend(find(cli, &store, id)?);
        }
    }
    let found = all.pop();
    match (found, all.is_empty()) {
        (Some(found), false) => {
            all.push(found);
            let paths: Vec<_> = all.iter().map(|it| it.path().to_owned()).collect();
            Err(several(id, &paths))
        }
        (found, _) => Ok(found),
    }
}

/// Where this CLI keeps its conversations when it is started from here.
pub fn own_store(cli: HarnessKind) -> io::Result<Option<PathBuf>> {
    let names = store_variables(cli).iter().chain([&HOME_VARIABLE]);
    let env = names.filter_map(|it| Some(((*it).to_owned(), std::env::var(it).ok()?)));
    let surroundings = Surroundings {
        env: &env.collect::<Vec<_>>(),
        directory: &std::env::current_dir()?,
    };
    Ok(stores::of_launch(cli, surroundings).map(PathBuf::from))
}

/// Of a file that a person named, whoever's it is.
pub fn open(path: &Path) -> io::Result<Transcript> {
    let file = files::open(path).map_err(|why| cannot_read(path, &why))?;
    let lines = head(&file).map_err(|why| cannot_read(path, &why))?;
    let is_runner_stream = lines
        .first()
        .and_then(|it| it.get("record"))
        .and_then(Value::as_str)
        .is_some_and(|it| it.starts_with("meridian."));
    let mut read = Vec::new();
    for cli in HarnessKind::ALL {
        let Some(how) = conversations(cli) else {
            continue;
        };
        let Kept::InFiles {
            id_of, begins_with, ..
        } = &how.kept
        else {
            continue;
        };
        read.push(cli.name());
        if !is_runner_stream && lines.iter().any(begins_with) {
            let stem = || path.file_stem().unwrap_or_default().to_string_lossy();
            return Ok(Transcript {
                cli,
                id: id_of(path).unwrap_or_else(|| stem().into_owned()),
                check_id: false,
                kept_in: KeptIn::File(path.to_owned(), file),
                how,
            });
        }
    }
    let problem = format!(
        "{} isn't a conversation as {} write it. One that is in a database is found by its ID",
        path.display(),
        read.join(", ")
    );
    Err(error(ErrorKind::InvalidData, problem))
}

impl Transcript {
    fn path(&self) -> &Path {
        match &self.kept_in {
            KeptIn::File(path, _) => path,
            KeptIn::Database(database) => &database.path,
        }
    }

    /// See [`Conversations::readable`].
    pub fn readable(&self) -> fn(&str) -> String {
        self.how.readable
    }

    /// As far as it is written now.
    pub fn read(self, tell: &mut dyn FnMut(Step)) -> io::Result<Summary> {
        let path = self.path().to_owned();
        let mut builder = Builder::new(tell);
        let read = match (&self.how.kept, self.kept_in) {
            (Kept::InFiles { read, .. }, KeptIn::File(_, file)) => read(file, &mut builder),
            (Kept::InDatabase { read, .. }, KeptIn::Database(database)) => {
                read(&database, &self.id, &mut builder)
            }
            _ => unreachable!("it was opened as it is kept"),
        };
        read.map_err(|why| cannot_read(&path, &why))?;
        let mut summary = builder.finish();
        if self.check_id {
            if let Some(own) = &summary.id
                && own != &self.id
            {
                let problem = format!(
                    "{} is named for the conversation {}, and says that it is {own}. To read it all the same: --file",
                    path.display(),
                    self.id
                );
                return Err(error(ErrorKind::InvalidData, problem));
            }
            summary.id = Some(self.id);
        } else if summary.id.is_none() {
            summary.id = Some(self.id);
        }
        Ok(summary)
    }
}

fn cannot_read(path: &Path, why: &io::Error) -> io::Error {
    error(why.kind(), format!("can't read {}: {why}", path.display()))
}

fn several(id: &str, paths: &[PathBuf]) -> io::Error {
    let paths: Vec<_> = paths.iter().map(|it| it.display().to_string()).collect();
    let problem = format!(
        "{id} is in more than one place, and they may differ: {}. Name one with --file",
        paths.join(", ")
    );
    error(ErrorKind::InvalidInput, problem)
}

/// The CLI's database as it is now, for as long as this lasts.
struct Snapshot {
    path: PathBuf,
    database: Connection,
}

impl Snapshot {
    fn open(path: &Path) -> io::Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let database = Connection::open_with_flags(path, flags).map_err(io::Error::other)?;
        database.busy_timeout(BUSY).map_err(io::Error::other)?;
        database.execute_batch("BEGIN").map_err(io::Error::other)?;
        Ok(Self {
            path: path.to_owned(),
            database,
        })
    }
}

impl Database for Snapshot {
    fn rows(
        &self,
        query: &str,
        values: &[&str],
        row: &mut dyn FnMut(&[Option<&str>]),
    ) -> io::Result<()> {
        let mut read = || -> rusqlite::Result<()> {
            let mut query = self.database.prepare(query)?;
            let columns = query.column_count();
            let mut rows = query.query(params_from_iter(values))?;
            while let Some(found) = rows.next()? {
                let mut texts = Vec::with_capacity(columns);
                for at in 0..columns {
                    texts.push(found.get_ref(at)?.as_str_or_null()?);
                }
                row(&texts);
            }
            Ok(())
        };
        read().map_err(io::Error::other)
    }
}
