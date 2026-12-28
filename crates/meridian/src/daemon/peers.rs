//! The owner's other machines: which of them are trusted, what the hub says of each, and whether the two go
//! together. It decides and does no I/O.
//!
//! A word that has the form of an ID is only ever an ID. A machine may be called so, and must then be named by its
//! own.
//!
//! **Only a record with the trusted fingerprint says a trusted machine's kind** (`Judged::record`). Don't store the
//! kind: a fingerprint can be replaced without the hub, and then nobody here knows it. This machine's own kind is
//! that of its identity, whatever `hub.kind` says by now.
//!
//! **`check` is the one rule for what may be trusted together**, used before writing and after reading. A second rule
//! beside it could write a file that is refused from then on.

use crate::hub::frame::Admission;
use crate::hub::keys::{Fingerprint, Kind};
use crate::machine::{is_machine_id, is_machine_name};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Another machine, as its owner approved it. The hub changes nothing here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub machine_id: String,
    /// What it is called here, whatever the hub calls it later.
    pub name: String,
    /// Covers its ID, kind and key, so whoever shows a record with this fingerprint is that machine. Of the
    /// kind only that record says anything.
    pub fingerprint: Fingerprint,
    pub approved_at: u64,
}

impl TrustedPeer {
    pub fn is_meant_by(&self, who: &str) -> bool {
        is_meant(who, &self.machine_id, &self.name)
    }
}

fn is_meant(who: &str, machine_id: &str, name: &str) -> bool {
    match is_machine_id(who) {
        true => machine_id == who,
        false => name == who,
    }
}

/// What the hub says of another machine. Only that the machine's key signed its record was checked.
#[derive(Debug, Clone)]
pub enum Known {
    Machine(Box<KnownMachine>),
    /// Its key didn't sign the record that the hub passed on.
    Forged,
    Gone {
        at: u64,
        left: bool,
    },
}

#[derive(Debug, Clone)]
pub struct KnownMachine {
    pub name: String,
    pub kind: Kind,
    pub fingerprint: Fingerprint,
    /// The one that it has now. An older hub doesn't tell them apart, and then it is 0.
    pub connection: Option<u64>,
    /// It was reached since the hub last said something of it. The hub tells of each machine once a second at most, so
    /// one that has just come may answer while the hub still has it as offline.
    pub was_reached: bool,
    pub last_seen: Option<u64>,
    pub admission: Admission,
    pub retire_at: Option<u64>,
    pub os: String,
    pub arch: String,
    pub tags: Vec<String>,
}

/// Whether these can all be trusted at once: each ID and each name means one machine. Checked before they are
/// written and after they are read.
pub fn check(peers: &[TrustedPeer]) -> Result<(), String> {
    let mut ids = HashSet::new();
    let mut words = HashMap::new();
    for peer in peers {
        let (id, name) = (peer.machine_id.as_str(), peer.name.as_str());
        if !is_machine_id(id) || !is_machine_name(name) {
            return Err(format!(
                "it has a machine {name:?} with the ID {id:?}, and one of the two can't be"
            ));
        }
        if !ids.insert(id) {
            return Err(format!("it has {id} twice"));
        }
        for word in [id, name] {
            if let Some(other) = words.insert(word, id).filter(|it| *it != id) {
                return Err(format!("{word} would mean both {other} and {id} in it"));
            }
        }
    }
    Ok(())
}

/// What this machine goes by.
#[derive(Debug)]
pub struct Own {
    pub machine_id: String,
    pub name: String,
}

impl Own {
    pub fn is_meant_by(&self, who: &str) -> bool {
        is_meant(who, &self.machine_id, &self.name)
    }
}

/// Whose a word is, that a machine can't be called by or have as its ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder<'a> {
    Own,
    Trusted(&'a str),
    /// The hub gives it to another one that isn't trusted either.
    Another,
}

/// Whose each word is that no other machine may be trusted by: this machine's own, and those of the trusted ones.
pub struct Meanings<'a>(HashMap<&'a str, Holder<'a>>);

impl<'a> Meanings<'a> {
    pub fn new(own: &'a Own, trusted: &'a [TrustedPeer]) -> Self {
        let mut words = HashMap::new();
        for peer in trusted {
            words.insert(&*peer.machine_id, Holder::Trusted(&peer.machine_id));
            words.insert(&*peer.name, Holder::Trusted(&peer.machine_id));
        }
        words.insert(&*own.machine_id, Holder::Own);
        words.insert(&*own.name, Holder::Own);
        Self(words)
    }

    /// Which of its name and its ID is another machine's.
    pub fn taken<'b>(&self, machine_id: &'b str, name: &'b str) -> Option<(&'b str, Holder<'a>)> {
        [name, machine_id].into_iter().find_map(|word| {
            let holder = self.0.get(word).copied();
            let other = holder.filter(|it| *it != Holder::Trusted(machine_id));
            other.map(|it| (word, it))
        })
    }
}

/// What the owner should know of another machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flaw<'a> {
    /// The hub shows another key than the trusted one.
    KeyChanged,
    /// What the hub shows isn't signed by the key in it.
    BadRecord,
    /// Its name or its ID is another's.
    Taken(&'a str, Holder<'a>),
}

/// A machine that is trusted, that the hub names, or both.
#[derive(Debug)]
pub struct Judged<'a> {
    pub machine_id: &'a str,
    pub trusted: Option<&'a TrustedPeer>,
    pub known: Option<&'a Known>,
    pub flaw: Option<Flaw<'a>>,
}

impl<'a> Judged<'a> {
    /// What the hub says of it, if that can be true: of a trusted machine only what its key has signed.
    pub fn record(&self) -> Option<&'a KnownMachine> {
        match (self.known?, self.trusted) {
            (Known::Machine(it), Some(peer)) => {
                (it.fingerprint == peer.fingerprint).then_some(&**it)
            }
            (Known::Machine(it), None) => Some(it),
            _ => None,
        }
    }

    /// One that isn't trusted and could be.
    pub fn candidate(&self) -> Option<&'a KnownMachine> {
        let is_open = self.trusted.is_none() && self.flaw.is_none();
        self.record().filter(|_| is_open)
    }
}

/// The trusted machines, then the others that the hub names and that haven't gone.
pub fn judge<'a>(
    own: &'a Own,
    trusted: &'a [TrustedPeer],
    known: &'a BTreeMap<String, Known>,
) -> Vec<Judged<'a>> {
    let meanings = Meanings::new(own, trusted);
    let mut called = HashMap::new();
    for it in known.values() {
        if let Known::Machine(it) = it {
            *called.entry(it.name.as_str()).or_insert(0) += 1;
        }
    }
    let mut judged = Vec::with_capacity(trusted.len() + known.len());
    for peer in trusted {
        let known = known.get(&peer.machine_id);
        judged.push(Judged {
            machine_id: &peer.machine_id,
            trusted: Some(peer),
            known,
            flaw: match known {
                Some(Known::Machine(it)) if it.fingerprint != peer.fingerprint => {
                    Some(Flaw::KeyChanged)
                }
                Some(Known::Forged) => Some(Flaw::BadRecord),
                _ => None,
            },
        });
    }
    let trusted: HashSet<_> = trusted.iter().map(|it| it.machine_id.as_str()).collect();
    for (id, it) in known {
        let flaw = match it {
            _ if trusted.contains(id.as_str()) => continue,
            Known::Gone { .. } => continue,
            Known::Forged => Some(Flaw::BadRecord),
            Known::Machine(machine) => {
                let name = machine.name.as_str();
                let is_anothers = called[name] > 1 || (name != id && known.contains_key(name));
                let taken = meanings.taken(id, name);
                let taken = taken.or_else(|| is_anothers.then_some((name, Holder::Another)));
                taken.map(|(word, holder)| Flaw::Taken(word, holder))
            }
        };
        judged.push(Judged {
            machine_id: id,
            trusted: None,
            known: Some(it),
            flaw,
        });
    }
    judged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::keys::{Identity, SigningKey};

    const A: &str = "aaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbb";
    const C: &str = "cccccccccccc";

    fn known(id: &str, name: &str) -> KnownMachine {
        let identity = Identity::sign(&SigningKey::generate(), id, Kind::Sandbox);
        KnownMachine {
            name: name.to_owned(),
            kind: identity.kind,
            fingerprint: identity.fingerprint(),
            connection: Some(1),
            was_reached: false,
            last_seen: None,
            admission: Admission::Accepting,
            retire_at: None,
            os: String::new(),
            arch: String::new(),
            tags: Vec::new(),
        }
    }

    fn trusted(id: &str, name: &str) -> TrustedPeer {
        TrustedPeer {
            machine_id: id.to_owned(),
            name: name.to_owned(),
            fingerprint: known(id, name).fingerprint,
            approved_at: 0,
        }
    }

    fn own() -> Own {
        Own {
            machine_id: "000000000000".to_owned(),
            name: "laptop".to_owned(),
        }
    }

    fn all(machines: &[(&str, &str)]) -> BTreeMap<String, Known> {
        let machine = |(id, name): &(&str, &str)| {
            let machine = Known::Machine(Box::new(known(id, name)));
            ((*id).to_owned(), machine)
        };
        machines.iter().map(machine).collect()
    }

    #[test]
    fn each_word_means_one_trusted_machine() {
        assert_eq!(check(&[trusted(A, A), trusted(B, "desk")]), Ok(()));
        for clash in [
            [trusted(A, "desk"), trusted(B, "desk")],
            [trusted(A, "desk"), trusted(A, "box")],
            [trusted(A, B), trusted(B, "desk")],
            [trusted(B, "desk"), trusted(A, B)],
            [trusted(A, "desk"), trusted("b", "box")],
            [trusted(A, "desk"), trusted(B, "p12")],
        ] {
            assert!(check(&clash).is_err(), "{clash:?}");
        }
    }

    /// Else trusting all of them could write a file that is refused from then on.
    #[test]
    fn all_that_may_be_trusted_can_be_trusted_together() {
        let own = own();
        let peers = [trusted(A, B)];
        // The first is called as the trusted one is, the next has its name as an ID, two share a name, one is called by
        // another's ID, one by its own, and one is this machine.
        let known = all(&[
            (A, "renamed"),
            (B, "box"),
            (C, B),
            ("111111111111", "twin"),
            ("222222222222", "twin"),
            ("333333333333", "dddddddddddd"),
            ("dddddddddddd", "desk"),
            ("eeeeeeeeeeee", "eeeeeeeeeeee"),
            ("ffffffffffff", "laptop"),
            ("000000000000", "posing"),
        ]);
        let judged = judge(&own, &peers, &known);
        let may_be = |it: &&Judged| it.candidate().is_some();
        let may_be: Vec<_> = judged.iter().filter(may_be).collect();
        let ids: Vec<_> = may_be.iter().map(|it| it.machine_id).collect();
        assert_eq!(ids, ["dddddddddddd", "eeeeeeeeeeee"]);
        let mut together = peers.to_vec();
        together.extend(may_be.iter().map(|it| {
            let machine = it.candidate().unwrap();
            trusted(it.machine_id, &machine.name)
        }));
        assert_eq!(check(&together), Ok(()));
    }

    /// The kind too, which the fingerprint covers.
    #[test]
    fn only_the_trusted_key_speaks_for_a_trusted_machine() {
        let (own, known) = (own(), all(&[(A, "desk")]));
        let Known::Machine(record) = &known[A] else {
            unreachable!();
        };
        let mut peers = [trusted(A, "desk")];
        let judged = judge(&own, &peers, &known);
        assert_eq!(judged[0].flaw, Some(Flaw::KeyChanged));
        assert!(judged[0].record().is_none());
        peers[0].fingerprint = record.fingerprint;
        let judged = judge(&own, &peers, &known);
        assert_eq!(judged[0].flaw, None);
        assert_eq!(judged[0].record().unwrap().kind, Kind::Sandbox);
    }
}
