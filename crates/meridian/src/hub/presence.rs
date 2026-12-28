//! Which machines a hub has, what they are called and which are there. It decides and does no I/O:
//! `server.rs` tells it what happened and carries out the [`Outcome`].

use super::frame::{
    HubFrame, LEASE, Named, Names, Peer, Place, Refusal, Status, Tombstone, from_now, until,
};
use super::keys::{Identity, Kind, TokenId, TokenKey};
use super::retry::Now;
use crate::machine::is_machine_id;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// Two running copies of one machine drive each other out, over and over. A machine that was only restarted
/// never comes back as the one it was before. This many such returns in [`CLONE_WINDOW`] show a clone.
const CLONE_RETURNS: usize = 3;
const CLONE_WINDOW: Duration = Duration::from_secs(60);
/// Of the instances a machine had within that time.
const INSTANCES_KEPT: usize = 8;

/// So that an owner who comes late is told that it expired, and not that it never was.
const TOKEN_KEPT: u64 = 24 * 3600;
const TOMBSTONE_KEPT: u64 = 30 * 24 * 3600;

/// One connection to the hub.
pub type Conn = u64;

/// A machine, as its file has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub identity: Identity,
    /// What the hub calls it: no two machines that aren't revoked have the same.
    pub name: String,
    #[serde(default)]
    pub was: Vec<String>,
    /// IDs of the tokens it was enrolled with, one for each time. How often a token was used is counted here, so that
    /// one file, written whole, is all there is to an enrollment.
    #[serde(default)]
    pub tokens: Vec<TokenId>,
    /// Without `retires_in`, which was only true when it was said: `retire_at` is that by this hub's clock.
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub retire_at: Option<u64>,
    #[serde(default)]
    pub last_seen: Option<u64>,
    #[serde(default)]
    pub quarantined: bool,
    /// The hub's owner has let it in again after that. It stays known that there was a copy, which may
    /// be cleaned up at any later time.
    #[serde(default)]
    pub let_in: bool,
    #[serde(default)]
    pub revoked_at: Option<u64>,
    /// It was the machine itself that said so.
    #[serde(default)]
    pub left: bool,
}

/// An enrollment token, as its file has it: what checks it, and not the token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenRecord {
    pub id: TokenId,
    pub key: TokenKey,
    pub kind: Kind,
    pub uses: u32,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum File {
    Machine(String),
    Token(TokenId),
}

/// What the hub's owner reads in its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Enrolled,
    Left,
    /// One of the homes that are this machine.
    CopyLeft,
    Quarantined,
    LetIn,
    Revoked,
}

/// What is to be done after something happened. All of it may be done late, and in any order.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Machines the others must hear of again.
    pub changed: BTreeSet<String>,
    /// To be written as they are by then, or removed when they are gone.
    pub unsaved: BTreeSet<File>,
    pub closing: Vec<(Conn, Refusal)>,
    /// Each with a machine's ID.
    pub events: Vec<(String, Event)>,
}

#[derive(Debug, PartialEq)]
enum Link {
    Offline,
    /// It counts as online until its lease ends, since most come back at once.
    Lost {
        heard: Instant,
    },
    Connected {
        conn: Conn,
        instance: String,
    },
}

#[derive(Debug)]
struct Machine {
    record: Record,
    link: Link,
    /// Instances that another one drove out, and when.
    driven_out: Vec<(String, Instant)>,
    returns: Vec<Instant>,
    /// Being enrolled: not on disk yet, so nobody hears of it. What was there before comes back if that fails.
    pending: Option<Option<Box<Record>>>,
}

impl Machine {
    fn new(record: Record) -> Self {
        Self {
            record,
            link: Link::Offline,
            driven_out: Vec::new(),
            returns: Vec::new(),
            pending: None,
        }
    }

    fn is_active(&self) -> bool {
        self.record.revoked_at.is_none()
    }

    /// Another instance is there. Whether this shows that both run.
    fn is_clone(&mut self, other: String, instance: &str, now: Instant) -> bool {
        let is_recent = |at: &Instant| now.duration_since(*at) < CLONE_WINDOW;
        self.driven_out.retain(|(_, at)| is_recent(at));
        self.returns.retain(is_recent);
        if self.driven_out.iter().any(|(it, _)| it == instance) {
            self.returns.push(now);
        }
        self.driven_out.retain(|(it, _)| *it != other);
        self.driven_out.push((other, now));
        if self.driven_out.len() > INSTANCES_KEPT {
            self.driven_out.remove(0);
        }
        self.returns.len() >= CLONE_RETURNS
    }

    /// Whether another home may be this machine too, besides the one that leaves now. Also before that is certain:
    /// taking the place from the wrong one costs its owner far more than a row that is left over.
    fn is_shared(&self, instance: &str, now: Instant) -> bool {
        let is_other = |it: &String| it != instance;
        let is_there = matches!(&self.link, Link::Connected { instance, .. } if is_other(instance));
        let mut driven_out = self.driven_out.iter();
        self.record.let_in
            || is_there
            || driven_out.any(|(it, at)| is_other(it) && now.duration_since(*at) < CLONE_WINDOW)
    }

    fn end_quarantine(&mut self) {
        self.record.quarantined = false;
        self.driven_out.clear();
        self.returns.clear();
    }
}

/// When it goes away, by this hub's clock.
fn take_retirement(status: &mut Status, unix: u64) -> Option<u64> {
    status
        .retires_in
        .take()
        .map(|seconds| from_now(seconds, unix))
}

#[derive(Debug, Default)]
pub struct Machines {
    machines: BTreeMap<String, Machine>,
    tokens: BTreeMap<TokenId, TokenRecord>,
    outcome: Outcome,
}

impl Machines {
    pub fn new(records: Vec<Record>, tokens: Vec<TokenRecord>) -> Self {
        let machine = |it: Record| (it.identity.machine_id.clone(), Machine::new(it));
        Self {
            machines: records.into_iter().map(machine).collect(),
            tokens: tokens.into_iter().map(|it| (it.id, it)).collect(),
            outcome: Outcome::default(),
        }
    }

    pub fn take_outcome(&mut self) -> Outcome {
        std::mem::take(&mut self.outcome)
    }

    fn change(&mut self, id: &str) {
        self.outcome.changed.insert(id.to_owned());
        self.outcome.unsaved.insert(File::Machine(id.to_owned()));
    }

    fn happened(&mut self, id: &str, event: Event) {
        self.outcome.events.push((id.to_owned(), event));
    }

    pub fn record(&self, id: &str) -> Option<&Record> {
        self.machines.get(id).map(|machine| &machine.record)
    }

    /// Whether there is such a machine, connected or not.
    pub fn is_known(&self, id: &str) -> bool {
        let machine = self.machines.get(id);
        machine.is_some_and(|it| it.is_active() && it.pending.is_none())
    }

    pub fn token(&self, id: &TokenId) -> Option<&TokenRecord> {
        self.tokens.get(id)
    }

    /// Everything there is to say to a machine that has just come.
    pub fn others(&self, id: &str) -> BTreeSet<String> {
        let ids = self.machines.keys().filter(|it| *it != id);
        ids.cloned().collect()
    }

    /// What the others are told of a machine.
    pub fn view(&self, id: &str, unix: u64) -> Option<HubFrame> {
        let Machine {
            record,
            link,
            pending,
            ..
        } = self.machines.get(id)?;
        if pending.is_some() {
            return None;
        }
        if let Some(at) = record.revoked_at {
            return Some(HubFrame::Tombstone(Tombstone {
                machine_id: id.to_owned(),
                kind: record.identity.kind,
                ago: unix.saturating_sub(at),
                left: record.left,
            }));
        }
        let online = *link != Link::Offline;
        Some(HubFrame::Peer(Box::new(Peer {
            identity: record.identity.clone(),
            names: Names {
                name: record.name.clone(),
                was: record.was.clone(),
            },
            online,
            seen_ago: record
                .last_seen
                .filter(|_| !online)
                .map(|at| unix.saturating_sub(at)),
            status: Status {
                retires_in: record.retire_at.map(|at| until(at, unix)),
                ..record.status.clone()
            },
        })))
    }

    fn is_free(&self, id: &str, name: &str) -> bool {
        let mut others = self.machines.iter().filter(|(it, _)| *it != id);
        !others.any(|(_, other)| other.is_active() && other.record.name == name)
    }

    /// The name, or with a number after it when another machine has it.
    fn free_name(&self, id: &str, name: &str) -> String {
        let numbered = (2..).map(|number| {
            let end = format!("-{number}");
            format!("{}{end}", &name[..name.len().min(63 - end.len())])
        });
        let mut names = std::iter::once(name.to_owned()).chain(numbered);
        let free = names.find(|name| self.is_free(id, name));
        free.expect("there are more numbers than machines")
    }

    pub fn add_token(&mut self, token: TokenRecord) {
        self.tokens.insert(token.id, token);
    }

    pub fn remove_token(&mut self, id: &TokenId) {
        self.tokens.remove(id);
    }

    fn check_token(&self, unix: u64, id: &TokenId, identity: &Identity) -> Result<(), Refusal> {
        let token = self.tokens.get(id).ok_or(Refusal::TokenUnknown)?;
        let known = self.record(&identity.machine_id);
        if known.is_some_and(|it| it.revoked_at.is_some() && it.identity.is_same(identity)) {
            return Err(Refusal::IdentityRevoked);
        }
        if unix >= token.expires_at {
            return Err(Refusal::TokenExpired);
        }
        if token.kind != identity.kind {
            return Err(Refusal::TokenKind);
        }
        if known.is_some_and(|it| it.revoked_at.is_none()) {
            return Err(Refusal::AlreadyEnrolled);
        }
        let used = self.machines.values().flat_map(|it| &it.record.tokens);
        match used.filter(|it| *it == id).count() < token.uses as usize {
            true => Ok(()),
            false => Err(Refusal::TokenUsed),
        }
    }

    /// A machine that has proved it holds this identity's key. Its file must be written and then
    /// [`confirm`](Self::confirm)ed before it is told. One that is enrolled already is only told again: its last
    /// reply was lost.
    pub fn enroll(
        &mut self,
        unix: u64,
        token: &TokenId,
        identity: Identity,
        names: Names,
    ) -> Result<Named, Refusal> {
        let id = identity.machine_id.clone();
        let old = self.machines.get(&id);
        if let Some(Machine { record, .. }) =
            old.filter(|it| it.is_active() && it.record.identity.is_same(&identity))
        {
            let name = record.name.clone();
            let name_conflict = (name != names.name).then_some(names.name);
            return Ok(Named {
                name,
                name_conflict,
            });
        }
        self.check_token(unix, token, &identity)?;
        let name = self.free_name(&id, &names.name);
        let old = self.machines.remove(&id).map(|it| Box::new(it.record));
        let mut tokens = old.as_ref().map_or(Vec::new(), |it| it.tokens.clone());
        tokens.retain(|it| self.tokens.contains_key(it));
        tokens.push(*token);
        let mut machine = Machine::new(Record {
            identity,
            name: name.clone(),
            was: names.was,
            tokens,
            status: Status::default(),
            retire_at: None,
            last_seen: None,
            quarantined: false,
            let_in: false,
            revoked_at: None,
            left: false,
        });
        machine.pending = Some(old);
        self.machines.insert(id, machine);
        let name_conflict = (name != names.name).then_some(names.name);
        Ok(Named {
            name,
            name_conflict,
        })
    }

    /// Its file is written. False when the enrollment is no longer there.
    pub fn confirm(&mut self, id: &str) -> bool {
        let Some(machine) = self.machines.get_mut(id).filter(|it| it.is_active()) else {
            return false;
        };
        if machine.pending.take().is_some() {
            self.outcome.changed.insert(id.to_owned());
            self.happened(id, Event::Enrolled);
        }
        true
    }

    /// Its file couldn't be written.
    pub fn withdraw(&mut self, id: &str) {
        let Some(pending) = self.machines.get_mut(id).and_then(|it| it.pending.take()) else {
            return;
        };
        self.machines.remove(id);
        if let Some(old) = pending {
            self.machines.insert(id.to_owned(), Machine::new(*old));
        }
        // The write may have got further than its error says.
        self.change(id);
    }

    /// A machine that has proved it is the one with this identity.
    pub fn hello(
        &mut self,
        now: Now,
        conn: Conn,
        identity: &Identity,
        instance: &str,
        names: Names,
        mut status: Status,
    ) -> Result<Named, Refusal> {
        let id = &identity.machine_id;
        let is_free = self.is_free(id, &names.name);
        let machine = self.machines.get_mut(id).ok_or(Refusal::UnknownMachine)?;
        if !machine.record.identity.is_same(identity) || machine.pending.is_some() {
            return Err(Refusal::UnknownMachine);
        }
        if machine.record.revoked_at.is_some() {
            return Err(Refusal::Revoked);
        }
        if machine.record.quarantined {
            return Err(Refusal::Duplicate);
        }
        let link = std::mem::replace(&mut machine.link, Link::Offline);
        let was_online = link != Link::Offline;
        if let Link::Connected {
            conn: old,
            instance: other,
        } = link
        {
            if other != instance && machine.is_clone(other, instance, now.instant) {
                machine.record.quarantined = true;
                self.outcome.closing.push((old, Refusal::Duplicate));
                self.change(id);
                self.happened(id, Event::Quarantined);
                return Err(Refusal::Duplicate);
            }
            self.outcome.closing.push((old, Refusal::Superseded));
        }
        let instance = instance.to_owned();
        machine.link = Link::Connected { conn, instance };
        let record = &mut machine.record;
        let name = match is_free {
            true => names.name.clone(),
            false => record.name.clone(),
        };
        let retire_at = take_retirement(&mut status, now.unix());
        let is_same = record.name == name
            && record.was == names.was
            && record.status == status
            && record.retire_at == retire_at;
        record.name = name.clone();
        record.was = names.was;
        record.status = status;
        record.retire_at = retire_at;
        if !is_same {
            self.change(id);
        } else if !was_online {
            self.outcome.changed.insert(id.clone());
        }
        Ok(Named {
            name,
            name_conflict: (!is_free).then_some(names.name),
        })
    }

    fn connected(&mut self, id: &str, conn: Conn) -> Option<&mut Machine> {
        let machine = self.machines.get_mut(id)?;
        matches!(machine.link, Link::Connected { conn: it, .. } if it == conn).then_some(machine)
    }

    pub fn status(&mut self, id: &str, conn: Conn, unix: u64, mut status: Status) {
        let retire_at = take_retirement(&mut status, unix);
        if let Some(machine) = self.connected(id, conn)
            && (machine.record.status != status || machine.record.retire_at != retire_at)
        {
            machine.record.status = status;
            machine.record.retire_at = retire_at;
            self.change(id);
        }
    }

    /// The connection is gone, and nothing was heard on it since then.
    pub fn closed(&mut self, id: &str, conn: Conn, heard: Instant) {
        if let Some(machine) = self.connected(id, conn) {
            machine.link = Link::Lost { heard };
        }
    }

    /// Time has passed.
    pub fn tick(&mut self, now: Instant, unix: u64) {
        let mut gone = Vec::new();
        for (id, machine) in &mut self.machines {
            if let Link::Lost { heard } = machine.link
                && now.duration_since(heard) >= LEASE
            {
                machine.link = Link::Offline;
                let silent = now.duration_since(heard).as_secs();
                machine.record.last_seen = Some(unix.saturating_sub(silent));
                gone.push(id.clone());
            }
        }
        gone.iter().for_each(|id| self.change(id));

        let is_old = |at: u64, kept: u64| unix >= at.saturating_add(kept);
        let old = |machine: &Machine| {
            let at = machine.record.revoked_at;
            at.is_some_and(|at| is_old(at, TOMBSTONE_KEPT))
        };
        for (id, _) in self.machines.extract_if(.., |_, it| old(it)) {
            self.outcome.unsaved.insert(File::Machine(id));
        }
        let expired = |it: &TokenRecord| is_old(it.expires_at, TOKEN_KEPT);
        for (hash, _) in self.tokens.extract_if(.., |_, it| expired(it)) {
            self.outcome.unsaved.insert(File::Token(hash));
        }
    }

    /// By its ID, or else by its name. A revoked machine's name may be another's by now, and what looks like an ID is
    /// never taken for a name.
    pub fn find(&self, who: &str) -> Option<String> {
        let named = |active: bool| {
            let mut all = self.machines.iter();
            all.find(|(_, it)| it.is_active() == active && it.record.name == who)
                .filter(|_| !is_machine_id(who))
        };
        let found = self.machines.get_key_value(who);
        let found = found.or_else(|| named(true)).or_else(|| named(false));
        found.map(|(id, _)| id.clone())
    }

    /// The machine has proved that it wants to be here no longer. Its key is refused from now on, as a revoked one
    /// is, unless another home may have that key too. Asked again, it says the same.
    pub fn leave(
        &mut self,
        now: Now,
        identity: &Identity,
        instance: &str,
    ) -> Result<Place, Refusal> {
        let id = &identity.machine_id;
        let machine = self.machines.get_mut(id).ok_or(Refusal::UnknownMachine)?;
        if !machine.record.identity.is_same(identity) || machine.pending.is_some() {
            return Err(Refusal::UnknownMachine);
        }
        if machine.record.revoked_at.is_some() {
            return Err(Refusal::Revoked);
        }
        let place = match machine.record.quarantined {
            true if !machine.record.let_in => Place::ShutOut,
            // Its owner has let it in before the copy was gone. Now it is.
            true => {
                machine.end_quarantine();
                self.change(id);
                Place::Kept
            }
            false if machine.is_shared(instance, now.instant) => Place::Kept,
            false => {
                self.end(id, now.unix(), true);
                Place::GivenUp
            }
        };
        // Whoever has left stays with no connection either, also where the other home keeps the place.
        if let Some(machine) = self.machines.get(id)
            && let Link::Connected { conn, instance: it } = &machine.link
            && it == instance
        {
            self.outcome.closing.push((*conn, Refusal::Revoked));
        }
        let is_over = place == Place::GivenUp;
        self.happened(
            id,
            if is_over {
                Event::Left
            } else {
                Event::CopyLeft
            },
        );
        Ok(place)
    }

    /// Its key is worth nothing here any more.
    fn end(&mut self, id: &str, unix: u64, left: bool) {
        let Some(machine) = self.machines.get_mut(id) else {
            return;
        };
        machine.record.revoked_at = Some(unix);
        machine.record.left = left;
        machine.pending = None;
        let link = std::mem::replace(&mut machine.link, Link::Offline);
        if let Link::Connected { conn, .. } = link {
            self.outcome.closing.push((conn, Refusal::Revoked));
        }
        self.change(id);
    }

    /// False when it was revoked before.
    pub fn revoke(&mut self, id: &str, unix: u64) -> bool {
        if !self.machines.get(id).is_some_and(Machine::is_active) {
            return false;
        }
        self.end(id, unix, false);
        self.happened(id, Event::Revoked);
        true
    }

    /// False when it wasn't in quarantine.
    pub fn unquarantine(&mut self, id: &str) -> bool {
        let Some(machine) = self.machines.get_mut(id).filter(|it| it.record.quarantined) else {
            return false;
        };
        machine.end_quarantine();
        machine.record.let_in = true;
        self.change(id);
        self.happened(id, Event::LetIn);
        true
    }
}
