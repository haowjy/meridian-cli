//! `meridian-next import`: the sessions that Python Meridian ran become threads here. **It only reads what is Python's**, which other
//! programs go on using, and may run any number of times.
//!
//! A thread of its own ([`Importer`]) reads that home, settles which thread each record becomes ([`table`]), and writes the journals and
//! answers. The daemon alone puts a journal in place, one after another between whatever else it does ([`Daemon::publish`]). At
//! every moment a kill leaves each thread as it was or as it is to be, and the next import does what is missing.
//!
//! **Once Meridian here has added a line to such a journal, it is this build's own**, and no later import touches it.

mod journal;
pub mod left_behind;
mod table;

use super::requests::{Asked, invalid};
use super::{Daemon, projects, unread_thread};
use crate::ids::Ids;
use crate::python;
use crate::transport::{Home, blocking, error, names_in, replace_private};
use crate::wire::{ClientResponse, ImportReport, NewId, NotImported};
use journal::Journal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use table::{Conversation, Fate, Record, Table};
use tokio::sync::mpsc;
use tokio::task::yield_now;

/// Beside the journal that it is to replace.
const PREPARED: &str = "journal.imported";

/// How many journals are written before the daemon puts them in their places.
const AT_ONCE: usize = 128;
const WRITERS: usize = 16;

/// What only a session of Python Meridian's has, in its thread's first fact. **Going on with one is still to come**, and this has all that it
/// will take, as Python recorded it: what those words come to here is for whoever starts it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Imported {
    /// Its directory `sessions/<chat>/` in Python's project has the links that its transcript names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_id: Option<String>,
    /// Of what the import wrote, so that the next one sees whether there is anything new.
    pub hash: String,
    /// How many lines the import wrote.
    pub lines: u64,
    /// When its last program was started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Unknown::is_empty")]
    pub unknown: Unknown,
    /// The thread that went on with the same conversation later, and has it now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<Gone>,
    /// Claude's directory for the account that it had.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// All that it had, also those that others brought along.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// Absent where Python didn't record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub how_started: Option<HowStarted>,
}

/// The sessions that it names and that aren't here, by their IDs in its project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unknown {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_from: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<String>,
}

impl Unknown {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A conversation that its CLI didn't have any more when it was imported.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Gone {
    pub native_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HowStarted {
    /// By the name that Mars finds it by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// It was asked to have none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub without_agent: bool,
    /// Absent where an older build recorded only what they came to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_skills: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<String>,
    /// Absent where it had no profile, which then didn't forbid it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub may_spawn: Option<bool>,
    /// By what each setting was chosen, by Python's names: `model_source` is `cli`, `overlay`, `profile`, `unset` or another.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub chosen_by: BTreeMap<String, String>,
}

/// A thread here, as an import has to know it.
pub struct Known {
    pub handle: String,
    pub project: String,
    /// Its CLI, its store and its ID there.
    pub conversation: Option<(String, String, String)>,
    pub imported: Option<KnownImport>,
}

pub struct KnownImport {
    pub chat: Option<String>,
    pub spawn: Option<String>,
    pub hash: String,
    /// Its journal has no other line than the import's.
    pub is_untouched: bool,
    pub has_conversation: bool,
    pub reports: usize,
}

/// A journal that is whole on disk, and still to be put in its place.
struct Prepared {
    handle: String,
    project: String,
    /// The names of its files in `answers/`.
    answers: Vec<String>,
    is_new: bool,
}

/// Its thread's directory.
fn place_of(home: &Home, prepared: &Prepared) -> PathBuf {
    let threads = projects(home).join(&prepared.project).join("threads");
    threads.join(&prepared.handle)
}

/// The reports in its place that its journal doesn't name.
fn superseded(home: &Home, prepared: &Prepared) -> io::Result<Vec<PathBuf>> {
    let answers = place_of(home, prepared).join("answers");
    let names = names_in(&answers)?.into_iter();
    let names = names.filter(|it| !prepared.answers.contains(it));
    Ok(names.map(|it| answers.join(it)).collect())
}

impl Daemon {
    pub async fn import(
        self: &Rc<Self>,
        asked: &mut Asked,
        python_home: PathBuf,
    ) -> io::Result<ClientResponse> {
        if !python_home.join("projects").is_dir() {
            let problem = format!(
                "{} has nothing of Python Meridian's: there is no `projects` in it. --python-home names another one",
                python_home.display()
            );
            return Err(error(io::ErrorKind::NotFound, problem));
        }
        // The other thread keeps it too: it may still be busy once nobody waits any more.
        let turn = self.importing.clone().try_lock_owned();
        let turn = turn.map_err(|_| invalid("an import is running already. Wait for that one"))?;
        self.forget_closed();
        let (sender, mut prepared) = mpsc::channel(8);
        let importer = Importer {
            home: self.home.clone(),
            python_home,
            known: self.index.every_thread()?,
            sender,
        };
        let work = blocking(move || {
            let _turn = turn;
            importer.run()
        });
        let work = tokio::task::spawn_local(work);
        let mut busy = Vec::new();
        while let Some(it) = prepared.recv().await {
            if !self.publish(&it)? {
                busy.push(it);
            }
            // Whoever asks for something meanwhile goes first.
            yield_now().await;
        }
        let report = work.await.map_err(io::Error::other)?;
        // A long history is a few hundred megabytes, which the daemon would keep.
        crate::platform::give_memory_back();
        let mut report = report?;
        for it in busy {
            let count = if it.is_new {
                &mut report.new
            } else {
                &mut report.updated
            };
            *count -= 1;
            report.skipped.push(NotImported {
                project: it.project,
                session: it.handle,
                why: "somebody was using it here just now, so the next import looks at it again"
                    .to_owned(),
            });
        }
        self.identify_again(asked)?;
        Ok(ClientResponse::Imported(report))
    }

    /// Put a journal in its place, and index it from nothing. False when this thread is in use here.
    fn publish(&self, prepared: &Prepared) -> io::Result<bool> {
        let Prepared {
            handle, project, ..
        } = prepared;
        let is_loaded = self.threads.borrow().contains_key(handle);
        let place = place_of(&self.home, prepared);
        // A daemon that is killed from here on leaves it marked as open, so the next one reads whichever journal is there.
        if is_loaded || !self.index.forget_import(handle, project)? {
            let _ = fs::remove_file(place.join(PREPARED));
            return Ok(false);
        }
        crate::platform::rename(&place.join(PREPARED), &place.join("journal.jsonl"))?;
        let thread = unread_thread(&self.home, &self.index, project, handle.clone());
        thread.load(None)?;
        if !prepared.is_new {
            for file in superseded(&self.home, prepared)? {
                fs::remove_file(file)?;
            }
        }
        Ok(true)
    }
}

/// All of an import that needs no daemon.
struct Importer {
    home: Home,
    python_home: PathBuf,
    known: Vec<Known>,
    sender: mpsc::Sender<Prepared>,
}

impl Importer {
    fn run(self) -> io::Result<ImportReport> {
        let ids = python::projects(&self.python_home)?.into_iter();
        let projects: Vec<_> = ids.map(|id| python::read(&self.python_home, id)).collect();
        let mut table = Table::new(&self.python_home, &projects, &self.known);
        table.give_handles(&Ids::new(&self.home.root), &self.known)?;
        table.share_out(&self.known);
        let mut report = ImportReport {
            python_home: self.python_home.clone(),
            left_behind: left_behind::write(&self.home.root, &table)?,
            left_behind_file: left_behind::path(&self.home.root),
            problems: projects.iter().flat_map(|it| it.problems.clone()).collect(),
            ..ImportReport::default()
        };
        report.problems.extend(table.problems.iter().cloned());
        // A parent comes before its spawns, so that whoever looks meanwhile finds it.
        let mut order: Vec<&Record> = table.records.iter().collect();
        order.sort_by_key(|it| it.created_ms());
        let mut batch = Vec::new();
        for record in order {
            batch.extend(self.take_over(record, &table, &mut report)?);
            if batch.len() == AT_ONCE {
                self.hand_over(std::mem::take(&mut batch))?;
            }
        }
        self.hand_over(batch)?;
        Ok(report)
    }

    /// What is to be written for this one, if anything, and what the report says of it.
    fn take_over<'a>(
        &self,
        record: &Record<'a>,
        table: &Table<'a>,
        report: &mut ImportReport,
    ) -> io::Result<Option<(Prepared, Journal)>> {
        let mut skip = |why: String| {
            report.skipped.push(NotImported {
                project: record.project.to_owned(),
                session: record.ids.first().cloned().unwrap_or_default(),
                why,
            });
        };
        let known = record.known.and_then(|it| it.imported.as_ref());
        if known.is_some_and(|it| !it.is_untouched) {
            report.continued_here += 1;
            return Ok(None);
        }
        match (record.fate, &record.conversation) {
            (Fate::LeaveBehind, _) => return Ok(None),
            (Fate::Runs, _) => {
                skip("it runs under Python Meridian now".to_owned());
                return Ok(None);
            }
            (Fate::Unseen, Conversation::Unknown { why, .. }) => {
                skip(format!(
                    "whether its conversation is still there isn't known: {why}"
                ));
                return Ok(None);
            }
            (Fate::Import | Fate::Unseen, _) => {}
        }
        let Some(handle) = &record.handle else {
            return Ok(None);
        };
        let made = journal::write(record, handle, table, &mut report.problems)?;
        let prepared = Prepared {
            handle: handle.clone(),
            project: record.project.to_owned(),
            answers: made.answers.iter().map(|it| it.0.clone()).collect(),
            is_new: known.is_none(),
        };
        if let Some(known) = known {
            // A daemon that is killed while it publishes one may leave a report of before.
            if known.hash == made.hash && superseded(&self.home, &prepared)?.is_empty() {
                report.unchanged += 1;
                return Ok(None);
            }
            let is_shared = matches!(record.conversation, Conversation::Of(_));
            let lost_it = known.has_conversation && !made.has_conversation && !is_shared;
            if lost_it || made.answers.len() < known.reports {
                report.kept += 1;
                return Ok(None);
            }
        }
        match known {
            Some(_) => report.updated += 1,
            None => report.new += 1,
        }
        if let (None, Some(id)) = (known, record.ids.first())
            && id != handle
        {
            report.new_ids.push(NewId {
                project: record.project.to_owned(),
                old: id.clone(),
                new: handle.clone(),
            });
        }
        Ok(Some((prepared, made)))
    }

    /// Written by several at once, as each file is waited for until it is on the disk. The daemon gets them in their order.
    fn hand_over(&self, batch: Vec<(Prepared, Journal)>) -> io::Result<()> {
        std::thread::scope(|scope| {
            let share = batch.len().div_ceil(WRITERS).max(1);
            let write = |those: &[(Prepared, Journal)]| {
                those.iter().try_for_each(|(it, made)| self.write(it, made))
            };
            let writers = batch.chunks(share).map(|it| scope.spawn(move || write(it)));
            let writers: Vec<_> = writers.collect();
            writers
                .into_iter()
                .try_for_each(|it| it.join().expect("it doesn't panic"))
        })?;
        for (prepared, _) in batch {
            // Nobody waits for the import any more, or the daemon is leaving.
            let gone = |_| error(io::ErrorKind::Interrupted, "the import was broken off");
            self.sender.blocking_send(prepared).map_err(gone)?;
        }
        Ok(())
    }

    /// The answers first, which the journal names.
    fn write(&self, prepared: &Prepared, made: &Journal) -> io::Result<()> {
        let place = place_of(&self.home, prepared);
        let answers = place.join("answers");
        fs::create_dir_all(match made.answers.is_empty() {
            true => &place,
            false => &answers,
        })?;
        for (name, text) in &made.answers {
            let path = answers.join(name);
            // By its name it has just this text.
            if !path.exists() {
                replace_private(&path, text.as_bytes())?;
            }
        }
        replace_private(&place.join(PREPARED), &made.lines)
    }
}
