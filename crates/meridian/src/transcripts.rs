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
use meridian_engine::transcript::{Builder, Conversations, Database, Kept, Step, Summary, head};
use meridian_engine::{HOME_VARIABLE, plain_path};
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A CLI that writes to its database makes nobody wait for longer.
const BUSY: Duration = Duration::from_millis(100);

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

/// `None` where that store has no such conversation.
pub fn find(cli: HarnessKind, store: &Path, id: &str) -> io::Result<Option<Transcript>> {
    let Some(how) = conversations(cli) else {
        return Ok(None);
    };
    let kept_in = match &how.kept {
        Kept::InFiles { .. } => {
            let files = how.files_of(store, id);
            let files = files.map_err(|why| cannot_read(store, &why))?;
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

/// The IDs of all conversations in this store. For whoever looks for many: [`find`] goes through the store each time.
pub fn all(cli: HarnessKind, store: &Path) -> io::Result<HashSet<String>> {
    let Some(how) = conversations(cli) else {
        return Ok(HashSet::new());
    };
    let ids = match &how.kept {
        Kept::InFiles { files, id_of, .. } => {
            files(store).map(|it| it.iter().filter_map(|it| id_of(it)).collect())
        }
        Kept::InDatabase { .. } if !store.is_file() => Ok(Vec::new()),
        Kept::InDatabase { ids, .. } => Snapshot::open(store).and_then(|it| ids(&it)),
    };
    let ids = ids.map_err(|why| cannot_read(store, &why))?;
    Ok(ids.into_iter().collect())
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
