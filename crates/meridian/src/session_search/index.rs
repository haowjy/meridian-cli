//! The text of this machine's conversations, and the words in it. **Nothing of it is anywhere the only copy**: it can be deleted at any time,
//! and a build that wants another form of it starts a new file ([`VERSION`]).
//!
//! A conversation is kept in blocks of some 64 KB of text, and a row of the index of words is a block. So a word that is everywhere has some ten
//! thousand rows and not a million, and one that goes on writes its last blocks anew and not all. Which item has the hit is found in the
//! block itself ([`Query::find`]).

use super::units::Unit;
use super::words::{Query, for_index};
use super::{Kept, Key};
use meridian::transport::error;
use meridian_engine::adapter::HarnessKind;
use rusqlite::config::DbConfig;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, params};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, ErrorKind};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// In the file's name. **Raise it for another form of the tables or the blocks, and for whatever makes the same conversation another text or
/// other numbers**: a CLI's reader, `units.rs`, `words::for_index`.
const VERSION: u32 = 1;

const SCHEMA: &str = "
CREATE TABLE conversations (
    number INTEGER PRIMARY KEY,
    cli TEXT NOT NULL,
    store TEXT NOT NULL,
    id TEXT NOT NULL,
    -- The file that it is in. Empty for one in a database.
    path TEXT NOT NULL,
    -- As `transcripts::Place::stamp` was when its reading began. Empty where there was nothing.
    stamp TEXT NOT NULL,
    missing INTEGER NOT NULL,
    seen_ms INTEGER NOT NULL,
    UNIQUE (cli, store, id)
);
CREATE TABLE meta (id INTEGER PRIMARY KEY, checked_ms INTEGER NOT NULL);
-- The number has the conversation's above `PLACES`, and below it the block's place in that.
CREATE TABLE blocks (number INTEGER PRIMARY KEY, hash INTEGER NOT NULL, text BLOB NOT NULL);
CREATE VIRTUAL TABLE words USING fts5(
    text, content = '', contentless_delete = 1, tokenize = 'unicode61 remove_diacritics 0'
);
-- Without these two a first fill takes half as long again, most of it to merge small pieces of this table.
INSERT INTO words (words, rank) VALUES ('hashsize', 8388608);
INSERT INTO words (words, rank) VALUES ('automerge', 10);
";

/// A conversation can have so many blocks.
const PLACES: i64 = 1 << 20;
const BLOCK: usize = 64 << 10;
const PACKED: i32 = 3;

/// What the index knows of a conversation.
#[derive(Debug, Clone)]
pub struct Known {
    pub number: i64,
    pub path: String,
    pub stamp: String,
    pub missing: bool,
    pub seen_ms: u64,
}

pub struct Hit {
    /// Which of those that were asked for.
    pub of: usize,
    pub unit: Unit,
    pub at: Range<usize>,
}

/// Everything a search reads from one SQLite snapshot.
pub struct Snapshot {
    pub known: HashMap<Key, Known>,
    pub checked_ms: Option<u64>,
    pub hits: Vec<Hit>,
}

pub struct Index {
    database: Connection,
}

/// What it says has no word of a search or a conversation in it.
pub fn failed(why: rusqlite::Error) -> io::Error {
    let is_damaged = matches!(
        why.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    );
    let kind = match is_damaged {
        true => ErrorKind::InvalidData,
        false => ErrorKind::Other,
    };
    let code = why.sqlite_error().map(|it| it.extended_code);
    let code = code.map_or_else(String::new, |it| format!(" ({it})"));
    let what = why.sqlite_error_code().map(|it| format!("{it:?}"));
    let what = what.unwrap_or_else(|| "unexpected content".to_owned());
    error(kind, format!("the index of conversations: {what}{code}"))
}

pub fn is_damaged(why: &io::Error) -> bool {
    why.kind() == ErrorKind::InvalidData
}

fn file(state: &Path) -> PathBuf {
    state.join(format!("search-v{VERSION}.sqlite3"))
}

fn delete(file: &Path) -> io::Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut file = file.as_os_str().to_owned();
        file.push(suffix);
        match std::fs::remove_file(PathBuf::from(file)) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// So that the next one is made from nothing.
pub fn delete_own(state: &Path) -> io::Result<()> {
    delete(&file(state))
}

/// Those of other versions, once this one is filled.
pub fn delete_others(state: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(state)? {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        let version = name.strip_prefix("search-v");
        let version = version.and_then(|it| it.strip_suffix(".sqlite3"));
        if version.is_some_and(|it| it.parse::<u32>().is_ok_and(|it| it != VERSION)) {
            delete(&state.join(&*name))?;
        }
    }
    Ok(())
}

impl Index {
    /// To search in. `None` where nobody has made one yet.
    pub fn open(state: &Path) -> io::Result<Option<Self>> {
        let file = file(state);
        if !file.exists() {
            return Ok(None);
        }
        // Not read-only: SQLite writes beside a database that it reads while others write to it.
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let index = Self::with(Connection::open_with_flags(file, flags))?;
        // What a killed filling left beside it, the next one takes in. That can take longer than a search.
        let leave = DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE;
        index.database.set_db_config(leave, true).map_err(failed)?;
        Ok(index.is_made()?.then_some(index))
    }

    /// To fill. Only for the holder of the lock.
    pub fn open_or_make(state: &Path) -> io::Result<Self> {
        let index = Self::with(Connection::open(file(state)))?;
        // A log of 32 MB, as what a first fill writes again and again is then written to the file once.
        let set_up = "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA wal_autocheckpoint = 8000;";
        index.database.execute_batch(set_up).map_err(failed)?;
        if !index.is_made()? {
            let all = format!("BEGIN; {SCHEMA} PRAGMA user_version = {VERSION}; COMMIT;");
            index.database.execute_batch(&all).map_err(failed)?;
        }
        Ok(index)
    }

    fn with(database: rusqlite::Result<Connection>) -> io::Result<Self> {
        let database = database.map_err(failed)?;
        database
            .busy_timeout(Duration::from_secs(5))
            .map_err(failed)?;
        Ok(Self { database })
    }

    fn is_made(&self) -> io::Result<bool> {
        let damaged = || {
            error(
                ErrorKind::InvalidData,
                "the index of conversations: unexpected content",
            )
        };
        let version: u32 = self
            .database
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(failed)?;
        if version == 0 {
            let has_tables = self
                .database
                .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
                .optional()
                .map_err(failed)?;
            return if has_tables.is_none() {
                Ok(false)
            } else {
                Err(damaged())
            };
        }
        if version != VERSION {
            return Err(damaged());
        }
        for sql in [
            "SELECT cli, store, id, number, path, stamp, missing, seen_ms FROM conversations",
            "SELECT number, hash, text FROM blocks",
            "SELECT rowid, text FROM words",
            "SELECT checked_ms FROM meta",
        ] {
            if let Err(why) = self.database.prepare(sql) {
                return Err(match why.sqlite_error_code() {
                    Some(ErrorCode::Unknown) => damaged(),
                    _ => failed(why),
                });
            }
        }
        Ok(true)
    }

    pub fn known(&self) -> io::Result<HashMap<Key, Known>> {
        self.known_rows().map_err(failed)
    }

    fn known_rows(&self) -> rusqlite::Result<HashMap<Key, Known>> {
        let query =
            "SELECT cli, store, id, number, path, stamp, missing, seen_ms FROM conversations";
        let mut query = self.database.prepare_cached(query)?;
        let mut rows = query.query([])?;
        let mut all = HashMap::new();
        while let Some(row) = rows.next()? {
            let cli: String = row.get(0)?;
            let Some(cli) = HarnessKind::named(&cli) else {
                continue;
            };
            let key = Key {
                cli,
                store: row.get(1)?,
                id: row.get(2)?,
            };
            let known = Known {
                number: row.get(3)?,
                path: row.get(4)?,
                stamp: row.get(5)?,
                missing: row.get::<_, i64>(6)? != 0,
                seen_ms: row.get(7)?,
            };
            all.insert(key, known);
        }
        Ok(all)
    }

    fn checked_ms(&self) -> rusqlite::Result<Option<u64>> {
        let mut query = self
            .database
            .prepare_cached("SELECT checked_ms FROM meta WHERE id = 1")?;
        query.query_row([], |row| row.get(0)).optional()
    }

    pub fn mark_checked(&self, checked_ms: u64) -> io::Result<()> {
        let sql = "INSERT INTO meta (id, checked_ms) VALUES (1, ?)
                   ON CONFLICT DO UPDATE SET checked_ms = excluded.checked_ms";
        self.database.execute(sql, [checked_ms]).map_err(failed)?;
        Ok(())
    }

    /// Replace what is here of a conversation: all at once, or not at all. `write` passes on its items and returns whether it could be read.
    pub fn replace(
        &mut self,
        key: &Key,
        path: &str,
        stamp: &str,
        seen_ms: u64,
        write: impl FnOnce(&mut dyn FnMut(Unit)) -> bool,
    ) -> io::Result<()> {
        // Within the changes that aren't kept yet, if there are any.
        let changes = self.database.savepoint().map_err(failed)?;
        let number = changes.query_row(
            "INSERT INTO conversations (cli, store, id, path, stamp, missing, seen_ms) VALUES (?, ?, ?, ?, ?, 0, ?)
             ON CONFLICT DO UPDATE SET path = excluded.path, stamp = excluded.stamp, missing = 0, seen_ms = excluded.seen_ms
             RETURNING number",
            params![key.cli.name(), key.store, key.id, path, stamp, seen_ms],
            |row| row.get(0),
        );
        let number: i64 = number.map_err(failed)?;
        let mut blocks = Blocks {
            database: &changes,
            next: number * PLACES,
            text: String::new(),
            failed: None,
        };
        let ok = write(&mut |unit| blocks.take(&unit));
        if ok {
            blocks.end();
        } else {
            blocks.next = number * PLACES;
        }
        if let Some(why) = blocks.failed {
            return Err(failed(why));
        }
        let rest = blocks.next..(number + 1) * PLACES;
        forget(&changes, rest.start, rest.end).map_err(failed)?;
        if !ok {
            let set = "UPDATE conversations SET missing = 1 WHERE number = ?";
            changes.execute(set, [number]).map_err(failed)?;
        }
        changes.commit().map_err(failed)
    }

    /// What changes from here on is there for a search once it is [`kept`](Self::keep). Many small changes at once take far less time.
    pub fn begin(&self) -> io::Result<()> {
        if self.database.is_autocommit() {
            self.database.execute_batch("BEGIN").map_err(failed)?;
        }
        Ok(())
    }

    pub fn keep(&self) -> io::Result<()> {
        if !self.database.is_autocommit() {
            self.database.execute_batch("COMMIT").map_err(failed)?;
        }
        Ok(())
    }

    pub fn forget(&mut self, known: &Known) -> io::Result<()> {
        let changes = self.database.savepoint().map_err(failed)?;
        let first = known.number * PLACES;
        forget(&changes, first, first + PLACES).map_err(failed)?;
        let delete = "DELETE FROM conversations WHERE number = ?";
        changes.execute(delete, [known.number]).map_err(failed)?;
        changes.commit().map_err(failed)
    }

    /// Conversation identities, freshness and hits, all from one transaction.
    pub fn search(&self, query: &Query, kept: &[Kept], limit: usize) -> io::Result<Snapshot> {
        self.database.execute_batch("BEGIN").map_err(failed)?;
        let snapshot = (|| {
            let known = self.known_rows()?;
            let checked_ms = self.checked_ms()?;
            let hits = self.hits(query, kept, &known, limit)?;
            Ok(Snapshot {
                known,
                checked_ms,
                hits,
            })
        })();
        let _ = self.database.execute_batch("ROLLBACK");
        snapshot.map_err(failed)
    }

    fn hits(
        &self,
        query: &Query,
        kept: &[Kept],
        known: &HashMap<Key, Known>,
        limit: usize,
    ) -> rusqlite::Result<Vec<Hit>> {
        let wanted = kept.iter().enumerate();
        let wanted = wanted.filter_map(|(at, it)| Some((known.get(&it.key)?.number, at)));
        let wanted: HashMap<i64, usize> = wanted.collect();
        let mut blocks: Vec<(usize, i64)> = Vec::new();
        let mut matching = self
            .database
            .prepare_cached("SELECT rowid FROM words WHERE words MATCH ?")?;
        let mut rows = matching.query([query.for_index()])?;
        while let Some(row) = rows.next()? {
            let number: i64 = row.get(0)?;
            if let Some(at) = wanted.get(&(number / PLACES)) {
                blocks.push((*at, number));
            }
        }
        blocks.sort_unstable();
        let mut block = self
            .database
            .prepare_cached("SELECT text FROM blocks WHERE number = ?")?;
        let mut hits: Vec<Hit> = Vec::new();
        for (of, number) in blocks {
            if hits.len() >= limit && hits.last().is_some_and(|it| it.of != of) {
                break;
            }
            let text = block.query_row([number], |row| unpacked(row.get_ref(0)?.as_blob()?))?;
            let found = text.lines().filter_map(read_line).filter_map(|unit| {
                let at = query.find(&unit.text)?;
                Some(Hit { of, unit, at })
            });
            hits.extend(found);
        }
        // Calls come when they have their result, and a setup when its segment is over.
        hits.sort_by_key(|it| (it.of, it.unit.turn, it.unit.item));
        hits.truncate(limit);
        Ok(hits)
    }
}

fn forget(database: &Connection, first: i64, end: i64) -> rusqlite::Result<()> {
    let numbers = "SELECT number FROM blocks WHERE number >= ? AND number < ?";
    let mut numbers = database.prepare_cached(numbers)?;
    let numbers = numbers.query_map([first, end], |row| row.get::<_, i64>(0))?;
    for number in numbers.collect::<Result<Vec<_>, _>>()? {
        let words = "DELETE FROM words WHERE rowid = ?";
        database.prepare_cached(words)?.execute([number])?;
        let block = "DELETE FROM blocks WHERE number = ?";
        database.prepare_cached(block)?.execute([number])?;
    }
    Ok(())
}

/// Writes those that aren't there as they are.
struct Blocks<'a> {
    database: &'a Connection,
    next: i64,
    /// A line for each item. None of them has a line break.
    text: String,
    failed: Option<rusqlite::Error>,
}

impl Blocks<'_> {
    fn take(&mut self, unit: &Unit) {
        use std::fmt::Write;
        if unit.text.is_empty() || self.failed.is_some() {
            return;
        }
        let Unit {
            turn,
            item,
            role,
            text,
        } = unit;
        let _ = writeln!(self.text, "{turn} {item} {role} {text}");
        if self.text.len() >= BLOCK {
            self.end();
        }
    }

    fn end(&mut self) {
        if !self.text.is_empty() && self.failed.is_none() {
            self.failed = self.write().err();
            self.next += 1;
            self.text.clear();
        }
    }

    fn write(&self) -> rusqlite::Result<()> {
        let mut hash = DefaultHasher::new();
        self.text.hash(&mut hash);
        let hash = hash.finish() as i64;
        let was = "SELECT hash FROM blocks WHERE number = ?";
        let was = self.database.prepare_cached(was)?;
        let was: Option<i64> = { was }
            .query_row([self.next], |row| row.get(0))
            .optional()?;
        if was == Some(hash) {
            return Ok(());
        }
        if was.is_some() {
            forget(self.database, self.next, self.next + 1)?;
        }
        let packed = zstd::bulk::compress(self.text.as_bytes(), PACKED);
        let packed = packed.map_err(|it| rusqlite::Error::ToSqlConversionFailure(it.into()))?;
        let add = "INSERT INTO blocks (number, hash, text) VALUES (?, ?, ?)";
        let mut add = self.database.prepare_cached(add)?;
        add.execute(params![self.next, hash, packed])?;
        let mut words = String::with_capacity(self.text.len());
        for unit in self.text.lines().filter_map(read_line) {
            for_index(&unit.text, &mut words);
        }
        let add = "INSERT INTO words (rowid, text) VALUES (?, ?)";
        self.database
            .prepare_cached(add)?
            .execute(params![self.next, words])?;
        Ok(())
    }
}

fn read_line(line: &str) -> Option<Unit> {
    let mut parts = line.splitn(4, ' ');
    Some(Unit {
        turn: parts.next()?.parse().ok()?,
        item: parts.next()?.parse().ok()?,
        role: parts.next()?.to_owned(),
        text: parts.next()?.to_owned(),
    })
}

fn unpacked(packed: &[u8]) -> rusqlite::Result<String> {
    let text = zstd::decode_all(packed).ok();
    let text = text.and_then(|it| String::from_utf8(it).ok());
    text.ok_or_else(|| {
        let why = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT);
        rusqlite::Error::SqliteFailure(why, None)
    })
}
