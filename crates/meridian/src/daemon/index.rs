//! What the journals add up to, in columns: for finding threads and requests without reading history.
//! Never the only copy of anything that has to last: only `tool_calls` is nowhere else. When it can't be
//! trusted, it is thrown away and built again.

use super::state::RequestRecord;
use crate::platform;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// In the file's name, so a new version starts a new file.
const VERSION: u32 = 4;

const SCHEMA: &str = "
CREATE TABLE threads (
    handle TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    parent TEXT,
    status TEXT NOT NULL,
    harness TEXT,
    model TEXT,
    open INTEGER NOT NULL,
    journal_offset INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    exit_code INTEGER,
    exit_signal INTEGER,
    native_id TEXT
);
CREATE INDEX open_threads ON threads (handle) WHERE open;
CREATE INDEX threads_by_native ON threads (harness, native_id) WHERE native_id IS NOT NULL;
CREATE TABLE requests (
    caller TEXT NOT NULL,
    key TEXT NOT NULL,
    input_hash TEXT NOT NULL,
    answer TEXT NOT NULL,
    PRIMARY KEY (caller, key)
) WITHOUT ROWID;
CREATE TABLE tool_calls (
    handle TEXT NOT NULL,
    proc_num INTEGER NOT NULL,
    tool_use_id TEXT NOT NULL,
    native_id TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    PRIMARY KEY (handle, proc_num, tool_use_id)
) WITHOUT ROWID;
CREATE TABLE facts (name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
";

/// Which boot the index was last written in. Absent while it is being built.
const BOOT: &str = "boot";
/// Present from a clean stop until the next start.
const STOPPED: &str = "stopped";

fn failed(error: rusqlite::Error) -> io::Error {
    io::Error::other(format!("the index: {error}"))
}

pub struct Index {
    database: Connection,
}

/// Where a thread is, and how much of its journal is indexed.
pub struct Found {
    pub handle: String,
    pub project: String,
    pub offset: u64,
}

/// A call of the `meridian` tool from a TUI, by the process it runs in and its harness's ID of the call.
pub struct ToolCall<'a> {
    pub handle: &'a str,
    pub proc_num: u32,
    pub id: &'a str,
}

pub struct Summary<'a> {
    pub handle: &'a str,
    pub project: &'a str,
    pub parent: Option<&'a str>,
    pub status: &'a str,
    pub harness: Option<&'a str>,
    pub model: Option<&'a str>,
    pub open: bool,
    pub journal_offset: u64,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub native_id: Option<&'a str>,
}

impl Index {
    /// Also says whether it is empty and has to be filled from the journals. Either way it is only
    /// relied on by the next start after [`ready`](Self::ready).
    pub fn open(state: &Path) -> io::Result<(Self, bool)> {
        let path = state.join(format!("index-v{VERSION}.sqlite3"));
        match Self::trusted(&path) {
            Ok(Some(index)) => return Ok((index, false)),
            Ok(None) => {}
            Err(error) => {
                eprintln!("{error}; it is built again");
                let _ = platform::rename(&path, &path.with_extension("damaged"));
            }
        }
        for suffix in ["", "-wal", "-shm"] {
            let mut file = path.as_os_str().to_owned();
            file.push(suffix);
            match fs::remove_file(PathBuf::from(file)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        let index = Self::connect(&path)?;
        index.run(SCHEMA)?;
        // Filled in one go, which is far faster than thread by thread.
        index.run("BEGIN")?;
        Ok((index, true))
    }

    pub fn ready(&self) -> io::Result<()> {
        self.set(BOOT, &platform::boot_id().unwrap_or_default())?;
        self.run("DELETE FROM facts WHERE name = 'stopped'")?;
        if self.database.is_autocommit() {
            return Ok(());
        }
        self.run("COMMIT")
    }

    fn run(&self, statements: &str) -> io::Result<()> {
        self.database.execute_batch(statements).map_err(failed)
    }

    fn connect(path: &Path) -> io::Result<Self> {
        let database = Connection::open(path).map_err(failed)?;
        let index = Self { database };
        // A commit survives this program's death, though not the machine's.
        index.run("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        Ok(index)
    }

    fn trusted(path: &Path) -> io::Result<Option<Self>> {
        if !path.exists() {
            return Ok(None);
        }
        let index = Self::connect(path)?;
        let check = "PRAGMA quick_check";
        let sound: String = index
            .database
            .query_row(check, [], |row| row.get(0))
            .map_err(failed)?;
        if sound != "ok" {
            return Err(io::Error::other(format!("the index is damaged: {sound}")));
        }
        let Some(last) = index.fact(BOOT)? else {
            return Ok(None);
        };
        // The last seconds before a power loss may be missing, from the journals too.
        let same_boot = platform::boot_id().is_some_and(|boot| boot == last);
        let trusted = same_boot || index.fact(STOPPED)?.is_some();
        Ok(trusted.then_some(index))
    }

    fn fact(&self, name: &str) -> io::Result<Option<String>> {
        let query = "SELECT value FROM facts WHERE name = ?";
        let value = self.database.query_row(query, [name], |row| row.get(0));
        value.optional().map_err(failed)
    }

    fn set(&self, name: &str, value: &str) -> io::Result<()> {
        let statement = "INSERT OR REPLACE INTO facts VALUES (?, ?)";
        let done = self.database.execute(statement, [name, value]);
        done.map(drop).map_err(failed)
    }

    /// The journals are all taken in, so the next start may rely on it even after a reboot.
    pub fn mark_stopped(&self) -> io::Result<()> {
        self.set(STOPPED, "")
    }

    pub fn last_number(&self, prefix: char) -> io::Result<u64> {
        let query = "SELECT coalesce(max(CAST(SUBSTR(handle, 2) AS INTEGER)), 0)
            FROM threads
            WHERE SUBSTR(handle, 1, 1) = ?1
              AND LENGTH(handle) > 1
              AND SUBSTR(handle, 2) NOT GLOB '*[^0-9]*'";
        let prefix = prefix.to_string();
        let number = self.database.query_row(query, [prefix], |row| row.get(0));
        number.map_err(failed)
    }

    fn found(row: &Row) -> rusqlite::Result<Found> {
        Ok(Found {
            handle: row.get(0)?,
            project: row.get(1)?,
            offset: row.get(2)?,
        })
    }

    pub fn find(&self, handle: &str) -> io::Result<Option<Found>> {
        let query = "SELECT handle, project, journal_offset FROM threads WHERE handle = ?";
        let found = self.database.query_row(query, [handle], Self::found);
        found.optional().map_err(failed)
    }

    /// The thread of a harness's own conversation.
    pub fn find_by_native(&self, harness: &str, native_id: &str) -> io::Result<Option<Found>> {
        let query = "SELECT handle, project, journal_offset FROM threads
            WHERE harness = ? AND native_id = ? ORDER BY created_at LIMIT 1";
        let values = [harness, native_id];
        let found = self.database.query_row(query, values, Self::found);
        found.optional().map_err(failed)
    }

    pub fn open_threads(&self) -> io::Result<Vec<Found>> {
        let query = "SELECT handle, project, journal_offset FROM threads WHERE open";
        let mut query = self.database.prepare(query).map_err(failed)?;
        let rows = query.query_map([], Self::found).map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    pub fn parent(&self, handle: &str) -> io::Result<Option<String>> {
        let query = "SELECT parent FROM threads WHERE handle = ?";
        let parent = self
            .database
            .query_row(query, [handle], |row| row.get::<_, Option<String>>(0));
        Ok(parent.optional().map_err(failed)?.flatten())
    }

    pub fn request(&self, caller: &str, key: &str) -> io::Result<Option<(String, String)>> {
        let query = "SELECT input_hash, answer FROM requests WHERE caller = ? AND key = ?";
        let found = self
            .database
            .query_row(query, [caller, key], |row| Ok((row.get(0)?, row.get(1)?)));
        found.optional().map_err(failed)
    }

    /// The conversation that a call of the `meridian` tool comes from. A call may wait for days for its
    /// person's permission. It is refused when this was lost, and isn't worth a line in a journal.
    pub fn add_tool_call(&self, call: &ToolCall, native_id: &str, now_ms: u64) -> io::Result<()> {
        const KEPT_MS: u64 = 7 * 24 * 60 * 60 * 1000;
        let old = now_ms.saturating_sub(KEPT_MS);
        let done = self
            .database
            .execute("DELETE FROM tool_calls WHERE ts_ms < ?", [old]);
        done.map_err(failed)?;
        let statement = "INSERT OR REPLACE INTO tool_calls VALUES (?, ?, ?, ?, ?)";
        let ToolCall {
            handle,
            proc_num,
            id,
        } = call;
        let values = params![handle, proc_num, id, native_id, now_ms];
        let done = self.database.execute(statement, values);
        done.map(drop).map_err(failed)
    }

    pub fn tool_call(&self, call: &ToolCall) -> io::Result<Option<String>> {
        let query = "SELECT native_id FROM tool_calls
            WHERE handle = ? AND proc_num = ? AND tool_use_id = ?";
        let values = params![call.handle, call.proc_num, call.id];
        let found = self.database.query_row(query, values, |row| row.get(0));
        found.optional().map_err(failed)
    }

    /// Committed before anything is written to a thread's journal, so that a killed daemon leaves
    /// only open threads behind.
    pub fn mark_open(&self, handle: &str, project: &str) -> io::Result<()> {
        let statement = "INSERT INTO threads
            (handle, project, status, open, journal_offset, created_at, updated_at)
            VALUES (?1, ?2, 'starting', 1, 0, 0, 0)
            ON CONFLICT (handle) DO UPDATE SET open = 1";
        let done = self.database.prepare_cached(statement);
        let done = done.and_then(|mut statement| statement.execute(params![handle, project]));
        done.map(drop).map_err(failed)
    }

    /// One whose journal can't be read, found while everything is indexed again.
    pub fn add_unreadable(&self, handle: &str, project: &str) -> io::Result<()> {
        let statement = "INSERT INTO threads
            (handle, project, status, open, journal_offset, created_at, updated_at)
            VALUES (?1, ?2, 'unreadable', 0, 0, 0, 0)";
        let done = self.database.execute(statement, params![handle, project]);
        done.map(drop).map_err(failed)
    }

    /// The thread as its journal has it up to `journal_offset`, and the requests found on the way.
    pub fn update(&self, thread: &Summary, requests: &[RequestRecord]) -> io::Result<()> {
        // Within a rebuild there is a transaction already.
        let transaction = self.database.is_autocommit();
        let transaction = transaction.then(|| self.database.unchecked_transaction());
        let transaction = transaction.transpose().map_err(failed)?;
        for request in requests {
            let statement = "INSERT OR IGNORE INTO requests VALUES (?, ?, ?, ?)";
            let answer = request.answer.to_string();
            let values = params![request.caller, request.key, request.input_hash, answer];
            let done = self.database.execute(statement, values);
            done.map_err(failed)?;
        }
        let statement = "INSERT OR REPLACE INTO threads VALUES
            (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)";
        let mut statement = self.database.prepare_cached(statement).map_err(failed)?;
        let done = statement.execute(params![
            thread.handle,
            thread.project,
            thread.parent,
            thread.status,
            thread.harness,
            thread.model,
            thread.open,
            thread.journal_offset,
            thread.created_ms,
            thread.updated_ms,
            thread.exit_code,
            thread.exit_signal,
            thread.native_id,
        ]);
        done.map_err(failed)?;
        transaction.map_or(Ok(()), |it| it.commit().map_err(failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(handle: &str, open: bool, offset: u64) -> Summary<'_> {
        Summary {
            handle,
            project: "default",
            parent: None,
            status: "running",
            harness: Some("claude"),
            model: None,
            open,
            journal_offset: offset,
            created_ms: 1,
            updated_ms: 2,
            exit_code: None,
            exit_signal: None,
            native_id: None,
        }
    }

    #[test]
    fn handles_with_different_prefixes_coexist() {
        let dir = tempfile::tempdir().unwrap();
        let (index, empty) = Index::open(dir.path()).unwrap();
        assert!(empty);
        assert_eq!(index.last_number('p').unwrap(), 0);
        assert_eq!(index.last_number('c').unwrap(), 0);

        index.mark_open("p1", "default").unwrap();
        index.mark_open("c1", "default").unwrap();
        index.update(&summary("p1", true, 10), &[]).unwrap();
        index.update(&summary("c1", true, 20), &[]).unwrap();
        index.update(&summary("p12", false, 30), &[]).unwrap();
        index.update(&summary("c5", false, 40), &[]).unwrap();
        index.add_unreadable("pfoo", "default").unwrap();
        index.add_unreadable("p", "default").unwrap();
        index.add_unreadable("c9x", "default").unwrap();

        let p1 = index.find("p1").unwrap().unwrap();
        assert_eq!(p1.handle, "p1");
        assert_eq!(p1.offset, 10);

        let c1 = index.find("c1").unwrap().unwrap();
        assert_eq!(c1.handle, "c1");
        assert_eq!(c1.offset, 20);

        assert_eq!(index.last_number('p').unwrap(), 12);
        assert_eq!(index.last_number('c').unwrap(), 5);
        assert_eq!(index.last_number('x').unwrap(), 0);

        let mut open: Vec<_> = index
            .open_threads()
            .unwrap()
            .into_iter()
            .map(|found| found.handle)
            .collect();
        open.sort();
        assert_eq!(open, vec!["c1", "p1"]);
    }
}
