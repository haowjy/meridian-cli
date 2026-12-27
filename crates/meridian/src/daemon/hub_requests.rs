//! What the owner asks of this machine's place at a hub: joining and leaving, whom it trusts, and whether it takes
//! new work. Each step is on disk before the next, in an order that lets the same request finish it.

use super::Daemon;
use super::hub_files::{Device, Drain, TrustedPeer};
use super::link::{Known, KnownMachine, Phase, explain, unix};
use crate::config::edit::edit_section;
use crate::config::schema::{HubConfig, HubKind};
use crate::hub::dial;
use crate::hub::frame::{Admission, Names};
use crate::hub::keys::{Fingerprint, Identity, Kind, SigningKey, Token};
use crate::hub::socket::Address;
use crate::limits::{Caller, refused};
use crate::machine::Machine;
use crate::transport::error;
use crate::wire::{
    HubAnswer, HubCandidate, HubConnection, HubLeft, HubMachine, HubMachines, HubPresence,
    HubProblem, HubRequest, HubStatus, HubTrust, HubTrustChange,
};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

/// A dial takes 20 seconds at most, and one may have been under way.
const DIAL_LIMIT: Duration = Duration::from_secs(45);
/// Leaving works without the hub, so it isn't waited for as long.
const TELL_LIMIT: Duration = Duration::from_secs(8);

fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

/// Of an error whose first line says what is wrong, and the next what to do.
pub fn told(code: &str, error: &io::Error) -> HubProblem {
    let text = error.to_string();
    let (message, next_step) = text.split_once('\n').unwrap_or((&text, ""));
    problem(code, message.to_owned(), next_step)
}

fn failed(problem: &HubProblem) -> io::Error {
    io::Error::other(format!("{}\n{}", problem.message, problem.next_step))
}

fn problem(code: &str, message: String, next_step: impl Into<String>) -> HubProblem {
    HubProblem {
        code: code.to_owned(),
        message,
        next_step: next_step.into(),
    }
}

fn admission_name(admission: Admission) -> String {
    let name = match admission {
        Admission::Accepting => "accepting",
        Admission::Draining => "draining",
        Admission::Drained => "drained",
    };
    name.to_owned()
}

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
struct Named {
    machine_id: String,
    trusted: Option<TrustedPeer>,
    known: Option<Known>,
}

impl Named {
    fn machine(&self) -> Option<&KnownMachine> {
        match &self.known {
            Some(Known::Machine(machine)) => Some(machine),
            _ => None,
        }
    }
}

impl Daemon {
    /// For whatever would start a CLI. What runs already goes on.
    pub fn takes_new_work(&self) -> io::Result<()> {
        match self.hub_files().drain()? {
            None => Ok(()),
            Some(_) => Err(refused(
                "machine_draining: this machine's owner had it take no new work. What runs goes on, and takes \
                 messages. To let it take new work again, its owner runs `meridian-next hub drain --cancel`",
            )),
        }
    }

    pub async fn hub(
        self: &Rc<Self>,
        caller: &Caller,
        request: HubRequest,
    ) -> io::Result<HubAnswer> {
        if !caller.is_owner() && !matches!(request, HubRequest::Status | HubRequest::List) {
            return Err(refused(
                "only this machine's owner, at a shell, says which hub it is in, whom it trusts and whether it \
                 takes new work. An agent may run `meridian hub status` and `meridian hub list`",
            ));
        }
        match request {
            HubRequest::Join {
                url,
                token,
                ca_cert,
            } => {
                self.join(url, &token, ca_cert).await?;
                self.status()
            }
            HubRequest::Leave => self.leave().await,
            HubRequest::Status => {
                // An error in it is in the answer.
                let _ = self.reload_config();
                self.status()
            }
            HubRequest::List => self.list(),
            HubRequest::Reconnect => {
                self.reload_config()?;
                self.follow_hub();
                match self.hub_address() {
                    None => return Err(not_joined()),
                    Some(Err(_)) => {}
                    Some(Ok(_)) => {
                        if !self.link.dial_now(DIAL_LIMIT).await {
                            return Err(error(
                                io::ErrorKind::TimedOut,
                                "the hub doesn't answer. It is tried again by itself",
                            ));
                        }
                    }
                }
                self.status()
            }
            HubRequest::Candidate { machine } => self.candidate(&machine),
            HubRequest::Trust {
                machine,
                fingerprint,
                replace,
            } => self.trust(&machine, parse_fingerprint(&fingerprint)?, replace),
            HubRequest::TrustAll => self.trust_all(),
            HubRequest::Distrust { machine } => self.distrust(&machine),
            HubRequest::Drain { retire_at } => {
                if retire_at.is_some_and(|at| at <= unix()) {
                    return Err(invalid("--retire-at is in the past"));
                }
                let before = self.hub_files().drain().ok().flatten();
                let since = before.map_or_else(unix, |it| it.since);
                self.hub_files().save_drain(&Drain { since, retire_at })?;
                self.link.look();
                self.status()
            }
            HubRequest::CancelDrain => {
                self.hub_files().cancel_drain()?;
                self.link.look();
                self.status()
            }
        }
    }

    /// The key is on disk before the hub hears of it, and the configuration names the hub only once this
    /// machine is enrolled there. Cut off in between, the same request goes on from there.
    async fn join(
        self: &Rc<Self>,
        url: String,
        token: &str,
        ca_cert: Option<PathBuf>,
    ) -> io::Result<()> {
        let _turn = self.link.changing.lock().await;
        let address = Address::parse(&url).map_err(invalid)?;
        let token = Token::parse(token).ok_or_else(|| {
            invalid(
                "this is no enrollment token, which begins with mhub_. `meridian-next hub token create` on the hub's \
                 machine prints one",
            )
        })?;
        // It is written at the end, which a mistake in it would prevent.
        let config = self.reload_config()?;
        let hub_id = token.hub_id.to_string();
        if let (Some(url), Some(joined)) = (&config.url, &config.hub_id)
            && *joined != hub_id
        {
            return Err(invalid(format!(
                "this machine is in another hub, {url}, and can be in only one. Leave that first with \
                 `meridian-next hub leave`. The machines it trusts stay trusted"
            )));
        }
        let device = self.own_device(&config).await?;
        let ca_cert = ca_cert.or(config.ca_cert);
        let ca_cert = ca_cert.map(|path| {
            let path = path.into_os_string().into_string();
            path.map_err(|_| invalid("the path of --ca-cert isn't UTF-8"))
        });
        let ca_cert = ca_cert.transpose()?;
        let names = {
            let machine = Machine::read_or_create(&self.home)?;
            Names {
                name: machine.name,
                was: machine.was,
            }
        };
        let enrolled = async {
            let greeted =
                dial::greet(&address, ca_cert.as_deref().map(Path::new), token.hub_id).await?;
            let Device { key, identity } = device;
            greeted.enroll(key, token, identity, names).await
        };
        let enrolled = enrolled.await;
        enrolled.map_err(|ended| {
            let mut problem = explain(&url, &ended);
            // Here nothing tries again by itself.
            if !ended.is_lasting() && problem.code != "bad_certificate" {
                problem.next_step =
                    "Nothing is lost: once the hub can be reached at that address, run the same \
                                     command again."
                        .to_owned();
            }
            failed(&problem)
        })?;
        let changes = [
            ("url", Some(url.as_str())),
            ("hub_id", Some(hub_id.as_str())),
            ("ca_cert", ca_cert.as_deref()),
        ];
        edit_section(&self.home.root, "hub", &changes)?;
        self.reload_config()?;
        self.follow_hub();
        if !self.link.is_connected() {
            self.link.dial_now(DIAL_LIMIT).await;
        }
        Ok(())
    }

    /// This machine's key, made if it has none.
    async fn own_device(&self, config: &HubConfig) -> io::Result<Device> {
        let machine = Machine::read_or_create(&self.home)?;
        let kind = match config.kind {
            HubKind::Machine => Kind::Machine,
            HubKind::Sandbox => Kind::Sandbox,
        };
        let files = self.hub_files();
        if let Some(device) = files.device()? {
            let Identity {
                machine_id,
                kind: made_for,
                ..
            } = &device.identity;
            if *machine_id != machine.id || *made_for != kind {
                return Err(invalid(format!(
                    "this machine's key was made for the {} {machine_id}, and it is the {} {} now. Run \
                     `meridian-next hub leave`, which deletes that key, then join",
                    made_for.name(),
                    kind.name(),
                    machine.id
                )));
            }
            return Ok(device);
        }
        let make = move || {
            let key = SigningKey::generate();
            let identity = Identity::sign(&key, &machine.id, kind);
            let key = Arc::new(key);
            Device { key, identity }
        };
        let device = spawn_blocking(make).await?;
        files.save_device(&device)?;
        Ok(device)
    }

    /// The hub is told first, while there is a key to say it with. Then the configuration forgets the hub, so
    /// that nobody dials it, and last the key goes.
    async fn leave(self: &Rc<Self>) -> io::Result<HubAnswer> {
        let _turn = self.link.changing.lock().await;
        let config = self.reload_config()?;
        let files = self.hub_files();
        let is_configured = config.url.is_some() || config.hub_id.is_some();
        let was_joined = is_configured || files.has_device();
        let mut hub_not_told = None;
        if was_joined {
            self.link.stop();
            hub_not_told = match self.hub_address() {
                Some(Ok(hub)) => {
                    let told = timeout(TELL_LIMIT, self.tell_leaving(&hub)).await;
                    match told {
                        Ok(Ok(())) => None,
                        // It has forgotten this key already.
                        Ok(Err(it)) if ["revoked", "unknown_machine"].contains(&&*it.code) => None,
                        Ok(Err(it)) => Some(it.message),
                        Err(_) => Some(format!("{} doesn't answer", hub.url)),
                    }
                }
                Some(Err(why)) => Some(why),
                None => {
                    Some("the configuration names none, as when a join didn't finish".to_owned())
                }
            };
            let left = self.forget_hub();
            self.follow_hub();
            left?;
        }
        Ok(HubAnswer::Left(HubLeft {
            was_joined,
            hub_not_told,
            // Trust is in a machine's key and not in the hub. Whoever joins again, there or elsewhere, needn't
            // compare fingerprints anew, and no hub can use it: it hasn't the keys.
            trusted: files.trusted().ok().map(|it| it.len()),
        }))
    }

    fn forget_hub(&self) -> io::Result<()> {
        let changes = [("url", None), ("hub_id", None), ("ca_cert", None)];
        edit_section(&self.home.root, "hub", &changes)?;
        self.hub_files().delete_device()?;
        self.reload_config().map(drop)
    }

    fn status(&self) -> io::Result<HubAnswer> {
        let files = self.hub_files();
        let machine = Machine::read_or_create(&self.home)?;
        let config = self.hub_config();
        let mut problems = Vec::new();
        let view = self.link.view();
        problems.extend(view.problem.clone());
        if let Some(why) = self.config.borrow().last_reload_error(None) {
            problems.push(problem(
                "config_invalid",
                format!("the configuration has a mistake: {why}"),
                match config {
                    Some(_) => "Correct it. Until then what it said before is used.",
                    None => "Correct it. Until then this machine connects to no hub.",
                },
            ));
        }
        let named = view.named.as_ref();
        if let Some(taken) = named.and_then(|it| it.name_conflict.as_ref()) {
            problems.push(problem(
                "name_conflict",
                format!("another machine in this hub is called {taken}, as this one is"),
                format!(
                    "The others know this one by the name above. To choose another, change `name` in {} and run \
                     `meridian-next hub reconnect`.",
                    self.home.root.join("machine.json").display()
                ),
            ));
        }
        let mut read = |found: Option<io::Error>, code: &str| {
            problems.extend(found.map(|error| told(code, &error)));
        };
        read(files.drain().err(), "drain_unreadable");
        let device = files.device();
        let identity = device.as_ref().ok().and_then(|it| it.as_ref());
        let fingerprint = identity.map(|it| it.identity.fingerprint().to_string());
        // Without a connection, that is why there is none, and it was said above.
        if matches!(view.phase, Phase::Connected { .. } | Phase::Off) {
            read(device.err(), "key_unreadable");
        }
        let trusted = files.trusted();
        let count = trusted.as_ref().ok().map(Vec::len);
        match &trusted {
            Err(_) => read(trusted.err(), "trusted_peers_unreadable"),
            Ok(trusted) => {
                let rows = self.rows(trusted)?;
                problems.extend(rows.into_iter().filter_map(|it| it.problem));
            }
        }
        let (connection, connected_since, next_try) = match view.phase {
            Phase::Off => (self.off(), None, None),
            Phase::Dialing => (HubConnection::Connecting, None, None),
            Phase::Waiting { next_try } => (HubConnection::Waiting, None, Some(next_try)),
            Phase::Connected { since } => (HubConnection::Connected, Some(since), None),
        };
        let (admission, retire_at) = self.admission();
        let name = named.map_or(machine.name, |it| it.name.clone());
        Ok(HubAnswer::Status(Box::new(HubStatus {
            connection,
            url: config.as_ref().and_then(|it| it.url.clone()),
            hub_id: config.as_ref().and_then(|it| it.hub_id.clone()),
            connected_since,
            next_try,
            name,
            machine_id: machine.id,
            kind: match config.map(|it| it.kind) {
                Some(HubKind::Sandbox) => Kind::Sandbox,
                _ => Kind::Machine,
            }
            .name()
            .to_owned(),
            fingerprint,
            admission: admission_name(admission),
            retire_at,
            running: self.running(),
            trusted: count,
            problems,
        })))
    }

    fn off(&self) -> HubConnection {
        match self.hub_config().is_some_and(|it| it.url.is_some()) {
            true => HubConnection::Unusable,
            false => HubConnection::NotJoined,
        }
    }

    /// Here, where the hub's word for it doesn't count: this machine's own, and those of the machines that are
    /// trusted. Whose the name is, if it is another's than this ID's.
    fn holder_of(
        &self,
        name: &str,
        machine_id: &str,
        trusted: &[TrustedPeer],
    ) -> io::Result<Option<String>> {
        let own = Machine::read_or_create(&self.home)?;
        let own_name = self.link.view().named.as_ref().map(|it| it.name.clone());
        if name == own_name.unwrap_or(own.name) || name == own.id {
            return Ok(Some("this machine's own".to_owned()));
        }
        let mut others = trusted.iter().filter(|it| it.machine_id != machine_id);
        let holder = others.find(|it| it.name == name || it.machine_id == name);
        Ok(holder.map(|it| format!("that of the trusted machine {}", it.machine_id)))
    }

    /// Each machine that is trusted, and each that the hub names.
    fn rows(&self, trusted: &[TrustedPeer]) -> io::Result<Vec<HubMachine>> {
        let view = self.link.view();
        let is_connected = self.link.is_connected();
        let mut rows = Vec::new();
        for peer in trusted {
            let known = view.known.get(&peer.machine_id);
            let mut row = row(&peer.machine_id, known, is_connected);
            let (name, id) = (&peer.name, &peer.machine_id);
            row.problem = match known {
                Some(Known::Machine(it)) if it.fingerprint != peer.fingerprint => Some(problem(
                    "key_changed",
                    format!(
                        "the hub shows another key for {name} ({id}) than the one that is trusted"
                    ),
                    format!(
                        "If {name} joined again since, compare fingerprints with it and run `meridian-next hub trust \
                         --replace {name}`. If not, someone may be posing as it. Until then only the old key is trusted."
                    ),
                )),
                Some(Known::Forged) => Some(problem(
                    "bad_record",
                    format!(
                        "what the hub passes on as {name} ({id}) isn't signed by the key in it"
                    ),
                    "Don't trust this hub before you know why. Your trust in that machine is as it was.",
                )),
                _ => None,
            };
            row.hub_name = row.hub_name.filter(|it| it != name);
            row.name = Some(name.clone());
            row.kind = Some(peer.kind.name().to_owned());
            row.trusted = true;
            row.approved_at = Some(peer.approved_at);
            row.fingerprint = Some(peer.fingerprint.to_string());
            rows.push(row);
        }
        for (id, known) in &view.known {
            let is_trusted = trusted.iter().any(|it| it.machine_id == *id);
            if is_trusted || matches!(known, Known::Gone { .. }) {
                continue;
            }
            let mut row = row(id, Some(known), is_connected);
            if let Some(name) = row.hub_name.take() {
                let holder = self.holder_of(&name, id, trusted)?;
                let is_twice = view.known.iter().any(|(other, it)| {
                    other != id && matches!(it, Known::Machine(it) if it.name == name)
                });
                let holder = holder.or_else(|| is_twice.then(|| "also another machine's".into()));
                match holder {
                    None => row.name = Some(name),
                    Some(holder) => {
                        row.problem = Some(problem(
                            "name_taken",
                            format!("the hub calls {id} {name}, but that name is {holder}"),
                            format!("Here {name} doesn't mean {id}. Name it by its ID."),
                        ));
                        row.hub_name = Some(name);
                    }
                }
            } else {
                row.problem = Some(problem(
                    "bad_record",
                    format!("what the hub passes on as {id} isn't signed by the key in it"),
                    "Don't trust this hub before you know why.",
                ));
            }
            rows.push(row);
        }
        Ok(rows)
    }

    fn list(&self) -> io::Result<HubAnswer> {
        let trusted = self.hub_files().trusted()?;
        let machines = self.rows(&trusted)?;
        let connection = match self.link.view().phase {
            Phase::Off => self.off(),
            Phase::Dialing => HubConnection::Connecting,
            Phase::Waiting { .. } => HubConnection::Waiting,
            Phase::Connected { .. } => HubConnection::Connected,
        };
        Ok(HubAnswer::Machines(HubMachines {
            connection,
            machines,
        }))
    }

    /// By the ID or the name of a trusted machine, and only then by what the hub says.
    fn find(&self, who: &str, trusted: &[TrustedPeer]) -> io::Result<Option<Named>> {
        let view = self.link.view();
        let by_id = trusted.iter().find(|it| it.machine_id == who);
        let found = by_id.or_else(|| trusted.iter().find(|it| it.name == who));
        if let Some(peer) = found {
            return Ok(Some(Named {
                machine_id: peer.machine_id.clone(),
                known: view.known.get(&peer.machine_id).cloned(),
                trusted: Some(peer.clone()),
            }));
        }
        let known = |id: &String, known: &Known| Named {
            machine_id: id.clone(),
            trusted: None,
            known: Some(known.clone()),
        };
        if let Some((id, it)) = view.known.get_key_value(who) {
            return Ok(Some(known(id, it)));
        }
        let mut called = view.known.iter();
        let mut called = called
            .by_ref()
            .filter(|(_, it)| matches!(it, Known::Machine(it) if it.name == who));
        let first = called.next();
        if called.next().is_some() {
            return Err(invalid(format!(
                "the hub calls more than one machine {who}. Name it by its ID, which `meridian-next hub list` shows"
            )));
        }
        Ok(first.map(|(id, it)| known(id, it)))
    }

    /// Why a machine isn't among those the hub names.
    fn no_machine(&self, who: &str) -> io::Error {
        let view = self.link.view();
        if self.link.is_connected() {
            return invalid(format!(
                "the hub knows no machine {who}. `meridian-next hub list` shows those it knows"
            ));
        }
        let why = match (&view.problem, view.phase) {
            (Some(problem), _) => problem.message.clone(),
            (None, Phase::Off) => return not_joined(),
            (None, _) => "the connection to the hub is only being made; try again".to_owned(),
        };
        invalid(format!(
            "{who} isn't trusted here, and the hub can't be asked about it: {why}"
        ))
    }

    fn candidate(&self, who: &str) -> io::Result<HubAnswer> {
        let trusted = self.hub_files().trusted()?;
        let found = self.find(who, &trusted)?;
        let found = found.ok_or_else(|| self.no_machine(who))?;
        let machine = self.shown(who, &found)?;
        Ok(HubAnswer::Candidate(HubCandidate {
            name: match &found.trusted {
                Some(peer) => peer.name.clone(),
                None => {
                    self.may_be_called(&machine.name, &found.machine_id, &trusted)?;
                    machine.name.clone()
                }
            },
            kind: machine.kind.name().to_owned(),
            fingerprint: machine.fingerprint.to_string(),
            trusted_fingerprint: found.trusted.as_ref().map(|it| it.fingerprint.to_string()),
            machine_id: found.machine_id,
        }))
    }

    /// The record that the hub passed on, if it is a machine's.
    fn shown<'a>(&self, who: &str, found: &'a Named) -> io::Result<&'a KnownMachine> {
        let give = "Its owner can read its fingerprint to you there, from `meridian-next hub status`: give that with \
                    --fingerprint";
        match &found.known {
            Some(Known::Machine(machine)) => Ok(machine),
            Some(Known::Forged) => Err(refused(format!(
                "what the hub passes on as {who} isn't signed by the key in it, so it may not be trusted"
            ))),
            Some(Known::Gone { left: true, .. }) => {
                Err(invalid(format!("{who} has left the hub. {give}")))
            }
            Some(Known::Gone { left: false, .. }) => {
                Err(invalid(format!("{who} was revoked on the hub. {give}")))
            }
            None => Err(invalid(format!(
                "the hub shows no key of {who} now. {give}"
            ))),
        }
    }

    fn may_be_called(
        &self,
        name: &str,
        machine_id: &str,
        trusted: &[TrustedPeer],
    ) -> io::Result<()> {
        match self.holder_of(name, machine_id, trusted)? {
            None => Ok(()),
            Some(holder) => Err(refused(format!(
                "the hub calls {machine_id} {name}, but that name is {holder}, and no name may mean two \
                 machines. If the trusted one has another name by now, run `meridian-next hub trust --remove {name}` and \
                 trust both again"
            ))),
        }
    }

    fn trust(&self, who: &str, fingerprint: Fingerprint, replace: bool) -> io::Result<HubAnswer> {
        let files = self.hub_files();
        let mut trusted = files.trusted()?;
        let found = self.find(who, &trusted)?;
        let found = found.ok_or_else(|| self.no_machine(who))?;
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
            self.may_be_called(&machine.name, &found.machine_id, &trusted)?;
            let peer = approve(&found.machine_id, machine);
            trusted.push(peer.clone());
            files.save_trusted(trusted)?;
            return Ok(changed(&peer, "trusted"));
        };
        if peer.fingerprint == fingerprint {
            return Ok(changed(&peer, "unchanged"));
        }
        if !replace {
            return Err(refused(format!(
                "{who} is trusted already, with another key. If it joined again since, run `meridian-next hub trust \
                 --replace {who}`. If not, someone may be posing as it"
            )));
        }
        // Without the hub, what its owner says is enough. The fingerprint covers the rest. What the hub said
        // before may be of the old key.
        if let Some(machine) = found.machine().filter(|_| self.link.is_connected()) {
            if machine.fingerprint != fingerprint {
                return Err(differs());
            }
            peer.kind = machine.kind;
        }
        peer.fingerprint = fingerprint;
        peer.approved_at = unix();
        trusted
            .iter_mut()
            .filter(|it| it.machine_id == peer.machine_id)
            .for_each(|it| *it = peer.clone());
        files.save_trusted(trusted)?;
        Ok(changed(&peer, "replaced"))
    }

    /// A key that changed is never taken this way, nor a name that is another's.
    fn trust_all(&self) -> io::Result<HubAnswer> {
        let files = self.hub_files();
        let mut trusted = files.trusted()?;
        if !self.link.is_connected() {
            let why = self.link.view().problem.as_ref().map(failed);
            return Err(why.unwrap_or_else(not_joined));
        }
        let rows = self.rows(&trusted)?;
        let mut machines = Vec::new();
        for row in rows.iter().filter(|it| !it.trusted && it.problem.is_none()) {
            let view = self.link.view();
            if let Some(Known::Machine(machine)) = view.known.get(&row.machine_id) {
                let peer = approve(&row.machine_id, machine);
                machines.push(change(&peer, "trusted"));
                trusted.push(peer);
            }
        }
        if !machines.is_empty() {
            files.save_trusted(trusted)?;
        }
        Ok(HubAnswer::Trust(HubTrust {
            machines,
            skipped: rows.into_iter().filter_map(|it| it.problem).collect(),
        }))
    }

    fn distrust(&self, who: &str) -> io::Result<HubAnswer> {
        let files = self.hub_files();
        let mut trusted = files.trusted()?;
        let at = trusted.iter().position(|it| it.machine_id == who);
        let at = at.or_else(|| trusted.iter().position(|it| it.name == who));
        let at = at.ok_or_else(|| {
            invalid(format!(
                "no machine {who} is trusted here. `meridian-next hub list` shows those that are"
            ))
        })?;
        let peer = trusted.remove(at);
        files.save_trusted(trusted)?;
        Ok(changed(&peer, "removed"))
    }
}

fn not_joined() -> io::Error {
    invalid(
        "this machine is in no hub. `meridian-next hub join <address> --token <token>` joins one",
    )
}

fn approve(machine_id: &str, machine: &KnownMachine) -> TrustedPeer {
    TrustedPeer {
        machine_id: machine_id.to_owned(),
        kind: machine.kind,
        name: machine.name.clone(),
        fingerprint: machine.fingerprint,
        approved_at: unix(),
    }
}

fn change(peer: &TrustedPeer, change: &str) -> HubTrustChange {
    HubTrustChange {
        machine_id: peer.machine_id.clone(),
        name: peer.name.clone(),
        fingerprint: peer.fingerprint.to_string(),
        change: change.to_owned(),
    }
}

fn changed(peer: &TrustedPeer, how: &str) -> HubAnswer {
    HubAnswer::Trust(HubTrust {
        machines: vec![change(peer, how)],
        skipped: Vec::new(),
    })
}

/// What the hub says of it, with its name there as `hub_name`.
fn row(machine_id: &str, known: Option<&Known>, is_connected: bool) -> HubMachine {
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
            row.kind = Some(it.kind.name().to_owned());
            row.fingerprint = Some(it.fingerprint.to_string());
            row.last_seen = it.last_seen;
            row.admission = Some(admission_name(it.admission));
            row.retire_at = it.retire_at;
            row.os = Some(it.os.clone());
            row.arch = Some(it.arch.clone());
            row.tags = it.tags.clone();
            match it.online {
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
