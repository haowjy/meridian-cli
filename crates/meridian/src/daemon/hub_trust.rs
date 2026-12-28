//! The owner's other machines, as they are asked for and shown: which there are, and whom this machine trusts.
//!
//! **A fingerprint is computed here from the signed record**, never copied from a frame, and a refusal never prints
//! the right one: an agent or a script would only paste it back.

use super::Daemon;
use super::hub_problems::{failed, invalid, not_joined, problem};
use super::link::Phase;
use super::peers::{Flaw, Holder, Judged, Known, KnownMachine, Meanings, Own, TrustedPeer, judge};
use crate::hub::keys::Fingerprint;
use crate::limits::refused;
use crate::machine::{Machine, is_machine_id};
use crate::wire::{
    ClientResponse, HubCandidate, HubChange, HubMachine, HubMachines, HubPresence, HubProblem,
    HubTrust, HubTrustChange, unix,
};
use std::io;
use std::rc::Rc;

/// As people compare it: in hyphenated groups, so that it is one word to copy.
fn parse_fingerprint(text: &str) -> io::Result<Fingerprint> {
    let digits: String = text
        .chars()
        .filter(|it| !matches!(it, '-' | ':' | ' '))
        .collect();
    Fingerprint::parse(&digits.to_lowercase()).ok_or_else(|| {
        invalid(
            "this isn't a whole fingerprint, which has 64 hexadecimal digits. `meridian-next hub status` on that \
             machine shows its own",
        )
    })
}

/// A machine that someone names: as it is trusted, as the hub shows it, or both.
struct Found {
    machine_id: String,
    trusted: Option<TrustedPeer>,
    known: Option<Known>,
}

impl Found {
    fn machine(&self) -> Option<&KnownMachine> {
        match &self.known {
            Some(Known::Machine(machine)) => Some(machine),
            _ => None,
        }
    }
}

fn is_whose(holder: Holder) -> String {
    match holder {
        Holder::Own => "this machine's own".to_owned(),
        Holder::Trusted(id) => format!("that of the trusted machine {id}"),
        Holder::Another => "also another machine's".to_owned(),
    }
}

/// What the owner should do about a machine, if anything.
pub fn problem_of(judged: &Judged) -> Option<HubProblem> {
    let id = judged.machine_id;
    let name = judged.trusted.map(|it| it.name.as_str());
    Some(match (judged.flaw?, name) {
        (Flaw::KeyChanged, name) => {
            let name = name.unwrap_or(id);
            let word = if is_machine_id(name) { id } else { name };
            problem(
                "key_changed",
                format!("the hub shows another key for {name} ({id}) than the one that is trusted"),
                format!(
                    "If {name} joined again since, compare fingerprints with it and run `meridian-next hub trust \
                     --replace {word}`. If not, someone may be posing as it. Until then only the old key is trusted."
                ),
            )
        }
        (Flaw::BadRecord, Some(name)) => problem(
            "bad_record",
            format!("what the hub passes on as {name} ({id}) isn't signed by the key in it"),
            "Don't trust this hub before you know why. Your trust in that machine is as it was.",
        ),
        (Flaw::BadRecord, None) => problem(
            "bad_record",
            format!("what the hub passes on as {id} isn't signed by the key in it"),
            "Don't trust this hub before you know why.",
        ),
        (Flaw::Taken(word, holder), _) if word == id => problem(
            "name_taken",
            format!(
                "the hub shows a machine with the ID {id}, but that is {}",
                is_whose(holder)
            ),
            "It can't be trusted beside that one.",
        ),
        (Flaw::Taken(name, holder), _) => problem(
            "name_taken",
            format!(
                "the hub calls {id} {name}, but that name is {}",
                is_whose(holder)
            ),
            match holder {
                Holder::Trusted(old) => format!(
                    "If that one has left the hub and joined again, it is this one now: run `meridian-next hub trust \
                     --remove {old}`, then trust {id} after comparing fingerprints. Until then {name} means {old} here."
                ),
                _ => format!("Here {name} doesn't mean {id}. Name it by its ID."),
            },
        ),
    })
}

fn describe(judged: &Judged, is_connected: bool) -> HubMachine {
    let mut row = row(judged.machine_id, judged.known, is_connected);
    row.problem = problem_of(judged);
    row.kind = judged.record().map(|it| it.kind);
    match (judged.trusted, judged.flaw) {
        (Some(peer), _) => {
            row.hub_name = row.hub_name.filter(|it| *it != peer.name);
            row.name = Some(peer.name.clone());
            row.trusted = true;
            row.approved_at = Some(peer.approved_at);
            row.fingerprint = Some(peer.fingerprint.to_string());
        }
        (None, None) => row.name = row.hub_name.take(),
        (None, Some(_)) => {}
    }
    row
}

impl Daemon {
    /// What this machine goes by at the hub, for its owner to see, and to find a hub that calls two machines the same.
    /// **No request is resolved by it** ([`machine_called`](Self::machine_called)): a hub that gave this machine
    /// another's name would have what is meant for that one done here.
    pub fn own_at_hub(&self) -> io::Result<Own> {
        let own = self.own()?;
        let view = self.link.view();
        Ok(Own {
            name: view.named.as_ref().map_or(own.name, |it| it.name.clone()),
            ..own
        })
    }

    /// What this machine goes by here.
    pub fn own(&self) -> io::Result<Own> {
        let Machine { id, name, .. } = Machine::read_or_create(&self.home)?;
        Ok(Own {
            machine_id: id,
            name,
        })
    }

    pub fn list_machines(&self) -> io::Result<ClientResponse> {
        let trusted = self.hub_files().trusted()?;
        let own = self.own_at_hub()?;
        let view = self.link.view();
        let is_connected = self.link.is_connected();
        let judged = judge(&own, &trusted, &view.known);
        Ok(ClientResponse::HubMachines(HubMachines {
            connection: view.phase.connection(),
            machines: judged.iter().map(|it| describe(it, is_connected)).collect(),
        }))
    }

    /// By its ID, or by the name of a trusted machine, and only then by what the hub calls one.
    fn find(&self, who: &str, trusted: &[TrustedPeer]) -> io::Result<Option<Found>> {
        let view = self.link.view();
        if let Some(peer) = trusted.iter().find(|it| it.is_meant_by(who)) {
            return Ok(Some(Found {
                machine_id: peer.machine_id.clone(),
                known: view.known.get(&peer.machine_id).cloned(),
                trusted: Some(peer.clone()),
            }));
        }
        let is_id = is_machine_id(who);
        let is_it = |id: &str, it: &Known| match it {
            _ if is_id => id == who,
            Known::Machine(it) => it.name == who,
            _ => false,
        };
        let mut found = view.known.iter().filter(|(id, it)| is_it(id, it));
        let first = found.next();
        if found.next().is_some() {
            return Err(invalid(format!(
                "the hub calls more than one machine {who}. Name it by its ID, which `meridian-next hub list` shows"
            )));
        }
        Ok(first.map(|(id, it)| Found {
            machine_id: id.clone(),
            trusted: None,
            known: Some(it.clone()),
        }))
    }

    /// Why nothing can be asked of the hub now.
    pub fn not_connected(&self) -> io::Error {
        let view = self.link.view();
        match (&view.problem, view.phase) {
            (Some(problem), _) => failed(problem),
            (None, Phase::Off) => not_joined(),
            (None, _) => invalid(
                "the hub hasn't named all its machines yet, as the connection is only being made. Try again in a moment",
            ),
        }
    }

    /// Why a machine isn't among those the hub names.
    fn no_machine(&self, who: &str, trusted: &[TrustedPeer]) -> io::Error {
        let view = self.link.view();
        if is_machine_id(who) {
            let known = view.known.iter().filter_map(|(id, it)| match it {
                Known::Machine(it) => Some((id, &it.name)),
                _ => None,
            });
            let mut all = trusted
                .iter()
                .map(|it| (&it.machine_id, &it.name))
                .chain(known);
            if let Some((id, _)) = all.find(|(_, name)| *name == who) {
                return invalid(format!(
                    "no machine here has the ID {who}. {id} is called so, but what looks like an ID is only taken for \
                     one: name that machine by its own"
                ));
            }
        }
        if self.link.is_connected() {
            return invalid(format!(
                "the hub knows no machine {who}, or it has left or was revoked. `meridian-next hub list` shows the others"
            ));
        }
        let why = self.not_connected();
        invalid(format!(
            "{who} isn't trusted here, and the hub can't be asked about it: {why}"
        ))
    }

    pub fn candidate(&self, who: &str) -> io::Result<ClientResponse> {
        let trusted = self.hub_files().trusted()?;
        let found = self.find(who, &trusted)?;
        let found = found.ok_or_else(|| self.no_machine(who, &trusted))?;
        let machine = self.shown(who, &found)?;
        Ok(ClientResponse::HubCandidate(HubCandidate {
            name: match &found.trusted {
                Some(peer) => peer.name.clone(),
                None => {
                    self.may_be_trusted(&machine.name, &found.machine_id, &trusted)?;
                    machine.name.clone()
                }
            },
            kind: machine.kind,
            fingerprint: machine.fingerprint.to_string(),
            trusted_fingerprint: found.trusted.as_ref().map(|it| it.fingerprint.to_string()),
            machine_id: found.machine_id,
        }))
    }

    /// The record that the hub passed on, if it is a machine's.
    fn shown<'a>(&self, who: &str, found: &'a Found) -> io::Result<&'a KnownMachine> {
        let give = "Its owner can read its fingerprint to you there, from `meridian-next hub status`: give that with \
                    --fingerprint";
        match &found.known {
            Some(Known::Machine(machine)) => Ok(machine),
            Some(Known::Forged) => Err(refused(format!(
                "what the hub passes on as {who} isn't signed by the key in it, so it may not be trusted"
            ))),
            Some(Known::Gone { left: true, .. }) => Err(invalid(format!(
                "{who} has left the hub. If it joined again, it has another ID, which `meridian-next hub list` shows: \
                     trust that one"
            ))),
            Some(Known::Gone { left: false, .. }) => {
                Err(invalid(format!("{who} was revoked on the hub. {give}")))
            }
            None => Err(invalid(format!(
                "the hub shows no key of {who} now. {give}"
            ))),
        }
    }

    /// Beside this machine and those that are trusted already.
    fn may_be_trusted(
        &self,
        name: &str,
        machine_id: &str,
        trusted: &[TrustedPeer],
    ) -> io::Result<()> {
        let own = self.own_at_hub()?;
        let meanings = Meanings::new(&own, trusted);
        let Some((word, holder)) = meanings.taken(machine_id, name) else {
            return Ok(());
        };
        let next_step = match holder {
            Holder::Trusted(other) => format!(
                ". If that one has left the hub and joined again as this one, run `meridian-next hub trust --remove \
                 {other}` first. If it only has another name by now, do so too, and trust both again"
            ),
            _ => String::new(),
        };
        let whose = is_whose(holder);
        Err(refused(format!(
            "the hub calls {machine_id} {name}, but {word} is {whose}, and nothing may mean two machines{next_step}"
        )))
    }

    pub fn trust(
        self: &Rc<Self>,
        who: &str,
        fingerprint: &str,
        replace: bool,
    ) -> io::Result<ClientResponse> {
        let fingerprint = parse_fingerprint(fingerprint)?;
        let files = self.hub_files();
        let mut trusted = files.trusted()?;
        let found = self.find(who, &trusted)?;
        let found = found.ok_or_else(|| self.no_machine(who, &trusted))?;
        let differs = || {
            refused(format!(
                "this isn't the fingerprint of the key that the hub shows for {who}. Look for a mistake in it. If there \
                 is none, the hub passes on another key than that machine's, so don't trust what it shows"
            ))
        };
        let Some(mut peer) = found.trusted.clone() else {
            if replace {
                return Err(invalid(format!(
                    "{who} isn't trusted, so there is no key to replace: `meridian-next hub trust {who}`"
                )));
            }
            let machine = self.shown(who, &found)?;
            if machine.fingerprint != fingerprint {
                return Err(differs());
            }
            self.may_be_trusted(&machine.name, &found.machine_id, &trusted)?;
            let peer = approve(&found.machine_id, machine);
            trusted.push(peer.clone());
            files.save_trusted(trusted)?;
            self.link.news.notify_waiters();
            return Ok(changed(&peer, HubChange::Trusted));
        };
        if peer.fingerprint == fingerprint {
            return Ok(changed(&peer, HubChange::Unchanged));
        }
        if !replace {
            return Err(refused(format!(
                "{who} is trusted already, with another key. If it joined again since, run `meridian-next hub trust \
                 --replace {who}`. If not, someone may be posing as it"
            )));
        }
        // Without the hub, what its owner says is enough. What the hub said before may be of the old key.
        let shown = found.machine().filter(|_| self.link.is_connected());
        if shown.is_some_and(|it| it.fingerprint != fingerprint) {
            return Err(differs());
        }
        peer.fingerprint = fingerprint;
        peer.approved_at = unix();
        trusted
            .iter_mut()
            .filter(|it| it.machine_id == peer.machine_id)
            .for_each(|it| *it = peer.clone());
        files.save_trusted(trusted)?;
        self.end_dealings(&peer.machine_id);
        Ok(changed(&peer, HubChange::Replaced))
    }

    /// A key that changed is never taken this way, nor a name that is another's.
    pub fn trust_all(&self) -> io::Result<ClientResponse> {
        let files = self.hub_files();
        let trusted = files.trusted()?;
        if !self.link.is_connected() {
            return Err(self.not_connected());
        }
        let own = self.own_at_hub()?;
        let view = self.link.view();
        let judged = judge(&own, &trusted, &view.known);
        let approved: Vec<_> = judged
            .iter()
            .filter_map(|it| Some(approve(it.machine_id, it.candidate()?)))
            .collect();
        let answer = HubTrust {
            machines: approved
                .iter()
                .map(|it| change(it, HubChange::Trusted))
                .collect(),
            skipped: judged.iter().filter_map(problem_of).collect(),
            ..HubTrust::default()
        };
        if !approved.is_empty() {
            files.save_trusted([&trusted[..], &approved].concat())?;
            self.link.news.notify_waiters();
        }
        Ok(ClientResponse::HubTrust(answer))
    }

    pub fn distrust(self: &Rc<Self>, who: &str) -> io::Result<ClientResponse> {
        let files = self.hub_files();
        let mut trusted = files.trusted()?;
        let at = trusted.iter().position(|it| it.is_meant_by(who));
        let at = at.ok_or_else(|| {
            if trusted.iter().any(|it| it.name == who) {
                return self.no_machine(who, &trusted);
            }
            invalid(format!(
                "no machine {who} is trusted here. `meridian-next hub list` shows those that are"
            ))
        })?;
        let peer = trusted.remove(at);
        files.save_trusted(trusted)?;
        self.end_dealings(&peer.machine_id);
        let (runs_here, runs_there) = self.shared_with(&peer.machine_id);
        Ok(ClientResponse::HubTrust(HubTrust {
            runs_here,
            runs_there,
            ..only(&peer, HubChange::Removed)
        }))
    }
}

impl Daemon {
    /// The spawns that run here for that machine, and those that it runs for this one. Nothing about trust ends them.
    fn shared_with(&self, machine_id: &str) -> (Vec<String>, Vec<String>) {
        let (mut here, mut there) = (Vec::new(), Vec::new());
        for thread in self.in_memory() {
            let thread = thread.borrow();
            let process = &thread.state.process;
            if process.ended.is_some() {
                continue;
            }
            let started_for = thread.state.runs_for(process.proc_num);
            if started_for.is_some_and(|it| it.machine == machine_id) {
                here.push(thread.handle.clone());
            }
            if process
                .remote()
                .is_some_and(|it| it.asked.machine == machine_id)
            {
                there.push(thread.handle.clone());
            }
        }
        here.sort();
        there.sort();
        (here, there)
    }
}

fn approve(machine_id: &str, machine: &KnownMachine) -> TrustedPeer {
    TrustedPeer {
        machine_id: machine_id.to_owned(),
        name: machine.name.clone(),
        fingerprint: machine.fingerprint,
        approved_at: unix(),
    }
}

fn change(peer: &TrustedPeer, change: HubChange) -> HubTrustChange {
    HubTrustChange {
        machine_id: peer.machine_id.clone(),
        name: peer.name.clone(),
        fingerprint: peer.fingerprint.to_string(),
        change,
    }
}

fn changed(peer: &TrustedPeer, how: HubChange) -> ClientResponse {
    ClientResponse::HubTrust(only(peer, how))
}

fn only(peer: &TrustedPeer, how: HubChange) -> HubTrust {
    HubTrust {
        machines: vec![change(peer, how)],
        ..HubTrust::default()
    }
}

/// What the hub says of it, with its name there as `hub_name`.
pub fn row(machine_id: &str, known: Option<&Known>, is_connected: bool) -> HubMachine {
    let mut row = HubMachine {
        name: None,
        hub_name: None,
        machine_id: machine_id.to_owned(),
        kind: None,
        trusted: false,
        approved_at: None,
        fingerprint: None,
        presence: HubPresence::Unknown,
        last_seen: None,
        admission: None,
        retire_at: None,
        os: None,
        arch: None,
        tags: Vec::new(),
        problem: None,
    };
    let presence = match known {
        None => HubPresence::Absent,
        Some(Known::Forged) => HubPresence::Unknown,
        Some(Known::Gone { at, left }) => {
            row.last_seen = Some(*at);
            match left {
                true => HubPresence::Left,
                false => HubPresence::Revoked,
            }
        }
        Some(Known::Machine(it)) => {
            row.hub_name = Some(it.name.clone());
            row.fingerprint = Some(it.fingerprint.to_string());
            row.last_seen = it.last_seen;
            row.admission = Some(it.admission);
            row.retire_at = it.retire_at;
            row.os = Some(it.os.clone());
            row.arch = Some(it.arch.clone());
            row.tags = it.tags.clone();
            match it.connection.is_some() || it.was_reached {
                true => HubPresence::Online,
                false => HubPresence::Offline,
            }
        }
    };
    if is_connected {
        row.presence = presence;
    }
    row
}
