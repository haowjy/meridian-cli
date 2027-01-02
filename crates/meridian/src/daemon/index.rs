//! What the journals add up to, in columns: for finding threads and requests without reading history.
//! Never the only copy of anything that has to last: only `tool_calls` is nowhere else. When it can't be
//! trusted, it is thrown away and built again.
//!
//! **`tool_calls` is the one thing only the index has.** A call is asked for once, right after its hook, or when the
//! person has answered its permission prompt. Losing the table refuses that call and nothing else.

use super::deliver::Owed;
use super::import::{Known, KnownImport};
use super::state::{Debt, RequestRecord};
use crate::wire::{Conversation, Relation, SpawnView};
use crate::{platform, stores};
use meridian_engine::adapter::HarnessKind;
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params, params_from_iter};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// In the file's name, so a new version starts a new file.
const VERSION: u32 = 18;

const SCHEMA: &str = "
CREATE TABLE threads (
    handle TEXT PRIMARY KEY,
    project TEXT NOT NULL,
    project_shared INTEGER NOT NULL DEFAULT 0,
    parent TEXT,
    forked_from TEXT,
    kind TEXT AS (CASE SUBSTR(handle, 1, 1) WHEN 'c' THEN 'chat' ELSE 'spawn' END),
    status TEXT NOT NULL,
    harness TEXT,
    agent TEXT,
    model TEXT,
    -- As `State::work_dir_name`.
    work_dir_name TEXT,
    description TEXT,
    project_root TEXT,
    task_dir TEXT,
    cwd TEXT,
    -- It isn't over.
    alive INTEGER NOT NULL DEFAULT 0,
    -- The next daemon has to read its journal: it is alive, or owes another machine something.
    open INTEGER NOT NULL,
    journal_offset INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    started_at INTEGER,
    ended_at INTEGER,
    idle_since_ms INTEGER,
    cache_deadline_ms INTEGER,
    native_id TEXT,
    -- As `State::native_store`.
    native_store TEXT,
    waiting_permission INTEGER NOT NULL DEFAULT 0,
    terminal_label TEXT,
    -- The ID of the one that runs it, when that is another.
    machine TEXT,
    -- The ID of the one that has it run here, when that is another.
    started_for TEXT,
    -- The key of the start that one of these two is by.
    start TEXT
);
CREATE INDEX threads_by_start ON threads (start) WHERE start IS NOT NULL;
CREATE INDEX open_threads ON threads (handle) WHERE open;
CREATE INDEX threads_by_native ON threads (harness, native_id) WHERE native_id IS NOT NULL;
CREATE INDEX threads_by_project_updated ON threads (project, updated_at DESC);
CREATE INDEX threads_by_updated ON threads (updated_at DESC);
CREATE INDEX threads_live_updated ON threads (updated_at DESC) WHERE alive;
CREATE INDEX threads_live_project_updated ON threads (project, updated_at DESC) WHERE alive;
CREATE INDEX threads_spawns_updated ON threads (updated_at DESC)
    WHERE kind = 'spawn' AND (journal_offset > 0 OR status = 'unreadable');
CREATE INDEX threads_project_spawns_updated ON threads (project, updated_at DESC)
    WHERE kind = 'spawn' AND (journal_offset > 0 OR status = 'unreadable');
CREATE INDEX threads_active_spawns_updated ON threads (updated_at DESC)
    WHERE alive AND kind = 'spawn' AND (journal_offset > 0 OR status = 'unreadable');
CREATE INDEX threads_project_active_spawns_updated ON threads (project, updated_at DESC)
    WHERE alive AND kind = 'spawn' AND (journal_offset > 0 OR status = 'unreadable');
-- The threads that came from another, which itself knows nothing of them, by how they did (`wire::Relation`).
CREATE TABLE successors (
    source TEXT NOT NULL,
    handle TEXT NOT NULL,
    relation TEXT NOT NULL,
    PRIMARY KEY (source, handle, relation)
) WITHOUT ROWID;
CREATE INDEX successors_by_handle ON successors (handle);
-- What Python Meridian called a thread. In another project the same ID may have meant another one.
CREATE TABLE thread_aliases (
    old_id TEXT NOT NULL,
    project TEXT NOT NULL,
    handle TEXT NOT NULL,
    PRIMARY KEY (old_id, project, handle)
) WITHOUT ROWID;
CREATE INDEX thread_aliases_by_handle ON thread_aliases (handle);
-- The threads that were sessions of Python Meridian's, for the next import (`import::KnownImport`).
CREATE TABLE imports (
    handle TEXT PRIMARY KEY,
    chat TEXT,
    spawn TEXT,
    hash TEXT NOT NULL,
    is_untouched INTEGER NOT NULL
) WITHOUT ROWID;
-- The chats that TUIs have on their screens, each by the thread its TUI was started for. Not a column of
-- the chat's: that thread's journal says it, and may be indexed before the chat's own.
CREATE TABLE screens (
    handle TEXT NOT NULL,
    shown_by TEXT NOT NULL,
    PRIMARY KEY (shown_by, handle)
) WITHOUT ROWID;
CREATE INDEX screens_by_handle ON screens (handle);
-- What a list says of a thread. A chat runs while a TUI shows it, whatever its own process does.
CREATE VIEW listed AS SELECT
    handle, project, project_shared, parent, forked_from, kind,
    CASE
        WHEN kind = 'spawn' OR status = 'unreadable' THEN status
        WHEN handle IN (SELECT handle FROM screens) THEN 'running'
        WHEN alive THEN 'ok'
        ELSE status
    END AS status,
    harness, agent, model, work_dir_name, description, project_root, task_dir, cwd, alive, created_at,
    updated_at, started_at, ended_at, idle_since_ms, cache_deadline_ms, waiting_permission, terminal_label,
    machine, started_for, start
-- Without a line in its journal there was never such a thread.
FROM threads WHERE journal_offset > 0 OR status = 'unreadable';
CREATE TABLE requests (
    caller TEXT NOT NULL,
    key TEXT NOT NULL,
    input_hash TEXT NOT NULL,
    answer TEXT NOT NULL,
    PRIMARY KEY (caller, key)
) WITHOUT ROWID;
-- The reports that are ready, by who is owed them. What became of each is in that one's journal.
CREATE TABLE debts (
    recipient TEXT NOT NULL,
    spawn TEXT NOT NULL,
    assignment TEXT NOT NULL,
    ready_ms INTEGER NOT NULL,
    PRIMARY KEY (spawn, assignment, recipient)
) WITHOUT ROWID;
CREATE INDEX debts_by_recipient ON debts (recipient);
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
    /// Request keys written to a journal whose index update failed (e.g. full disk), so retries
    /// are still deduplicated until SQLite catches up.
    unindexed_requests: RefCell<HashMap<(String, String), (String, String)>>,
    /// The rows of `debts` that may not be over yet, for whoever they were asked of. They are looked at after every
    /// change, and a long-lived lead has a thousand that are over.
    owed: RefCell<HashMap<String, Vec<Owed>>>,
}

/// Where a thread is, and how much of its journal is indexed.
pub struct Found {
    pub handle: String,
    pub project: String,
    pub offset: u64,
    /// It is marked as open.
    pub open: bool,
}

/// A call of the `meridian` tool from a TUI, by the process it runs in and its harness's ID of the call.
pub struct ToolCall<'a> {
    pub handle: &'a str,
    pub proc_num: u32,
    pub id: &'a str,
}

/// What a thread's journal adds up to.
pub struct Summary<'a> {
    pub handle: &'a str,
    pub project: &'a str,
    pub project_shared: bool,
    pub parent: Option<&'a str>,
    pub forked_from: Option<&'a str>,
    /// Never changes.
    pub from_threads: &'a [String],
    pub moved_from: Option<&'a str>,
    pub status: &'a str,
    pub harness: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub model: Option<&'a str>,
    pub work_dir_name: Option<&'a str>,
    pub description: Option<&'a str>,
    pub project_root: Option<&'a Path>,
    pub task_dir: Option<&'a Path>,
    pub cwd: Option<&'a Path>,
    pub alive: bool,
    pub open: bool,
    pub journal_offset: u64,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub started_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    pub idle_since_ms: Option<u64>,
    pub cache_deadline_ms: Option<u64>,
    pub native_id: Option<&'a str>,
    pub native_store: Option<&'a str>,
    pub waiting_permission: bool,
    pub terminal_label: Option<&'a str>,
    /// The ID of the machine that runs it, when that is another.
    pub runs_on: Option<&'a str>,
    /// The ID of the machine that has it run here, when that is another.
    pub started_for: Option<&'a str>,
    /// The key of the start in either case.
    pub start: Option<&'a str>,
    pub old_ids: &'a [String],
    pub imported: Option<ImportRow<'a>>,
    /// Its reports that the index may have otherwise, each with all who are owed it.
    pub debts: Vec<(Owed, Vec<String>)>,
    /// The chats on the screens of its own TUIs. Absent for a spawn, which has none.
    pub shows: Option<Vec<&'a str>>,
}

/// See [`KnownImport`].
pub struct ImportRow<'a> {
    pub chat: Option<&'a str>,
    pub spawn: Option<&'a str>,
    pub hash: &'a str,
    pub is_untouched: bool,
}

/// A thread that an ID may mean.
pub struct Named {
    pub handle: String,
    pub project: String,
    pub is_imported: bool,
    pub is_own: bool,
}

/// A thread in a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRow {
    pub handle: String,
    pub project: String,
    pub project_shared: bool,
    pub parent: Option<String>,
    pub forked_from: Option<String>,
    /// `chat` or `spawn`
    pub kind: String,
    pub status: String,
    pub harness: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub work_dir_name: Option<String>,
    pub description: Option<String>,
    pub project_root: Option<String>,
    pub task_dir: Option<String>,
    pub cwd: Option<String>,
    pub alive: bool,
    pub created_at: u64,
    pub updated_at: u64,
    /// Of its last process.
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub idle_since_ms: Option<u64>,
    pub cache_deadline_ms: Option<u64>,
    pub waiting_permission: bool,
    pub terminal_label: Option<String>,
    pub machine: Option<String>,
    pub started_for: Option<String>,
    pub start: Option<String>,
}

/// A thread's conversation, and where it is.
pub struct ConversationRow {
    pub harness: HarnessKind,
    pub store: String,
    pub project: String,
    pub project_root: Option<String>,
    pub conversation: Conversation,
}

#[derive(Debug, Clone, Copy)]
pub struct SpawnListFilter<'a> {
    pub project: Option<&'a str>,
    pub view: SpawnView,
    pub status: Option<&'a str>,
    pub work_dir_name: Option<&'a str>,
    pub limit: usize,
}

/// For a query: every CLI that this build knows. By these it can also use an index that begins with the harness.
fn known_harnesses() -> String {
    let names = HarnessKind::ALL.map(|it| format!("'{}'", it.name()));
    names.join(", ")
}

/// Those of other versions. A later one's too: it doesn't have what this build now adds to the journals, and its build would trust it.
/// Only once this version's is ready.
pub fn delete_others(state: &Path) -> io::Result<()> {
    for file in fs::read_dir(state)? {
        let file = file?;
        let name = file.file_name();
        let version = name.to_str().and_then(|name| {
            let (version, rest) = name.strip_prefix("index-v")?.split_once('.')?;
            let is_ours = ["sqlite3", "sqlite3-wal", "sqlite3-shm", "damaged"].contains(&rest);
            version.parse::<u32>().ok().filter(|_| is_ours)
        });
        if version.is_some_and(|version| version != VERSION) {
            fs::remove_file(file.path())?;
        }
    }
    Ok(())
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
                super::daemon_log!("{error}; it is built again");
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
        let index = Self {
            database,
            unindexed_requests: RefCell::default(),
            owed: RefCell::default(),
        };
        // Only the holder of `daemon.lock` opens it, so it is locked once and for all, and other programs
        // ask the daemon: `meridian doctor` may open the file itself only while that lock is free. The order
        // matters. Locked before WAL is on, SQLite keeps what would be the `-shm` file in memory.
        // A commit survives this program's death, though not the machine's.
        index.run(
            "PRAGMA busy_timeout = 5000;
            PRAGMA locking_mode = EXCLUSIVE;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;",
        )?;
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

    fn found(row: &Row) -> rusqlite::Result<Found> {
        Ok(Found {
            handle: row.get(0)?,
            project: row.get(1)?,
            offset: row.get(2)?,
            open: row.get(3)?,
        })
    }

    /// Whether a thread here is by the start with this key, over or not.
    pub fn has_start(&self, key: &str) -> io::Result<bool> {
        let query = "SELECT EXISTS (SELECT 1 FROM threads WHERE start = ?)";
        let found = self.database.query_row(query, [key], |row| row.get(0));
        found.map_err(failed)
    }

    pub fn find(&self, handle: &str) -> io::Result<Option<Found>> {
        let query = "SELECT handle, project, journal_offset, open FROM threads WHERE handle = ?";
        let found = self.database.query_row(query, [handle], Self::found);
        found.optional().map_err(failed)
    }

    /// The thread of a harness's own conversation (the one used last, if several share it). Another store of that harness may have one
    /// with the same ID, and whether it is another isn't in what was recorded alone ([`stores::is_same`]).
    pub fn find_by_native(
        &self,
        harness: &str,
        store: Option<&str>,
        native_id: &str,
    ) -> io::Result<Option<Found>> {
        let query = "SELECT handle, project, journal_offset, open, native_store FROM threads
            WHERE harness = ? AND native_id = ? ORDER BY updated_at DESC, created_at DESC, handle DESC";
        let mut query = self.database.prepare_cached(query).map_err(failed)?;
        let mut rows = query.query([harness, native_id]).map_err(failed)?;
        while let Some(row) = rows.next().map_err(failed)? {
            let recorded: Option<String> = row.get(4).map_err(failed)?;
            if stores::is_same(recorded.as_deref(), store) {
                return Self::found(row).map(Some).map_err(failed);
            }
        }
        Ok(None)
    }

    /// The reports that are ready for a thread, without those that are over, which stay so.
    pub fn owed_to(
        &self,
        recipient: &str,
        is_over: impl Fn(&Debt) -> bool,
    ) -> io::Result<Vec<Owed>> {
        let mut owed = self.owed.borrow_mut();
        if !owed.contains_key(recipient) {
            owed.insert(recipient.to_owned(), self.ever_owed_to(recipient)?);
        }
        let owed = owed.get_mut(recipient).expect("it was only just put there");
        owed.retain(|it| !is_over(&it.debt));
        Ok(owed.clone())
    }

    fn ever_owed_to(&self, recipient: &str) -> io::Result<Vec<Owed>> {
        let query = "SELECT spawn, assignment, ready_ms FROM debts WHERE recipient = ?";
        let mut query = self.database.prepare_cached(query).map_err(failed)?;
        let rows = query.query_map([recipient], |row| {
            Ok(Owed {
                debt: Debt {
                    spawn: row.get(0)?,
                    assignment: row.get(1)?,
                },
                ready_ms: Some(row.get(2)?),
            })
        });
        let rows = rows.map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    pub fn open_threads(&self) -> io::Result<Vec<Found>> {
        let query = "SELECT handle, project, journal_offset, open FROM threads WHERE open";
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

    /// Keeps request keys in memory when journaling succeeded but updating the index failed.
    pub fn remember_requests(&self, requests: &[RequestRecord]) {
        let mut cache = self.unindexed_requests.borrow_mut();
        for request in requests {
            let key = (request.caller.clone(), request.key.clone());
            cache
                .entry(key)
                .or_insert_with(|| (request.input_hash.clone(), request.answer.to_string()));
        }
    }

    pub fn request(&self, caller: &str, key: &str) -> io::Result<Option<(String, String)>> {
        if let Some(found) = self
            .unindexed_requests
            .borrow()
            .get(&(caller.to_owned(), key.to_owned()))
        {
            return Ok(Some(found.clone()));
        }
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

    /// Every thread there is, for an import.
    pub fn every_thread(&self) -> io::Result<Vec<Known>> {
        let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut query = self
                .database
                .prepare("SELECT handle, old_id FROM thread_aliases")
                .map_err(failed)?;
            let mut rows = query.query([]).map_err(failed)?;
            while let Some(row) = rows.next().map_err(failed)? {
                let handle: String = row.get(0).map_err(failed)?;
                let old_id: String = row.get(1).map_err(failed)?;
                aliases.entry(handle).or_default().push(old_id);
            }
        }
        let query = "SELECT handle, project, created_at, chat, spawn, hash, is_untouched
            FROM threads LEFT JOIN imports USING (handle)
            WHERE journal_offset > 0 OR status = 'unreadable'";
        let mut query = self.database.prepare(query).map_err(failed)?;
        let rows = query.query_map([], |row| {
            let handle: String = row.get(0)?;
            let imported = match row.get::<_, Option<String>>(5)? {
                None => None,
                Some(hash) => Some(KnownImport {
                    chat: row.get(3)?,
                    spawn: row.get(4)?,
                    hash,
                    is_untouched: row.get(6)?,
                }),
            };
            Ok(Known {
                old_ids: aliases.remove(&handle).unwrap_or_default(),
                handle,
                project: row.get(1)?,
                created_ms: row.get(2)?,
                imported,
            })
        });
        let rows = rows.map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// Before the journal of a thread that an import brings is put in place: the index knows nothing of it but that it is open, as after
    /// [`mark_open`](Self::mark_open). False when there is a thread that isn't the import's to replace.
    pub fn forget_import(&self, handle: &str, project: &str) -> io::Result<bool> {
        let transaction = self.database.unchecked_transaction().map_err(failed)?;
        let query = "SELECT is_untouched FROM threads LEFT JOIN imports USING (handle)
            WHERE handle = ? AND (journal_offset > 0 OR status = 'unreadable')";
        let found = transaction.query_row(query, [handle], |row| row.get::<_, Option<bool>>(0));
        if found
            .optional()
            .map_err(failed)?
            .is_some_and(|it| it != Some(true))
        {
            return Ok(false);
        }
        for table in ["threads", "thread_aliases", "successors", "imports"] {
            let statement = format!("DELETE FROM {table} WHERE handle = ?");
            let mut statement = transaction.prepare_cached(&statement).map_err(failed)?;
            statement.execute([handle]).map_err(failed)?;
        }
        self.mark_open(handle, project)?;
        transaction.commit().map_err(failed)?;
        Ok(true)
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
        let text = |path: Option<&Path>| path.map(|it| it.to_string_lossy().into_owned());
        let statement = "INSERT OR REPLACE INTO threads
            (handle, project, project_shared, parent, forked_from, status, harness, agent, model, work_dir_name,
             description, project_root, task_dir, cwd, alive, open, journal_offset, created_at, updated_at,
             started_at, ended_at, idle_since_ms, cache_deadline_ms, native_id, native_store,
             waiting_permission, terminal_label, machine, started_for, start)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";
        let mut statement = self.database.prepare_cached(statement).map_err(failed)?;
        let done = statement.execute(params![
            thread.handle,
            thread.project,
            thread.project_shared,
            thread.parent,
            thread.forked_from,
            thread.status,
            thread.harness,
            thread.agent,
            thread.model,
            thread.work_dir_name,
            thread.description,
            text(thread.project_root),
            text(thread.task_dir),
            text(thread.cwd),
            thread.alive,
            thread.open,
            thread.journal_offset,
            thread.created_ms,
            thread.updated_ms,
            thread.started_ms,
            thread.ended_ms,
            thread.idle_since_ms,
            thread.cache_deadline_ms,
            thread.native_id,
            thread.native_store,
            thread.waiting_permission,
            thread.terminal_label,
            thread.runs_on,
            thread.started_for,
            thread.start,
        ]);
        done.map_err(failed)?;
        for old_id in thread.old_ids {
            let statement = "INSERT OR REPLACE INTO thread_aliases VALUES (?, ?, ?)";
            let mut statement = self.database.prepare_cached(statement).map_err(failed)?;
            let done = statement.execute([old_id, thread.project, thread.handle]);
            done.map_err(failed)?;
        }
        if let Some(it) = &thread.imported {
            let statement = "INSERT OR REPLACE INTO imports VALUES (?, ?, ?, ?, ?)";
            let mut statement = self.database.prepare_cached(statement).map_err(failed)?;
            let done = statement.execute(params![
                thread.handle,
                it.chat,
                it.spawn,
                it.hash,
                it.is_untouched,
            ]);
            done.map_err(failed)?;
        }
        let from = thread.from_threads.iter().map(String::as_str);
        let sources = from.map(|it| (it, Relation::From));
        let sources = sources.chain(thread.moved_from.map(|it| (it, Relation::Moved)));
        for (source, relation) in sources.chain(thread.forked_from.map(|it| (it, Relation::Fork))) {
            let statement = "INSERT OR IGNORE INTO successors VALUES (?, ?, ?)";
            let mut statement = self.database.prepare_cached(statement).map_err(failed)?;
            let done = statement.execute([source, thread.handle, relation.name()]);
            done.map_err(failed)?;
        }
        for (Owed { debt, ready_ms }, recipients) in &thread.debts {
            let statement = "DELETE FROM debts WHERE spawn = ? AND assignment = ?";
            let mut statement = self.database.prepare_cached(statement).map_err(failed)?;
            let done = statement.execute([&debt.spawn, &debt.assignment]);
            done.map_err(failed)?;
            let statement = "INSERT INTO debts VALUES (?, ?, ?, ?)";
            let mut statement = self.database.prepare_cached(statement).map_err(failed)?;
            for recipient in recipients {
                let values = params![recipient, debt.spawn, debt.assignment, ready_ms];
                statement.execute(values).map_err(failed)?;
            }
        }
        if let Some(shows) = &thread.shows {
            let statement = "DELETE FROM screens WHERE shown_by = ?";
            let done = self.database.execute(statement, [thread.handle]);
            done.map_err(failed)?;
            for shown in shows {
                let statement = "INSERT OR IGNORE INTO screens (handle, shown_by) VALUES (?, ?)";
                let done = self.database.execute(statement, [shown, thread.handle]);
                done.map_err(failed)?;
            }
        }
        transaction.map_or(Ok(()), |it| it.commit().map_err(failed))?;
        let mut owed = self.owed.borrow_mut();
        for (it, recipients) in &thread.debts {
            for (recipient, owed) in &mut *owed {
                owed.retain(|known| known.debt != it.debt);
                if recipients.contains(recipient) {
                    owed.push(it.clone());
                }
            }
        }
        if !requests.is_empty() {
            let mut cache = self.unindexed_requests.borrow_mut();
            for request in requests {
                cache.remove(&(request.caller.clone(), request.key.clone()));
            }
        }
        Ok(())
    }
}

/// Lists, from the index alone: none reads a journal. The latest come first.
impl Index {
    fn row(row: &Row) -> rusqlite::Result<ThreadRow> {
        Ok(ThreadRow {
            handle: row.get("handle")?,
            project: row.get("project")?,
            project_shared: row.get("project_shared")?,
            parent: row.get("parent")?,
            forked_from: row.get("forked_from")?,
            kind: row.get("kind")?,
            status: row.get("status")?,
            harness: row.get("harness")?,
            agent: row.get("agent")?,
            model: row.get("model")?,
            work_dir_name: row.get("work_dir_name")?,
            description: row.get("description")?,
            project_root: row.get("project_root")?,
            task_dir: row.get("task_dir")?,
            cwd: row.get("cwd")?,
            alive: row.get("alive")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            started_at: row.get("started_at")?,
            ended_at: row.get("ended_at")?,
            idle_since_ms: row.get("idle_since_ms")?,
            cache_deadline_ms: row.get("cache_deadline_ms")?,
            waiting_permission: row.get("waiting_permission")?,
            terminal_label: row.get("terminal_label")?,
            machine: row.get("machine")?,
            started_for: row.get("started_for")?,
            start: row.get("start")?,
        })
    }

    /// Those that meet every condition. The values are for the conditions' placeholders, in order.
    fn list(
        &self,
        conditions: &[&str],
        values: Vec<&dyn ToSql>,
        limit: Option<usize>,
    ) -> io::Result<Vec<ThreadRow>> {
        let limit = limit.map_or(-1, |limit| i64::try_from(limit).unwrap_or(i64::MAX));
        let values = values.into_iter().chain([&limit as &dyn ToSql]);
        let query = format!(
            "SELECT * FROM listed WHERE {} ORDER BY updated_at DESC LIMIT ?",
            conditions.join(" AND ")
        );
        let mut query = self.database.prepare_cached(&query).map_err(failed)?;
        let rows = query.query_map(params_from_iter(values), Self::row);
        rows.map_err(failed)?
            .collect::<Result<_, _>>()
            .map_err(failed)
    }

    /// The spawns that aren't over, and the chats that a TUI shows.
    pub fn list_live(&self, project: Option<&str>) -> io::Result<Vec<ThreadRow>> {
        let (spawn_filter, outer_filter, values): (&str, &str, Vec<&dyn ToSql>) = match &project {
            Some(project) => (
                "AND project = ?1",
                "WHERE listed.project = ?1",
                vec![project],
            ),
            None => ("", "", Vec::new()),
        };
        let query = format!(
            "WITH live(handle) AS (
                SELECT handle FROM threads WHERE alive AND kind = 'spawn' {spawn_filter}
                UNION
                SELECT handle FROM screens
             )
             SELECT listed.* FROM live CROSS JOIN listed ON listed.handle = live.handle
             {outer_filter}
             ORDER BY listed.updated_at DESC"
        );
        let mut query = self.database.prepare_cached(&query).map_err(failed)?;
        let rows = query.query_map(params_from_iter(values), Self::row);
        rows.map_err(failed)?
            .collect::<Result<_, _>>()
            .map_err(failed)
    }

    /// Also says how many there are without the limit.
    pub fn list_spawns(&self, filter: SpawnListFilter) -> io::Result<(Vec<ThreadRow>, usize)> {
        let mut conditions = vec!["kind = 'spawn'"];
        let mut values: Vec<&dyn ToSql> = Vec::new();
        if filter.view == SpawnView::Active {
            conditions.push("alive");
        }
        let wanted = [
            ("project = ?", &filter.project),
            ("status = ?", &filter.status),
            ("work_dir_name = ?", &filter.work_dir_name),
        ];
        for (condition, value) in wanted {
            if let Some(value) = value {
                conditions.push(condition);
                values.push(value);
            }
        }
        let rows = self.list(&conditions, values.clone(), Some(filter.limit))?;
        if rows.len() < filter.limit {
            let count = rows.len();
            return Ok((rows, count));
        }
        let query = format!(
            "SELECT count(*) FROM listed WHERE {}",
            conditions.join(" AND ")
        );
        let mut query = self.database.prepare_cached(&query).map_err(failed)?;
        let count = query.query_row(params_from_iter(values), |row| row.get(0));
        Ok((rows, count.map_err(failed)?))
    }

    /// The spawns for which [`State::is_warm_or_live`](super::state::State::is_warm_or_live) holds.
    pub fn list_non_cold_headless(
        &self,
        now_ms: u64,
        fallback_ttl_ms: u64,
    ) -> io::Result<Vec<ThreadRow>> {
        let warm_since = now_ms.saturating_sub(fallback_ttl_ms);
        let conditions = [
            "kind = 'spawn'",
            "(alive OR cache_deadline_ms > ? OR cache_deadline_ms IS NULL AND updated_at > ?)",
        ];
        self.list(&conditions, vec![&now_ms, &warm_since], None)
    }

    /// Where the project's threads on this machine have worked, the latest first.
    pub fn roots_of(&self, project: &str) -> io::Result<Vec<PathBuf>> {
        let query = "SELECT project_root FROM threads
            WHERE project = ? AND project_shared AND project_root IS NOT NULL
            GROUP BY project_root ORDER BY max(updated_at) DESC";
        let mut query = self.database.prepare_cached(query).map_err(failed)?;
        let rows = query.query_map([project], |row| row.get::<_, String>(0));
        let rows = rows.map_err(failed)?;
        rows.map(|it| it.map(PathBuf::from))
            .collect::<Result<_, _>>()
            .map_err(failed)
    }

    /// The threads that came from this one, and how. One on another machine is `<machine ID>/p7`.
    pub fn came_from(&self, source: &str) -> io::Result<Vec<(String, Relation)>> {
        let query = "SELECT handle, relation FROM successors WHERE source = ?";
        let mut query = self.database.prepare_cached(query).map_err(failed)?;
        let rows = query.query_map([source], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)));
        let rows = rows.map_err(failed)?.map(|row| {
            let (handle, relation) = row.map_err(failed)?;
            let relation = Relation::named(&relation);
            relation
                .map(|it| (handle, it))
                .ok_or_else(|| io::Error::other("the index: a relation that nobody knows"))
        });
        rows.collect()
    }

    pub fn listed(&self, handle: &str) -> io::Result<Option<ThreadRow>> {
        Ok(self.list(&["handle = ?"], vec![&handle], Some(1))?.pop())
    }

    /// The threads that an ID may mean by its handle or by what Python Meridian called it.
    /// Ordered so that the thread whose own ID it is comes first, then aliases by most recently used.
    pub fn named(&self, id: &str) -> io::Result<Vec<Named>> {
        let query = "WITH named(handle) AS (
                SELECT ?1 UNION SELECT handle FROM thread_aliases WHERE old_id = ?1
            )
            SELECT t.handle, t.project, i.hash IS NOT NULL,
                   (t.handle = ?1
                    OR (t.kind = 'chat' AND i.chat IS ?1)
                    OR (t.kind = 'spawn' AND i.spawn IS ?1)) AS is_own
            FROM named
            CROSS JOIN threads t USING (handle)
            LEFT JOIN imports i USING (handle)
            ORDER BY is_own DESC, t.updated_at DESC, t.created_at DESC, t.handle DESC";
        let mut query = self.database.prepare_cached(query).map_err(failed)?;
        let rows = query.query_map([id], |row| {
            Ok(Named {
                handle: row.get(0)?,
                project: row.get(1)?,
                is_imported: row.get(2)?,
                is_own: row.get(3)?,
            })
        });
        let rows = rows.map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// Those of these projects, or of all without one, whose store is known, from the handle after this one on.
    pub fn list_conversations(
        &self,
        projects: &[String],
        work_dir_name: Option<&str>,
        after: &str,
        limit: usize,
    ) -> io::Result<Vec<ConversationRow>> {
        let marks = vec!["?"; projects.len()].join(", ");
        let in_projects = match projects {
            [] => String::new(),
            _ => format!("AND project IN ({marks})"),
        };
        let query = format!(
            "SELECT handle, harness, native_store, project, project_root, native_id, updated_at, alive
             FROM threads
             WHERE handle > ?1 AND harness IN ({}) AND (?2 IS NULL OR work_dir_name = ?2) {in_projects}
                 AND native_id IS NOT NULL AND native_store IS NOT NULL AND machine IS NULL
             ORDER BY handle LIMIT {limit}",
            known_harnesses()
        );
        let mut values: Vec<&dyn ToSql> = vec![&after, &work_dir_name];
        values.extend(projects.iter().map(|it| it as &dyn ToSql));
        let mut query = self.database.prepare_cached(&query).map_err(failed)?;
        let rows = query.query_map(params_from_iter(values), |row| {
            let harness: String = row.get(1)?;
            let (store, project, project_root) = (row.get(2)?, row.get(3)?, row.get(4)?);
            let conversation = Conversation {
                handle: row.get(0)?,
                id: row.get(5)?,
                updated_ms: row.get(6)?,
                alive: row.get(7)?,
            };
            Ok(ConversationRow {
                harness: HarnessKind::named(&harness).ok_or(rusqlite::Error::InvalidQuery)?,
                store,
                project,
                project_root,
                conversation,
            })
        });
        let rows = rows.map_err(failed)?;
        rows.collect::<Result<_, _>>().map_err(failed)
    }

    /// Only of what runs here: another machine's have IDs of their own there. Where several threads share the same conversation
    /// (same harness and store), returns the one used last; different stores with the same ID stay distinct.
    pub fn with_conversation(&self, native_id: &str) -> io::Result<Vec<String>> {
        let query = format!(
            "SELECT handle, harness, native_store FROM threads
             WHERE harness IN ({}) AND native_id = ? AND machine IS NULL
             ORDER BY updated_at DESC, created_at DESC, handle DESC",
            known_harnesses()
        );
        let mut query = self.database.prepare_cached(&query).map_err(failed)?;
        let mut rows = query.query([native_id]).map_err(failed)?;
        let mut found: Vec<(String, Option<String>, Option<String>)> = Vec::new();
        while let Some(row) = rows.next().map_err(failed)? {
            let handle: String = row.get(0).map_err(failed)?;
            let harness: Option<String> = row.get(1).map_err(failed)?;
            let store: Option<String> = row.get(2).map_err(failed)?;
            let seen = found
                .iter()
                .any(|(_, h, s)| *h == harness && stores::is_same(s.as_deref(), store.as_deref()));
            if !seen {
                found.push((handle, harness, store));
            }
        }
        let mut handles: Vec<_> = found.into_iter().map(|(handle, _, _)| handle).collect();
        handles.sort();
        Ok(handles)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(handle: &str, open: bool, offset: u64) -> Summary<'_> {
        Summary {
            handle,
            project: "default",
            project_shared: false,
            parent: None,
            forked_from: None,
            from_threads: &[],
            moved_from: None,
            status: "running",
            harness: Some("claude"),
            agent: None,
            model: None,
            work_dir_name: None,
            description: None,
            project_root: None,
            task_dir: None,
            cwd: None,
            alive: open,
            open,
            journal_offset: offset,
            created_ms: 1,
            updated_ms: 2,
            started_ms: None,
            ended_ms: None,
            idle_since_ms: None,
            cache_deadline_ms: None,
            native_id: None,
            native_store: None,
            waiting_permission: false,
            terminal_label: None,
            runs_on: None,
            started_for: None,
            start: None,
            old_ids: &[],
            imported: None,
            debts: Vec::new(),
            shows: None,
        }
    }

    #[test]
    fn handles_with_different_prefixes_coexist() {
        let dir = tempfile::tempdir().unwrap();
        let (index, empty) = Index::open(dir.path()).unwrap();
        assert!(empty);

        index.mark_open("p1", "default").unwrap();
        index.mark_open("c1", "default").unwrap();
        index.update(&summary("p1", true, 10), &[]).unwrap();
        index.update(&summary("c1", true, 20), &[]).unwrap();
        index.update(&summary("p12", false, 30), &[]).unwrap();

        let p1 = index.find("p1").unwrap().unwrap();
        assert_eq!(p1.handle, "p1");
        assert_eq!(p1.offset, 10);

        let c1 = index.find("c1").unwrap().unwrap();
        assert_eq!(c1.handle, "c1");
        assert_eq!(c1.offset, 20);

        let mut open: Vec<_> = index
            .open_threads()
            .unwrap()
            .into_iter()
            .map(|found| found.handle)
            .collect();
        open.sort();
        assert_eq!(open, vec!["c1", "p1"]);
    }

    #[test]
    fn a_report_is_owed_to_those_that_the_thread_named_last() {
        let dir = tempfile::tempdir().unwrap();
        let (index, _) = Index::open(dir.path()).unwrap();
        let debt = Debt {
            spawn: "p3".to_owned(),
            assignment: "a".to_owned(),
        };
        let owed = Owed {
            debt,
            ready_ms: Some(1),
        };
        let names = |recipients: &[&str]| {
            let recipients = recipients.iter().map(|it| (*it).to_owned()).collect();
            let mut summary = summary("p3", false, 10);
            summary.debts = vec![(owed.clone(), recipients)];
            index.update(&summary, &[]).unwrap();
        };
        index.owed_to("p1", |_| false).unwrap();
        for recipients in [&["p1", "p2"][..], &["p2"], &["p1"], &[]] {
            names(recipients);
            for recipient in ["p1", "p2"] {
                let expected = recipients.contains(&recipient).then(|| owed.clone());
                let in_memory = index.owed_to(recipient, |_| false).unwrap();
                assert_eq!(in_memory, Vec::from_iter(expected.clone()));
                let on_disk = index.ever_owed_to(recipient).unwrap();
                assert_eq!(on_disk, Vec::from_iter(expected));
            }
        }
    }

    #[test]
    fn unindexed_requests_deduplicate_until_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let (index, _) = Index::open(dir.path()).unwrap();
        let record = RequestRecord {
            caller: "p1".to_owned(),
            key: "k1".to_owned(),
            input_hash: "h1".to_owned(),
            answer: serde_json::json!({"ok": true}),
        };

        index.remember_requests(std::slice::from_ref(&record));
        let found = index.request("p1", "k1").unwrap().unwrap();
        assert_eq!(found.0, "h1");
        assert_eq!(found.1, r#"{"ok":true}"#);

        index.update(&summary("p1", true, 10), &[record]).unwrap();
        assert!(index.unindexed_requests.borrow().is_empty());
        let found = index.request("p1", "k1").unwrap().unwrap();
        assert_eq!(found.0, "h1");
        assert_eq!(found.1, r#"{"ok":true}"#);
    }

    #[test]
    fn list_live_and_list_spawns_use_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let (index, _) = Index::open(dir.path()).unwrap();
        let plan = |sql: &str| -> Vec<String> {
            let mut stmt = index
                .database
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            stmt.query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };

        let live_all = plan(
            "WITH live(handle) AS (
                SELECT handle FROM threads WHERE alive AND kind = 'spawn'
                UNION
                SELECT handle FROM screens
             )
             SELECT listed.* FROM live CROSS JOIN listed ON listed.handle = live.handle
             ORDER BY listed.updated_at DESC",
        );
        assert!(
            live_all.iter().any(|p| p.contains("threads_live_updated")),
            "{live_all:?}"
        );
        assert!(
            live_all.iter().all(|p| !p.contains("threads_by_updated")),
            "{live_all:?}"
        );

        let live_project = plan(
            "WITH live(handle) AS (
                SELECT handle FROM threads WHERE alive AND kind = 'spawn' AND project = 'proj'
                UNION
                SELECT handle FROM screens
             )
             SELECT listed.* FROM live CROSS JOIN listed ON listed.handle = live.handle
             WHERE listed.project = 'proj'
             ORDER BY listed.updated_at DESC",
        );
        assert!(
            live_project
                .iter()
                .any(|p| p.contains("threads_live_project_updated")),
            "{live_project:?}"
        );
        assert!(
            live_project
                .iter()
                .all(|p| !p.contains("threads_by_project_updated")),
            "{live_project:?}"
        );

        let spawns_all =
            plan("SELECT * FROM listed WHERE kind = 'spawn' ORDER BY updated_at DESC LIMIT 20");
        assert!(
            spawns_all
                .iter()
                .any(|p| p.contains("threads_spawns_updated")),
            "{spawns_all:?}"
        );
        assert!(
            spawns_all.iter().all(|p| !p.contains("TEMP B-TREE")),
            "{spawns_all:?}"
        );

        let spawns_count = plan("SELECT count(*) FROM listed WHERE kind = 'spawn'");
        assert!(
            spawns_count
                .iter()
                .any(|p| p.contains("threads_spawns_updated")),
            "{spawns_count:?}"
        );

        let spawns_active = plan(
            "SELECT * FROM listed WHERE kind = 'spawn' AND alive ORDER BY updated_at DESC LIMIT 20",
        );
        assert!(
            spawns_active
                .iter()
                .any(|p| p.contains("threads_active_spawns_updated")),
            "{spawns_active:?}"
        );
        assert!(
            spawns_active.iter().all(|p| !p.contains("TEMP B-TREE")),
            "{spawns_active:?}"
        );

        let spawns_project_count =
            plan("SELECT count(*) FROM listed WHERE kind = 'spawn' AND project = 'proj'");
        assert!(
            spawns_project_count
                .iter()
                .any(|p| p.contains("threads_project_spawns_updated")),
            "{spawns_project_count:?}"
        );
    }
}
