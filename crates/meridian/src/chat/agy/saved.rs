//! What `agy` has saved of a conversation, which is a SQLite database of its own. It is only read, and opened anew each time: `agy` closes an
//! idle one, and nothing of ours may stay beside it ([`read`]).

use meridian_engine::adapter::agy_tui::{self, End, Look, Mark, Open, Saved, Seen, read_end};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, params};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

/// `agy` keeps others out only for an instant, as when it closes the database.
const BUSY_LIMIT: Duration = Duration::from_millis(200);

/// Longer than it takes `agy` to save something, and less than the 20 seconds after which it closes an idle database.
const SETTLED: Duration = Duration::from_secs(10);

const PROMPT: i64 = 14;
const RESPONSE: i64 = 15;
/// A summary, with which the model goes on in the place of all before it.
const CHECKPOINT: i64 = 23;

/// Where it saves this one. `persons` is their `~/.gemini`.
pub fn of(persons: &Path, native_id: &str) -> PathBuf {
    let directory = persons.join(agy_tui::CONVERSATIONS);
    directory.join(format!("{native_id}.db"))
}

/// The conversations that it has saved there.
pub fn all(persons: &Path) -> io::Result<BTreeSet<String>> {
    let files = match std::fs::read_dir(persons.join(agy_tui::CONVERSATIONS)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        files => files?,
    };
    let mut all = BTreeSet::new();
    for file in files {
        let path = PathBuf::from(file?.file_name());
        if path.extension() == Some(OsStr::new("db"))
            && let Some(native_id) = path.file_stem().and_then(OsStr::to_str)
        {
            all.insert(native_id.to_owned());
        }
    }
    Ok(all)
}

/// Whether something may have been saved since. `agy` writes all to a log beside the database first, which is there while somebody has that
/// open. So until it is gone only its size and time count: `agy` changes the database too as it closes that, which brings nothing new.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    is_open: bool,
    /// None: nothing is saved.
    last: Option<(u64, SystemTime)>,
}

impl Stamp {
    pub fn is_there(&self) -> bool {
        self.last.is_some()
    }

    /// What was read since stays so for as long as this does. Not at once: SQLite waits for the disk between writing to the log and showing that
    /// to whoever reads.
    pub fn is_settled(&self) -> bool {
        let age = self.last.map(|it| it.1.elapsed());
        age.is_none_or(|it| it.is_ok_and(|it| it > SETTLED))
    }
}

pub fn stamp(path: &Path) -> Stamp {
    let of = |path: &Path| {
        let file = path.metadata().ok()?;
        Some((file.len(), file.modified().ok()?))
    };
    let log = of(&path.with_extension("db-wal"));
    Stamp {
        is_open: log.is_some(),
        last: log.or_else(|| of(path)),
    }
}

/// All at one instant. A connection makes two files beside a database that nobody has open, and one that only reads can't remove them. So such a
/// database is opened as one that nobody writes to. Should `agy` open or close it at that moment, all of this begins anew: SQLite itself would
/// wait until `agy` has closed it, and then make the two.
fn read<T>(path: &Path, what: impl Fn(&Connection) -> io::Result<T>) -> io::Result<T> {
    let start = Instant::now();
    loop {
        let before = stamp(path);
        let found = open(path, before.is_open).and_then(|mut saved| {
            let saved = saved.transaction()?;
            // Only this takes the lock.
            saved.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
            Ok(what(&saved))
        });
        let is_busy =
            |it: &rusqlite::Error| it.sqlite_error_code() == Some(ErrorCode::DatabaseBusy);
        if found.as_ref().is_err_and(is_busy) && start.elapsed() < BUSY_LIMIT {
            sleep(BUSY_LIMIT / 100);
        } else if before.is_open || stamp(path) == before {
            return found.map_err(io::Error::other)?;
        }
    }
}

fn open(path: &Path, is_open: bool) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let saved = match is_open {
        true => Connection::open_with_flags(path, flags)?,
        false => {
            let uri = format!("{}?immutable=1", uri(path));
            Connection::open_with_flags(uri, flags | OpenFlags::SQLITE_OPEN_URI)?
        }
    };
    saved.busy_timeout(Duration::ZERO)?;
    Ok(saved)
}

fn uri(path: &Path) -> String {
    let mut uri = "file:".to_owned();
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'\\' if cfg!(windows) => uri.push('/'),
            b'/' | b':' | b'.' | b'-' | b'_' => uri.push(char::from(*byte)),
            it if it.is_ascii_alphanumeric() => uri.push(char::from(*it)),
            it => uri.push_str(&format!("%{it:02X}")),
        }
    }
    // Two slashes begin the name of a machine, which is empty here.
    match uri.starts_with("file:/") {
        true => uri.replacen(':', "://", 1),
        false => uri,
    }
}

/// A new `agy` may keep one of them in another way, and the others count all the same.
pub fn look(path: &Path, look: &Look) -> Seen {
    let seen = read(path, |saved| {
        let ended = ended(saved, look.since).ok();
        let last = ended.as_ref().map(|it| it.last().copied());
        let since = look
            .since
            .or(last.map(|it| it.map_or(Mark::NONE, |it| it.0)));
        Ok(Seen {
            prompts: since.and_then(|it| prompts(saved, it.step).ok()),
            offers: offers(saved, &look.offers).ok(),
            ended,
        })
    });
    seen.unwrap_or_default()
}

/// Whether it is there, for whoever wasn't there when it was given.
pub fn find(path: &Path, offer: &str) -> io::Result<Saved> {
    read(path, |it| of_offer(it, -1, offer).map_err(io::Error::other))
}

/// No turn in it has ended yet. A new one may not even have its file.
pub fn has_just_begun(path: &Path) -> io::Result<bool> {
    if !path.try_exists()? {
        return Ok(true);
    }
    Ok(read(path, |it| ended(it, None))?.is_empty())
}

/// From the last one back, as [`Seen::ended`] says.
fn ended(saved: &Connection, since: Option<Mark>) -> io::Result<Vec<(Mark, End)>> {
    let ask = "SELECT idx, data FROM executor_metadata ORDER BY idx DESC";
    let mut turns = saved.prepare(ask).map_err(io::Error::other)?;
    let mut turns = turns.query([]).map_err(io::Error::other)?;
    let mut ended = Vec::new();
    while let Some(turn) = turns.next().map_err(io::Error::other)? {
        let data: Vec<u8> = turn.get(1).map_err(io::Error::other)?;
        let (end, step) = read_end(&data)
            .ok_or_else(|| io::Error::other("agy saves the end of a turn in another way now"))?;
        let turn = turn.get(0).map_err(io::Error::other)?;
        ended.push((Mark { turn, step }, end));
        if end != End::Compacted && since.is_none_or(|it| turn <= it.turn) {
            break;
        }
    }
    ended.reverse();
    Ok(ended)
}

fn prompts(saved: &Connection, after: i64) -> rusqlite::Result<Vec<i64>> {
    let ask = "SELECT idx FROM steps WHERE idx > ?1 AND step_type = ?2 ORDER BY idx";
    let mut steps = saved.prepare(ask)?;
    let steps = steps.query_map([after, PROMPT], |it| it.get(0))?;
    steps.collect()
}

/// If there are none, whether any could be found: then nothing is given that nobody could look for later.
fn offers(saved: &Connection, offers: &[Open]) -> rusqlite::Result<Vec<Saved>> {
    if offers.is_empty() {
        of_offer(saved, i64::MAX, "")?;
    }
    let offers = offers.iter();
    offers
        .map(|it| of_offer(saved, it.since.step, &it.offer))
        .collect()
}

/// The end of its text names it, and nothing else has that before the agent has read it.
fn of_offer(saved: &Connection, after: i64, offer: &str) -> rusqlite::Result<Saved> {
    let ask =
        "SELECT idx FROM steps WHERE idx > ?1 AND instr(step_payload, ?2) ORDER BY idx LIMIT 1";
    let mut step = saved.prepare(ask)?;
    let ask =
        "SELECT step_type FROM steps WHERE idx > ?1 AND step_type IN (?2, ?3) ORDER BY idx LIMIT 1";
    let mut next = saved.prepare(ask)?;
    let mark = format!("[meridian:{offer}]");
    let step = step.query_row(params![after, mark.as_bytes()], |it| it.get::<_, i64>(0));
    let Some(step) = step.optional()? else {
        return Ok(Saved::No);
    };
    let next = next.query_row(params![step, RESPONSE, CHECKPOINT], |it| it.get(0));
    Ok(match next.optional()? {
        None => Saved::Yes,
        Some(CHECKPOINT) => Saved::Compacted,
        Some(_) => Saved::Answered,
    })
}
