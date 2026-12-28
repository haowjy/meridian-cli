//! Which machines a hub has, what they are called and which are there. It decides and does no I/O:
//! `server.rs` tells it what happened and carries out the [`Outcome`].
//!
//! **`hub/presence.rs` decides and does no I/O.** `Hub::settle` carries out what it says. An enrollment is one file:
//! how often a token was used is counted from the machines' files, so never keep a count beside them.
//!
//! **What a machine still has to be told of the others is a set of their IDs, not a queue of frames.** The frame is
//! made when it can be sent, so a machine that reads slowly takes no memory. Don't queue frames for it.
//!
//! **Leaving marks a machine and ends no key** (`Machines::leave`). A copy of its home may still have that key, and
//! the hub can't know: whoever says a valid `hello` later is one, and it is as if nothing had been. So never refuse a
//! key because it left, never remove such an entry after a while, and don't look for signs of a copy: each guess has
//! locked an original out. Only `hub revoke` ends a key, and only the hub's owner a quarantine, whoever leaves.
//!
//! **A name that several machines of a hub have or had means none of them** (`Machines::find`): the owner's command
//! lists them and wants an ID. A machine that left or was revoked gives up its name, so another often has it. If one
//! of them were preferred, `hub revoke <name>` given twice could end the keys of two. For the same reason a next step
//! that is printed on one computer for another names a machine by its ID.

use super::frame::{
    HubFrame, LEASE, Named, Names, Peer, Refusal, Status, Tombstone, from_now, until,
};
use super::keys::{Fingerprint, Identity, Kind, TokenId, TokenKey};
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
    /// What the hub calls it: no two machines that are here have the same.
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
    #[serde(default)]
    pub revoked_at: Option<u64>,
    /// A home that is this machine has left. Its key is good all the same: whoever comes with it is another home that
    /// still has it, and then this is over.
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

/// How it stands with a machine that the hub's owner named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Online,
    Offline,
    Left,
    Revoked,
}

/// One of the machines that a word can mean, with what tells it from the others.
#[derive(Debug, Serialize, Deserialize)]
pub struct Meant {
    pub machine_id: String,
    pub standing: Standing,
    /// When it was last seen, left or was revoked.
    pub at: Option<u64>,
    pub quarantined: bool,
    pub fingerprint: Fingerprint,
}

/// What the hub's owner reads in its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Enrolled,
    Left,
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

    /// Its key is good.
    fn is_active(&self) -> bool {
        self.record.revoked_at.is_none()
    }

    fn is_here(&self) -> bool {
        self.is_active() && !self.record.left
    }

    fn meant(&self, id: &str) -> Meant {
        let record = &self.record;
        let (standing, at) = match (record.revoked_at, &self.link) {
            (Some(at), _) => (Standing::Revoked, Some(at)),
            _ if record.left => (Standing::Left, record.last_seen),
            (None, Link::Offline) => (Standing::Offline, record.last_seen),
            _ => (Standing::Online, None),
        };
        Meant {
            machine_id: id.to_owned(),
            standing,
            at,
            quarantined: record.quarantined,
            fingerprint: record.identity.fingerprint(),
        }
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
        machine.is_some_and(|it| it.is_here() && it.pending.is_none())
    }

    pub fn has(&self, file: &File) -> bool {
        match file {
            File::Machine(id) => self.machines.contains_key(id),
            File::Token(id) => self.tokens.contains_key(id),
        }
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
        let left = record.last_seen.filter(|_| record.left);
        if let Some(at) = record.revoked_at.or(left) {
            return Some(HubFrame::Tombstone(Tombstone {
                machine_id: id.to_owned(),
                kind: record.identity.kind,
                ago: unix.saturating_sub(at),
                left: record.revoked_at.is_none(),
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
            connection: match link {
                Link::Connected { conn, .. } => Some(*conn),
                Link::Offline | Link::Lost { .. } => None,
            },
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
        !others.any(|(_, other)| other.is_here() && other.record.name == name)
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
        let known = self.record(id).ok_or(Refusal::UnknownMachine)?;
        let is_free = self.is_free(id, &names.name);
        let name = match is_free {
            true => names.name.clone(),
            // Its own may be another's too, since it left.
            false => self.free_name(id, &known.name),
        };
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
        let retire_at = take_retirement(&mut status, now.unix());
        let is_same = !std::mem::take(&mut record.left)
            && record.name == name
            && record.was == names.was
            && record.status == status
            && record.retire_at == retire_at;
        record.name = name.clone();
        record.was = names.was;
        record.status = status;
        record.retire_at = retire_at;
        match is_same {
            true => drop(self.outcome.changed.insert(id.clone())),
            false => self.change(id),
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

    /// The machine with this ID, or all that have or had this name. What looks like an ID is never taken for a name.
    /// None of several is preferred: what is done to the first changes which that is, and the same command given again
    /// would reach another.
    pub fn find(&self, who: &str) -> Vec<Meant> {
        let is_id = is_machine_id(who);
        let all = self.machines.iter();
        all.filter(|(id, it)| {
            if is_id {
                *id == who
            } else {
                it.record.name == who
            }
        })
        .map(|(id, it)| it.meant(id))
        .collect()
    }

    /// A home has proved that it has this machine's key, and gives it up. It is said that the machine has left until
    /// someone comes with that key, and nobody has to know whether there is a copy. Whoever is connected now is one, or
    /// is what a crash left, and only the first comes back.
    pub fn leave(&mut self, unix: u64, identity: &Identity) -> Result<(), Refusal> {
        let id = &identity.machine_id;
        let machine = self.machines.get_mut(id).ok_or(Refusal::UnknownMachine)?;
        if !machine.record.identity.is_same(identity) || machine.pending.is_some() {
            return Err(Refusal::UnknownMachine);
        }
        if !machine.is_active() {
            return Err(Refusal::Revoked);
        }
        machine.record.left = true;
        machine.record.last_seen = Some(unix);
        let link = std::mem::replace(&mut machine.link, Link::Offline);
        if let Link::Connected { conn, .. } = link {
            self.outcome.closing.push((conn, Refusal::Superseded));
        }
        self.change(id);
        self.happened(id, Event::Left);
        Ok(())
    }

    /// Its key is worth nothing here any more.
    fn end(&mut self, id: &str, unix: u64) {
        let Some(machine) = self.machines.get_mut(id) else {
            return;
        };
        machine.record.revoked_at = Some(unix);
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
        self.end(id, unix);
        self.happened(id, Event::Revoked);
        true
    }

    /// False when it wasn't in quarantine.
    pub fn unquarantine(&mut self, id: &str) -> bool {
        let Some(machine) = self.machines.get_mut(id).filter(|it| it.record.quarantined) else {
            return false;
        };
        machine.record.quarantined = false;
        machine.driven_out.clear();
        machine.returns.clear();
        self.change(id);
        self.happened(id, Event::LetIn);
        true
    }
}
