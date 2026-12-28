//! What other machines said of their threads last: the one place that holds it, for `live`, `spawn list`, `spawn show`
//! and `spawn wait` alike. A machine tells of all of its threads when it is asked for a list, and of one in an answer
//! about it, or by itself when a spawn that it runs for this one begins to wait for somebody or goes on.
//!
//! **What was said later counts**, by when it was asked for or came. A list that was asked for before a thread was heard
//! of says nothing of that thread, however late it arrives. That order is [`When`]'s, and never the wall clock's, which
//! somebody can set back: each newer word would then be thrown away until it has caught up.
//!
//! **It is what was said, and settles nothing.** A spawn elsewhere is over here once its report is on disk here
//! (`run_there.rs`). Lists are kept in `hub/cache.json`, for a daemon that starts while that machine is away; the state
//! of a spawn, which has its text and what it asks for, never is.

use super::Daemon;
use super::hub_files::HubFiles;
use super::link::Phase;
use super::peers::TrustedPeer;
use crate::hub::keys::Fingerprint;
use crate::wire::{HubProblem, ThreadState, ThreadSummary, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::spawn_local;
use tokio::time::sleep;

/// What was heard is written this long after, and with it what comes meanwhile.
const SAVE_AFTER: Duration = Duration::from_secs(5);

/// When something was said. In order as this daemon came to it, and what an earlier one kept is older than all of that.
/// The wall clock is only for its age.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(from = "u64", into = "u64")]
pub struct When {
    order: Option<Instant>,
    at_ms: u64,
}

impl When {
    pub fn now() -> Self {
        Self {
            order: Some(Instant::now()),
            at_ms: now_ms(),
        }
    }

    fn is_after(self, other: Self) -> bool {
        self.order > other.order
    }

    fn age_seconds(self) -> u64 {
        now_ms().saturating_sub(self.at_ms) / 1000
    }
}

impl From<u64> for When {
    fn from(at_ms: u64) -> Self {
        Self { order: None, at_ms }
    }
}

impl From<When> for u64 {
    fn from(when: When) -> Self {
        when.at_ms
    }
}

/// The last that was said of one thread, which is named as its machine names it.
#[derive(Clone, Serialize, Deserialize)]
pub struct Word {
    said: When,
    pub row: ThreadSummary,
    /// Where it was in the list.
    place: usize,
    pub is_over: bool,
    /// Only of a spawn of this machine's.
    #[serde(skip)]
    state: Option<Box<ThreadState>>,
}

impl Word {
    pub fn age_seconds(&self) -> u64 {
        self.said.age_seconds()
    }

    /// With the requests that are still open by what was said since.
    pub fn state(&self) -> Option<Box<ThreadState>> {
        let mut state = self.state.clone()?;
        if !self.row.waiting_permission {
            state.permissions.clear();
        }
        Some(state)
    }

    pub fn is_asking(&self) -> bool {
        let asks = |it: &ThreadState| !it.permissions.is_empty();
        self.row.waiting_permission && self.state.as_deref().is_some_and(asks)
    }

    fn take(&mut self, said: When, state: &ThreadState) {
        let status = json!(state.status);
        self.said = said;
        self.is_over = state.status.is_over();
        self.row.status = status.as_str().unwrap_or_default().to_owned();
        self.row.waiting_permission = !state.permissions.is_empty();
        self.row.harness = state.harness.map(|it| it.name().to_owned());
        self.row.model.clone_from(&state.model);
        self.row.idle = None;
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Heard {
    /// Of the key that it proved. Another one's word doesn't count for it.
    fingerprint: Fingerprint,
    /// When it was last asked for all of its threads and told them.
    listed: Option<When>,
    words: BTreeMap<String, Word>,
}

impl Heard {
    fn new(fingerprint: Fingerprint) -> Self {
        Self {
            fingerprint,
            listed: None,
            words: BTreeMap::new(),
        }
    }

    pub fn listed_seconds_ago(&self) -> Option<u64> {
        self.listed.map(When::age_seconds)
    }

    /// In the order of the list.
    pub fn words(&self) -> Vec<(&String, &Word)> {
        let mut words: Vec<_> = self.words.iter().collect();
        words.sort_by_key(|(_, it)| it.place);
        words
    }

    /// All that runs there, as of when that was asked. `own` are the spawns of this machine's.
    fn list(&mut self, said: When, rows: Vec<ThreadSummary>, own: &HashSet<String>) {
        let mut before = std::mem::take(&mut self.words);
        self.listed = Some(said);
        for (place, row) in rows.into_iter().enumerate() {
            let known = before.remove(&row.handle);
            let word = match known {
                Some(word) if word.said.is_after(said) => word,
                known => Word {
                    said,
                    place,
                    is_over: false,
                    state: known.and_then(|it| it.state),
                    row,
                },
            };
            self.words.insert(word.row.handle.clone(), word);
        }
        // Of one that is this machine's the last words stand until its report is here.
        before.retain(|handle, it| it.said.is_after(said) || own.contains(handle));
        self.words.append(&mut before);
    }

    /// One thread. Of others than this machine's own only what a list has is kept up to date.
    fn say(&mut self, said: When, state: &ThreadState, is_own: bool, is_being_listed: bool) {
        let handle = &state.handle;
        if !self.words.contains_key(handle) {
            if !is_own {
                return;
            }
            let row = ThreadSummary {
                handle: handle.clone(),
                ..ThreadSummary::default()
            };
            let word = Word {
                said,
                row,
                place: 0,
                is_over: false,
                state: None,
            };
            self.words.insert(handle.clone(), word);
        }
        let word = self.words.get_mut(handle).expect("it was just looked for");
        if word.said.is_after(said) {
            return;
        }
        word.take(said, state);
        word.state = is_own.then(|| Box::new(state.clone()));
        // A list that is under way may still have it.
        if word.is_over && !is_own && !is_being_listed {
            self.words.remove(handle);
        }
    }

    fn answer(&mut self, said: When, handle: &str, request_id: &str) {
        let Some(word) = self.words.get_mut(handle) else {
            return;
        };
        word.said = said;
        let open = word.state.as_mut().map(|it| &mut it.permissions);
        word.row.waiting_permission = open.is_some_and(|open| {
            open.retain(|it| it.id != request_id);
            !open.is_empty()
        });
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
    pub heard: RefCell<Heard>,
    /// Why it didn't answer when it was last asked for a list.
    pub problem: RefCell<Option<HubProblem>>,
}

impl Other {
    fn new(heard: Heard) -> Rc<Self> {
        Rc::new(Self {
            fingerprint: heard.fingerprint,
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
            machines.map(|(id, it)| (id, Other::new(it))).collect()
        }))
    }
}

impl Daemon {
    pub fn other(&self, machine_id: &str, fingerprint: Fingerprint) -> Rc<Other> {
        self.others.with(&self.hub_files(), |machines| {
            let new = || Other::new(Heard::new(fingerprint));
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

    /// What that machine said last of a thread of its own.
    pub fn word_of<T>(
        &self,
        machine_id: &str,
        there: &str,
        read: impl FnOnce(&Word) -> T,
    ) -> Option<T> {
        self.others.with(&self.hub_files(), |machines| {
            let heard = machines.get(machine_id)?.heard.borrow();
            heard.words.get(there).map(read)
        })
    }

    /// `said` is when it was asked for, or when it came if nobody had asked.
    pub fn hear_of(self: &Rc<Self>, machine_id: &str, said: When, state: &ThreadState) {
        let Some(trusted) = self.trusts(machine_id) else {
            return;
        };
        let other = self.other(machine_id, trusted.fingerprint);
        let own = self.started_there(machine_id).remove(&state.handle);
        let is_being_listed = other.turn.try_lock().is_err();
        let mut heard = other.heard.borrow_mut();
        heard.say(said, state, own.is_some(), is_being_listed);
        drop(heard);
        if let Some(own) = own
            && let Ok(thread) = self.thread(&own)
        {
            thread.borrow().wake();
        }
        self.save_heard_soon();
    }

    /// That machine has taken an answer to what its thread asked.
    pub fn hear_answered(self: &Rc<Self>, machine_id: &str, there: &str, request_id: &str) {
        let Some(trusted) = self.trusts(machine_id) else {
            return;
        };
        let other = self.other(machine_id, trusted.fingerprint);
        other
            .heard
            .borrow_mut()
            .answer(When::now(), there, request_id);
        self.save_heard_soon();
    }

    pub fn hear_list(
        self: &Rc<Self>,
        peer: &TrustedPeer,
        other: &Other,
        said: When,
        rows: Vec<ThreadSummary>,
    ) {
        let own = self.started_there(&peer.machine_id).into_keys().collect();
        other.heard.borrow_mut().list(said, rows, &own);
        self.save_heard_soon();
    }

    /// It doesn't want this machine to see what it runs, so what it said before goes as well, but for this one's own.
    pub fn hear_no_list(self: &Rc<Self>, peer: &TrustedPeer, other: &Other) {
        let own = self.started_there(&peer.machine_id);
        let mut heard = other.heard.borrow_mut();
        heard.words.retain(|handle, _| own.contains_key(handle));
        heard.listed = None;
        drop(heard);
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
                let heard = other.heard.borrow().clone();
                (heard.fingerprint == peer.fingerprint).then(|| (peer.machine_id.clone(), heard))
            });
            heard.collect()
        });
        files.save_cache(&Cache { machines })
    }
}

#[cfg(test)]
mod tests {
    use super::{Heard, When};
    use crate::hub::keys::Fingerprint;
    use crate::wire::{ThreadState, ThreadSummary};
    use serde_json::{Value, json};
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    fn heard() -> Heard {
        Heard::new(Fingerprint::parse(&"0".repeat(64)).unwrap())
    }

    /// So many seconds on, while somebody sets the clock back.
    fn times() -> impl Fn(u64) -> When {
        let start = Instant::now();
        move |after| When {
            order: Some(start + Duration::from_secs(after)),
            at_ms: 1_000_000 - after,
        }
    }

    fn row(handle: &str) -> ThreadSummary {
        ThreadSummary {
            handle: handle.to_owned(),
            status: "running".to_owned(),
            ..ThreadSummary::default()
        }
    }

    fn state(handle: &str, status: &str, asks: &[&str]) -> ThreadState {
        let asks = asks
            .iter()
            .map(|id| json!({ "id": id, "tool": "Bash", "detail": null, "opened_ms": 1 }));
        serde_json::from_value(json!({
            "handle": handle, "assignment": "x", "status": status, "report": "", "unfinished_text": "",
            "ended": false, "permissions": asks.collect::<Vec<Value>>(), "waiting_for": [], "undelivered": [],
            "leftovers": [], "leftovers_may_be_incomplete": false, "cursor": {"proc_num": 1, "line": 1},
        }))
        .unwrap()
    }

    /// What `live` has: each that runs, and whether it waits for somebody.
    fn shown(heard: &Heard) -> Vec<(&str, bool)> {
        let live = heard.words().into_iter().filter(|(_, it)| !it.is_over);
        live.map(|(name, it)| (name.as_str(), it.row.waiting_permission))
            .collect()
    }

    #[test]
    fn what_was_said_later_counts_in_whatever_order_it_comes() {
        let none = HashSet::new();
        let (at, mut heard) = (times(), heard());
        heard.list(at(10), vec![row("p1"), row("p2")], &none);
        heard.say(at(20), &state("p1", "running", &["a"]), false, false);
        assert_eq!(shown(&heard), [("p1", true), ("p2", false)]);
        // Asked before that and answered after.
        heard.list(at(15), vec![row("p1"), row("p2")], &none);
        assert_eq!(shown(&heard), [("p1", true), ("p2", false)]);
        heard.say(at(12), &state("p1", "running", &[]), false, false);
        assert_eq!(shown(&heard), [("p1", true), ("p2", false)]);
        heard.answer(at(21), "p1", "a");
        assert_eq!(shown(&heard), [("p1", false), ("p2", false)]);

        // It ends while a list is under way that still has it.
        heard.say(at(30), &state("p2", "ok", &[]), false, true);
        heard.list(at(25), vec![row("p2")], &none);
        assert!(!shown(&heard).contains(&("p2", false)));
        // Somebody has started it again.
        heard.list(at(50), vec![row("p2")], &none);
        assert_eq!(shown(&heard), [("p2", false)]);

        // What an earlier daemon kept is older than whatever this one hears.
        let kept = serde_json::to_string(&heard).unwrap();
        let mut heard: Heard = serde_json::from_str(&kept).unwrap();
        heard.say(at(0), &state("p2", "running", &["a"]), false, false);
        heard.list(at(1), vec![row("p2"), row("p3")], &none);
        assert_eq!(shown(&heard), [("p2", false), ("p3", false)]);
    }

    #[test]
    fn of_its_own_spawn_a_machine_keeps_what_it_asks_for_until_that_is_answered() {
        let own = HashSet::from(["p7".to_owned()]);
        let (at, mut heard) = (times(), heard());
        heard.say(at(10), &state("p7", "running", &["a", "b"]), true, false);
        assert!(heard.words["p7"].is_asking());
        heard.answer(at(11), "p7", "a");
        let left = heard.words["p7"].state().unwrap().permissions;
        assert_eq!(left.iter().map(|it| &it.id).collect::<Vec<_>>(), ["b"]);
        // A list doesn't say what it asks, only that it doesn't any more.
        heard.list(at(40), vec![row("p7")], &own);
        assert!(!heard.words["p7"].is_asking());
        assert!(heard.words["p7"].state().unwrap().permissions.is_empty());
        // Nor does one end what is this machine's to see the end of.
        heard.list(at(50), Vec::new(), &own);
        assert!(heard.words.contains_key("p7"));
        assert!(
            !serde_json::to_string(&heard)
                .unwrap()
                .contains("\"permissions\"")
        );
    }
}
