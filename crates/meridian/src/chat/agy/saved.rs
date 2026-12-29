//! What `agy` has saved of a conversation, which is a SQLite database of its own. It is only read, and opened anew for each look: once
//! nobody has it open, `agy` tidies up beside it.

use meridian_engine::adapter::agy_tui::{Before, End, Mark, Saved, Seen, Watch, read_end};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::io;
use std::path::Path;
use std::time::Duration;

/// `agy` writes for an instant only, and no try of ours ever had to wait for it.
const BUSY_LIMIT: Duration = Duration::from_millis(200);

const PROMPT: i64 = 14;
const RESPONSE: i64 = 15;
/// A summary, with which the model goes on in the place of all before it.
const CHECKPOINT: i64 = 23;

fn open(path: &Path) -> io::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let saved = Connection::open_with_flags(path, flags).map_err(io::Error::other)?;
    saved.busy_timeout(BUSY_LIMIT).map_err(io::Error::other)?;
    Ok(saved)
}

fn end(saved: &[u8]) -> io::Result<(End, i64)> {
    read_end(saved)
        .ok_or_else(|| io::Error::other("agy saves the end of a turn in another way now"))
}

/// Asked before a call of the model, when the person's prompt is saved already.
pub fn before(path: &Path) -> io::Result<Before> {
    let saved = open(path)?;
    let ask = "SELECT idx, data FROM executor_metadata ORDER BY idx DESC";
    let mut turns = saved.prepare(ask).map_err(io::Error::other)?;
    let mut turns = turns.query([]).map_err(io::Error::other)?;
    let (mut last, mut how) = (None, None);
    while let Some(turn) = turns.next().map_err(io::Error::other)? {
        let data: Vec<u8> = turn.get(1).map_err(io::Error::other)?;
        let (end, step) = end(&data)?;
        let turn = turn.get(0).map_err(io::Error::other)?;
        last.get_or_insert(Mark { turn, step });
        if end != End::Compacted {
            how = Some(end);
            break;
        }
    }
    let mark = last.unwrap_or(Mark::NONE);
    Ok(Before {
        mark,
        was_stopped: how == Some(End::Stopped),
        has_prompt: has_prompt(&saved, mark.step, None)?,
    })
}

/// Between these steps, the last of them included.
fn has_prompt(saved: &Connection, after: i64, until: Option<i64>) -> io::Result<bool> {
    let ask = "SELECT EXISTS (SELECT 1 FROM steps WHERE idx > ?1 AND idx <= ?2 AND step_type = ?3)";
    let row = params![after, until.unwrap_or(i64::MAX), PROMPT];
    let has = saved.query_row(ask, row, |it| it.get(0));
    has.map_err(io::Error::other)
}

pub fn look(path: &Path, watch: &Watch) -> io::Result<Seen> {
    let saved = open(path)?;
    // Asked first: all that a turn has was saved before its end was.
    let ask = "SELECT data FROM executor_metadata WHERE idx > ?1 ORDER BY idx LIMIT 1";
    let data = saved.query_row(ask, [watch.since.turn], |it| it.get::<_, Vec<u8>>(0));
    let data = data.optional().map_err(io::Error::other)?;
    let end = data.map(|it| end(&it)).transpose()?;
    let state = match &watch.offer {
        None => Saved::No,
        Some(offer) => of_offer(&saved, watch.since.step, offer).map_err(io::Error::other)?,
    };
    Ok(Seen {
        end: end.map(|it| it.0),
        has_prompt: has_prompt(&saved, watch.since.step, end.map(|it| it.1))?,
        saved: state,
    })
}

/// The end of its text names it, and nothing else has that before the agent has read it.
fn of_offer(saved: &Connection, after: i64, offer: &str) -> rusqlite::Result<Saved> {
    let ask =
        "SELECT idx FROM steps WHERE idx > ?1 AND instr(step_payload, ?2) ORDER BY idx LIMIT 1";
    let mark = format!("[meridian:{offer}]");
    let step = saved.query_row(ask, params![after, mark.as_bytes()], |it| {
        it.get::<_, i64>(0)
    });
    let Some(step) = step.optional()? else {
        return Ok(Saved::No);
    };
    let ask =
        "SELECT step_type FROM steps WHERE idx > ?1 AND step_type IN (?2, ?3) ORDER BY idx LIMIT 1";
    let next = saved.query_row(ask, params![step, RESPONSE, CHECKPOINT], |it| it.get(0));
    Ok(match next.optional()? {
        None => Saved::Yes,
        Some(CHECKPOINT) => Saved::Compacted,
        Some(_) => Saved::Answered,
    })
}
