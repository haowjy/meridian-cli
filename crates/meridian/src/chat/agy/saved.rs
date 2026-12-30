//! What `agy` has saved of a conversation, which is a SQLite database of its own. It is only read, and opened anew for each look: once
//! nobody has it open, `agy` tidies up beside it.

use meridian_engine::adapter::agy_tui::{self, End, Look, Mark, Open, Saved, Seen, read_end};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `agy` writes for an instant only, and no try of ours ever had to wait for it.
const BUSY_LIMIT: Duration = Duration::from_millis(200);

const PROMPT: i64 = 14;
const RESPONSE: i64 = 15;
/// A summary, with which the model goes on in the place of all before it.
const CHECKPOINT: i64 = 23;

/// Where it saves this one. `persons` is their `~/.gemini`.
pub fn of(persons: &Path, native_id: &str) -> PathBuf {
    let directory = persons.join(agy_tui::CONVERSATIONS);
    directory.join(format!("{native_id}.db"))
}

/// Whether somebody has it open, and so may save something. `agy` closes it some 20 seconds after a turn, and each look from then on would leave
/// files beside it that `agy` had tidied away. After a kill they stay too.
pub fn is_open(path: &Path) -> bool {
    path.with_extension("db-wal").exists()
}

fn open(path: &Path) -> io::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let saved = Connection::open_with_flags(path, flags).map_err(io::Error::other)?;
    saved.busy_timeout(BUSY_LIMIT).map_err(io::Error::other)?;
    Ok(saved)
}

/// All at one instant. A new `agy` may keep one of them in another way, and the others count all the same.
pub fn look(path: &Path, look: &Look) -> Seen {
    let read = || -> io::Result<Seen> {
        let mut saved = open(path)?;
        let saved = saved.transaction().map_err(io::Error::other)?;
        let ended = ended(&saved, look.since).ok();
        let last = ended.as_ref().map(|it| it.last().copied());
        let since = look
            .since
            .or(last.map(|it| it.map_or(Mark::NONE, |it| it.0)));
        Ok(Seen {
            prompts: since.and_then(|it| prompts(&saved, it.step).ok()),
            offers: offers(&saved, &look.offers).ok(),
            ended,
        })
    };
    read().unwrap_or_default()
}

/// Whether it is there, for whoever wasn't there when it was given.
pub fn find(path: &Path, offer: &str) -> io::Result<Saved> {
    of_offer(&open(path)?, -1, offer).map_err(io::Error::other)
}

/// No turn in it has ended yet. A new one may not even have its file.
pub fn has_just_begun(path: &Path) -> io::Result<bool> {
    if !path.try_exists()? {
        return Ok(true);
    }
    Ok(ended(&open(path)?, None)?.is_empty())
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
