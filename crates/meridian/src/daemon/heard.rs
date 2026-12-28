//! What other machines said that they run when they were last asked for a list, for `live`. It is kept in
//! `hub/cache.json`, for a daemon that starts while such a machine is away.
//!
//! **A list says nothing of a spawn that has a thread here**, over or not, so those rows are left out as it comes.
//! How such a spawn stands belongs to that thread (`run_there.rs`), and a list that was slower than its report would
//! bring it back. After this machine was set back to an older copy there may be none, and then only the list tells of
//! it.

use super::Daemon;
use super::hub_files::HubFiles;
use super::link::Phase;
use crate::hub::keys::Fingerprint;
use crate::wire::{HubProblem, ThreadSummary, now_ms};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::spawn_local;
use tokio::time::sleep;

/// What was heard is written this long after, and with it what comes meanwhile.
const SAVE_AFTER: Duration = Duration::from_secs(5);

/// The threads are named as their machine names them.
#[derive(Clone, Serialize, Deserialize)]
pub struct Heard {
    /// Of the key that it proved. Another one's word doesn't count for it.
    fingerprint: Fingerprint,
    at_ms: u64,
    pub rows: Vec<ThreadSummary>,
}

impl Heard {
    pub fn age_seconds(&self) -> u64 {
        now_ms().saturating_sub(self.at_ms) / 1000
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Cache {
    machines: BTreeMap<String, Heard>,
}

/// One trusted machine, for as long as it is.
pub struct Other {
    pub fingerprint: Fingerprint,
    /// Held by whoever asks it for a list.
    pub turn: Mutex<()>,
    pub asked: Cell<Option<Instant>>,
    /// Absent until it has answered.
    pub heard: RefCell<Option<Heard>>,
    /// Why it didn't answer when it was last asked for a list.
    pub problem: RefCell<Option<HubProblem>>,
}

impl Other {
    fn new(fingerprint: Fingerprint, heard: Option<Heard>) -> Rc<Self> {
        Rc::new(Self {
            fingerprint,
            turn: Mutex::default(),
            asked: Cell::default(),
            heard: RefCell::new(heard),
            problem: RefCell::default(),
        })
    }
}

#[derive(Default)]
pub struct Others {
    /// By ID. Read from the cache when it is first needed.
    machines: RefCell<Option<BTreeMap<String, Rc<Other>>>>,
    will_save: Cell<bool>,
}

impl Others {
    fn with<T>(
        &self,
        files: &HubFiles,
        what: impl FnOnce(&mut BTreeMap<String, Rc<Other>>) -> T,
    ) -> T {
        let mut machines = self.machines.borrow_mut();
        what(machines.get_or_insert_with(|| {
            let Cache { machines } = files.cache().unwrap_or_default();
            let machines = machines.into_iter();
            let other = |it: Heard| Other::new(it.fingerprint, Some(it));
            machines.map(|(id, it)| (id, other(it))).collect()
        }))
    }
}

impl Daemon {
    pub fn other(&self, machine_id: &str, fingerprint: Fingerprint) -> Rc<Other> {
        self.others.with(&self.hub_files(), |machines| {
            let new = || Other::new(fingerprint, None);
            let other = machines.entry(machine_id.to_owned()).or_insert_with(new);
            if other.fingerprint != fingerprint {
                *other = new();
            }
            other.clone()
        })
    }

    /// It is still trusted, and with the same key.
    pub fn is_other(&self, machine_id: &str, other: &Rc<Other>) -> bool {
        self.others.with(&self.hub_files(), |machines| {
            let now = machines.get(machine_id);
            now.is_some_and(|it| Rc::ptr_eq(it, other))
        })
    }

    pub fn hear_list(self: &Rc<Self>, other: &Other, mut rows: Vec<ThreadSummary>) {
        let own = self.own_id();
        rows.retain(|it| {
            let is_ours = it.started_for.as_ref() == Some(&own);
            let start = it.start.as_deref().filter(|_| is_ours);
            // Without the index nobody knows, and it is asked again.
            !start.is_some_and(|it| self.index.has_start(it).unwrap_or(true))
        });
        *other.heard.borrow_mut() = Some(Heard {
            fingerprint: other.fingerprint,
            at_ms: now_ms(),
            rows,
        });
        self.save_heard_soon();
    }

    /// It doesn't want this machine to see what it runs, so what it said before goes as well.
    pub fn hear_no_list(self: &Rc<Self>, other: &Other) {
        *other.heard.borrow_mut() = None;
        self.save_heard_soon();
    }

    /// This machine isn't trusted any more, or not with that key.
    pub fn end_dealings(self: &Rc<Self>, machine_id: &str) {
        self.link.cut(machine_id);
        self.forget_unmet(machine_id);
        self.link.news.notify_waiters();
        self.forget_heard(Some(machine_id));
        self.save_heard_soon();
    }

    /// Of one machine, or of all. The file goes as a whole, since it can be made again and a machine's work can't stay.
    pub fn forget_heard(&self, machine_id: Option<&str>) {
        let files = self.hub_files();
        self.others.with(&files, |machines| match machine_id {
            Some(id) => drop(machines.remove(id)),
            None => machines.clear(),
        });
        if let Err(error) = files.delete_cache() {
            super::daemon_log!("can't delete what other machines were heard to run: {error}");
        }
    }

    fn save_heard_soon(self: &Rc<Self>) {
        if self.others.will_save.replace(true) {
            return;
        }
        let daemon = self.clone();
        spawn_local(async move {
            sleep(SAVE_AFTER).await;
            daemon.others.will_save.set(false);
            if let Err(error) = daemon.save_heard() {
                super::daemon_log!("can't save what other machines were heard to run: {error}");
            }
        });
    }

    fn save_heard(&self) -> io::Result<()> {
        // It has left the hub, and its file with it.
        if self.link.view().phase == Phase::Off {
            return Ok(());
        }
        let files = self.hub_files();
        let trusted = files.trusted()?;
        let machines = self.others.with(&files, |machines| {
            let heard = trusted.iter().filter_map(|peer| {
                let other = machines.get(&peer.machine_id)?;
                let heard = other.heard.borrow().clone()?;
                (heard.fingerprint == peer.fingerprint).then(|| (peer.machine_id.clone(), heard))
            });
            heard.collect()
        });
        files.save_cache(&Cache { machines })
    }
}
