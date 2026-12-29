//! What Meridian gives a conversation of Codex's: how it goes in, which errors prove that it didn't, and how it is found in the
//! thread's file.
//!
//! **Codex cuts a long entry in the middle, in silence**, by a limit that depends on the model and the person's
//! configuration. So an offer goes in as short parts, each with a mark of its own at its end.

use crate::ExitOutcome;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;

/// Whole for every model, also for one that Codex doesn't know: it gets 10,000 bytes for an entry.
const LONGEST_PART: usize = 4_000;
/// Of the person's own limit. With less, hardly more than the marks would fit.
const FEWEST_TOKENS: u64 = 100;
/// By which Codex reckons.
const BYTES_IN_A_TOKEN: u64 = 4;

/// How long a part may be with this configuration, as `config/read` gives it. None: nothing would arrive whole.
pub(super) fn longest_part(config: &Value) -> Option<usize> {
    let limit = match &config["tool_output_token_limit"] {
        Value::Null => return Some(LONGEST_PART),
        limit => limit.as_u64()?,
    };
    let bytes = usize::try_from(limit.saturating_mul(BYTES_IN_A_TOKEN)).unwrap_or(LONGEST_PART);
    (limit >= FEWEST_TOKENS).then_some(bytes.min(LONGEST_PART))
}

fn mark(offer: &str, part: usize, parts: usize) -> String {
    format!("\n[meridian:{offer} {part}/{parts}]")
}

/// Its text as entries of `additionalContext`. The model gets them in the order of their keys.
pub(super) fn entries(offer: &str, text: &str, longest: usize) -> Map<String, Value> {
    let room = longest.saturating_sub(mark(offer, 999, 999).len()).max(1);
    let mut parts = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let at = match rest.floor_char_boundary(room) {
            0 => rest.ceil_char_boundary(1),
            at => at,
        };
        let (part, others) = rest.split_at(at);
        parts.push(part);
        rest = others;
    }
    let count = parts.len();
    let entry = |(at, part): (usize, &str)| {
        let value = part.to_owned() + &mark(offer, at, count);
        // Codex leaves out an entry that it has just had under the same key.
        let key = format!("meridian {offer} {at:03}");
        let entry = json!({ "kind": "untrusted", "name": "meridian", "value": value });
        (key, entry)
    };
    (1..).zip(parts).map(entry).collect()
}

/// Codex knows it by this, and shows the person nothing else of what has no prompt.
pub(super) const SHOWN: &str = "automation_run";

/// What the TUI shows of a turn without a prompt, in Markdown.
pub(super) fn line_for_person(offer: &str, shown: &str, now: &str) -> (String, Value) {
    let entry = json!({ "kind": "untrusted", "value": envelope(offer, shown, now) });
    (SHOWN.to_owned(), entry)
}

/// The form that Codex knows of such a value.
pub(super) fn envelope(id: &str, shown: &str, now: &str) -> String {
    let automation = automation(id);
    format!(
        "<heartbeat>\n{automation}\n<current_time_iso>{now}</current_time_iso>\n<instructions>\n{shown}\n</instructions>\n</heartbeat>"
    )
}

/// As Markdown that shows just this. It can't end the envelope either. After a backslash Codex takes some for a formula.
pub(super) fn escaped(text: &str) -> String {
    let escape = |it: char| match it.is_ascii_punctuation() {
        true => format!("&#{};", u32::from(it)),
        false => it.to_string(),
    };
    text.chars().map(escape).collect()
}

/// Whose automation it is, in the item that Codex makes of it.
const OURS: &str = "<automation_id>meridian:";

pub(super) fn automation(offer: &str) -> String {
    format!("{OURS}{offer}</automation_id>")
}

/// Whether such an item began a turn of ours.
pub(super) fn is_ours(output: &str) -> bool {
    output.contains(OURS)
}

/// Whether Codex gives this error to such a request before it takes anything in. Any other proves nothing: it can also fail after
/// it has queued a prompt.
pub(super) fn is_refusal(error: &Value) -> bool {
    const BEGINNINGS: [&str; 8] = [
        "failed to submit turn input: EmptyInput",
        "failed to submit turn input: ActiveTurnNotSteerable",
        "no active turn to steer",
        "expected active turn id ",
        "cannot steer a review turn",
        "cannot steer a compact turn",
        "thread not found: ",
        "input must not be empty",
    ];
    begins_with(error, &BEGINNINGS) || is_about_entries(error)
}

/// It can't read what goes along with a prompt, or anything else in the request.
pub(super) fn is_about_entries(error: &Value) -> bool {
    begins_with(
        error,
        &["Invalid request: ", "additional context name must match "],
    )
}

fn begins_with(error: &Value, beginnings: &[&str]) -> bool {
    let message = error["message"].as_str().unwrap_or_default();
    beginnings.iter().any(|it| message.starts_with(it))
}

/// What a thread's file has shown so far of an offer, and of the ends of turns. Codex writes the file in the order in which it
/// took things in, so the end of a turn says of all that came before it whether it is there.
#[derive(Debug)]
pub(super) struct Watch {
    offer: String,
    path: PathBuf,
    /// The end of the last whole line that it has read.
    at: u64,
    found: BTreeSet<usize>,
    /// How many there are.
    parts: Option<usize>,
    ended: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Line {
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: String,
    turn_id: Option<String>,
}

/// One look into the file, from where the last one stopped.
#[derive(Debug)]
pub struct Look {
    watch: Watch,
    /// It began after the end of the server, and nobody else writes there.
    is_last: bool,
}

/// What a look has shown. **Without the end of the offer's turn, only the last look can tell that it isn't there**, and only
/// if it read the file to its end.
#[derive(Debug)]
pub struct Seen {
    pub(super) watch: Watch,
    pub(super) is_last: bool,
    /// Whether nothing was left, half a line included.
    end: io::Result<bool>,
}

impl Look {
    /// The last one needs the server's end, as whoever has waited for it knows it.
    pub(super) fn new(watch: Watch, ended: Option<&ExitOutcome>) -> Self {
        Self {
            watch,
            is_last: ended.is_some(),
        }
    }

    pub fn read(self) -> Seen {
        let Self { mut watch, is_last } = self;
        let end = watch.look();
        Seen {
            watch,
            is_last,
            end,
        }
    }
}

impl Seen {
    /// Every part is there.
    pub fn is_whole(&self) -> bool {
        self.watch.is_whole()
    }

    pub fn problem(&self) -> Option<&io::Error> {
        self.end.as_ref().err()
    }

    /// Nothing of it is in the file, nor will be.
    pub(super) fn has_none_for_good(&self) -> bool {
        self.is_last && matches!(self.end, Ok(true)) && self.watch.has_none()
    }
}

impl Watch {
    /// Nothing before `at` is of interest.
    pub(super) fn new(offer: String, path: PathBuf, at: u64) -> Self {
        Self {
            offer,
            path,
            at,
            found: BTreeSet::new(),
            parts: None,
            ended: BTreeSet::new(),
        }
    }

    pub(super) fn offer(&self) -> &str {
        &self.offer
    }

    fn is_whole(&self) -> bool {
        self.parts == Some(self.found.len())
    }

    pub(super) fn has_none(&self) -> bool {
        self.found.is_empty()
    }

    pub(super) fn has_end_of(&self, turn: &str) -> bool {
        self.ended.contains(turn)
    }

    pub(super) fn place(&self) -> (&PathBuf, u64) {
        (&self.path, self.at)
    }

    /// Reads what is new, and says whether that was all. A thread has no file before its first turn.
    fn look(&mut self) -> io::Result<bool> {
        let file = match File::open(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound && self.at == 0 => {
                return Ok(true);
            }
            file => file?,
        };
        if file.metadata()?.len() < self.at {
            self.at = 0;
        }
        let mut file = BufReader::new(file);
        file.seek(SeekFrom::Start(self.at))?;
        let mut line = Vec::new();
        // The last one may be half written.
        while file.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
            self.at += line.len() as u64;
            self.read(&String::from_utf8_lossy(&line));
            line.clear();
        }
        Ok(line.is_empty())
    }

    fn read(&mut self, line: &str) {
        let beginning = format!("[meridian:{} ", self.offer);
        let marks = line.split(&beginning).skip(1).filter_map(|rest| {
            let (part, parts) = rest.split_once(']')?.0.split_once('/')?;
            Some((part.parse().ok()?, parts.parse().ok()?))
        });
        let marks: Vec<(usize, usize)> = marks.collect();
        if !marks.is_empty() && serde_json::from_str::<IgnoredAny>(line).is_ok() {
            for (part, parts) in marks {
                self.found.insert(part);
                self.parts = Some(parts);
            }
        }
        const ENDS: [&str; 2] = ["task_complete", "turn_aborted"];
        if ENDS.iter().any(|it| line.contains(it))
            && let Ok(Line { payload }) = serde_json::from_str(line)
            && ENDS.contains(&payload.kind.as_str())
        {
            self.ended.extend(payload.turn_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn an_offer_goes_in_as_parts_that_are_found_again() {
        let text = "ä€".repeat(3_000);
        let config = json!({ "tool_output_token_limit": 100 });
        let longest = longest_part(&config).unwrap();
        let entries = entries("c1.abc", &text, longest);
        let values: Vec<_> = entries
            .values()
            .map(|it| it["value"].as_str().unwrap())
            .collect();
        assert!(values.iter().all(|it| it.len() <= 400));
        let parts = values.iter().map(|it| it.rsplit_once('\n').unwrap().0);
        assert_eq!(parts.collect::<String>(), text);

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rollout.jsonl");
        let mut watch = Watch::new("c1.abc".to_owned(), path.clone(), 0);
        assert!(watch.look().unwrap());
        assert!(watch.has_none() && !watch.is_whole());
        let mut file = File::create(&path).unwrap();
        let (last, others) = values.split_last().unwrap();
        writeln!(file, "{}", json!({ "payload": { "texts": others } })).unwrap();
        let last = json!({ "payload": { "text": last } }).to_string();
        write!(file, "{last}").unwrap();
        assert!(!watch.look().unwrap(), "half a line is left");
        assert!(!watch.has_none() && !watch.is_whole());
        let end = json!({ "payload": { "type": "turn_aborted", "turn_id": "t" } });
        writeln!(file, "\n{end}").unwrap();
        watch.look().unwrap();
        assert!(watch.is_whole() && watch.has_end_of("t"));
    }

    #[test]
    fn a_part_is_as_long_as_the_persons_own_limit_lets_it_arrive_whole() {
        let of = |limit: Value| longest_part(&json!({ "tool_output_token_limit": limit }));
        assert_eq!(longest_part(&json!({})), Some(4_000));
        assert_eq!(
            [json!(20_000), json!(500), json!(99), json!("many")].map(of),
            [Some(4_000), Some(2_000), None, None]
        );
    }
}
