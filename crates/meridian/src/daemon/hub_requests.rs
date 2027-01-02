//! What the owner asks of this machine's place at a hub: joining and leaving, whom it trusts, and whether it takes
//! new work. Each step is on disk before the next, in an order that lets the same request finish it.
//!
//! **`join` greets the hub, then writes a new key if it needs one, then enrolls, then writes that this machine is in the
//! hub. `leave` tells the hub, then writes that it is in none.** Run again, either goes on from wherever it was killed. In
//! another order the hub could know a key that nobody has. The service comes after joining and after leaving, from the
//! command line, so neither it nor a slow hub makes joining fail: the answer says what is missing.
//!
//! **A machine keeps its key for good, also when it leaves**, and is the same one at every hub that it joins. It gets a
//! new one only where the old one is lost or was made for another ID or kind, or where the hub's owner revoked it: a hub
//! gives a known ID another key only then. The old one stays what this machine is until the hub has taken the new one. A
//! new key is given up at once when the hub's first answer to it is no, never after an answer that can't be read.
//!
//! **Leaving a hub keeps the trusted peers.** Trust is in a machine's key, and a hub can't use it.

use super::Daemon;
use super::hub_files::{Drain, JoinedHub, Membership};
use super::hub_problems::{explain, failed, invalid, key_unreadable, not_joined, problem, told};
use super::hub_trust::problem_of;
use super::link::Phase;
use super::peers::judge;
use crate::hub::frame::{Names, Refusal};
use crate::hub::keys::{Device, Kind, SigningKey, Token};
use crate::hub::socket::{Address, Ended};
use crate::limits::Caller;
use crate::machine::Machine;
use crate::platform;
use crate::transport::{blocking, error};
use crate::wire::{ClientResponse, HubJoined, HubLeft, HubStatus, refused_as, unix};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

/// A dial takes 20 seconds at most, and then the hub names its machines. Another may have been under way.
const DIAL_LIMIT: Duration = Duration::from_secs(45);
/// Leaving works without the hub, so it isn't waited for as long.
const TELL_LIMIT: Duration = Duration::from_secs(8);

impl Daemon {
    /// For whatever would start a CLI. What runs already goes on.
    pub fn takes_new_work(&self) -> io::Result<()> {
        match self.hub_files().drain()? {
            None => Ok(()),
            Some(_) => Err(refused_as(
                "machine_draining",
                "machine_draining: this machine's owner had it take no new work. What runs goes on, and takes \
                 messages. To let it take new work again, its owner runs `meridian-next hub drain --cancel`",
            )),
        }
    }

    /// As the files have it now. A mistake in them is in the answer. The hub's address can hold a password, so
    /// only the owner sees it, as with `config show`.
    pub async fn show_status(
        self: &Rc<Self>,
        caller: &Caller,
        settled: bool,
    ) -> io::Result<ClientResponse> {
        if settled {
            self.link.settled(DIAL_LIMIT, || true).await;
        }
        let _ = self.reread(None);
        self.follow_hub();
        let mut answer = self.status()?;
        if let ClientResponse::HubStatus { status, .. } = &mut answer
            && !caller.is_owner()
            && let Some(url) = status.url.take()
        {
            for problem in &mut status.problems {
                problem.message = problem.message.replace(&url, "the hub's address");
            }
        }
        Ok(answer)
    }

    pub async fn reconnect(self: &Rc<Self>) -> io::Result<ClientResponse> {
        // Whoever joins or leaves is done first.
        drop(self.change_hub().await);
        let own = self.hub_files().membership()?;
        if own.is_none_or(|it| it.hub.is_none()) {
            return Err(not_joined());
        }
        if !self.link.dial_now(DIAL_LIMIT).await {
            return Err(error(
                io::ErrorKind::TimedOut,
                "the hub hasn't let this machine in yet, or hasn't named all the others. It goes on by itself, and \
                 `meridian-next hub status` says how it stands",
            ));
        }
        self.status()
    }

    pub fn drain(&self, retire_at: Option<u64>) -> io::Result<ClientResponse> {
        if retire_at.is_some_and(|at| at <= unix()) {
            return Err(invalid("--retire-at is in the past"));
        }
        let before = self.hub_files().drain().ok().flatten();
        let since = before.map_or_else(unix, |it| it.since);
        self.hub_files().save_drain(&Drain { since, retire_at })?;
        self.link.look();
        self.status()
    }

    pub fn cancel_drain(&self) -> io::Result<ClientResponse> {
        self.hub_files().cancel_drain()?;
        self.link.look();
        self.status()
    }

    /// The key is on disk before the hub hears of it, and the hub is only once it has taken the key. Cut off anywhere,
    /// the same request goes on from there.
    pub async fn join(
        self: &Rc<Self>,
        url: &str,
        token: &str,
        ca_cert: Option<PathBuf>,
        kind: Option<Kind>,
    ) -> io::Result<ClientResponse> {
        let _turn = self.change_hub().await;
        Address::parse(url).map_err(invalid)?;
        let token = Token::parse(token).ok_or_else(|| {
            invalid(
                "this is no enrollment token, which begins with mhub_. `meridian-next hub token create` on the hub's \
                 machine prints one",
            )
        })?;
        let files = self.hub_files();
        let before = files.membership()?;
        let joined = before.as_ref().and_then(|it| it.hub.as_ref());
        if let Some(JoinedHub { url, hub_id, .. }) = joined
            && *hub_id != token.hub_id
        {
            return Err(invalid(format!(
                "this machine is in another hub, {url}, and can be in only one. Leave that first with \
                 `meridian-next hub leave`. The machines it trusts stay trusted"
            )));
        }
        let machine = Machine::read_or_create(&self.home)?;
        let failed = |ended: Ended| {
            let mut problem = explain(url, &machine.id, &ended);
            // Here nothing tries again by itself.
            if ["unreachable", "closed", "too_slow", "busy"].contains(&&*problem.code) {
                problem.next_step = "Look whether the address is right and the hub runs, then run the same command again."
                    .to_owned();
            }
            failed(&problem)
        };
        let ca_cert = match ca_cert {
            None => joined.and_then(|it| it.ca_cert.clone()),
            Some(path) => {
                let shown = path.display().to_string();
                let pem = blocking(move || std::fs::read(path)).await;
                let pem =
                    pem.map_err(|error| failed(Ended::WrongCaCert(format!("{shown}: {error}"))))?;
                Some(String::from_utf8_lossy(&pem).into_owned())
            }
        };
        let hub = JoinedHub {
            url: url.to_owned(),
            hub_id: token.hub_id,
            ca_cert,
        };
        let kind = kind.or(before.as_ref().map(|it| it.device.identity.kind));
        let kind = kind.unwrap_or(Kind::Machine);
        // The hub may have taken in the one that was to come next.
        let keys = before
            .iter()
            .flat_map(|it| it.next.iter().chain([&it.device]));
        let is_ours =
            |it: &&Device| it.identity.machine_id == machine.id && it.identity.kind == kind;
        let mut known = keys.into_iter().find(is_ours).cloned();
        let device = loop {
            let greeted = hub.greet().await.map_err(failed)?;
            let is_new = known.is_none();
            // Only now, so that a hub that was never reached leaves no new key behind.
            let device = match known.take() {
                Some(device) => device,
                None => {
                    let id = machine.id.clone();
                    let make = move || Device::new(SigningKey::generate(), &id, kind);
                    let device = spawn_blocking(make).await?;
                    files.save_membership(Some(&match before.clone() {
                        Some(before) => Membership {
                            next: Some(device.clone()),
                            ..before
                        },
                        None => Membership {
                            device: device.clone(),
                            hub: None,
                            next: None,
                        },
                    }))?;
                    device
                }
            };
            let (key, identity) = (device.key.clone(), device.identity.clone());
            let names = Names::new(machine.name.clone(), machine.was.clone());
            match greeted.enroll(key, token.clone(), identity, names).await {
                Ok(_) => break device,
                Err(Ended::Closed(it)) if !is_new && it.is(Refusal::IdentityRevoked) => {}
                Err(ended) => {
                    // After anything else than the hub's own no it may have taken it in, and the next try needs the same key.
                    if is_new && matches!(&ended, Ended::Closed(it) if it.is_lasting()) {
                        files.save_membership(before.as_ref())?;
                    }
                    return Err(failed(ended));
                }
            }
        };
        let key_replaced = before.is_some_and(|Membership { device: old, .. }| {
            old.identity.machine_id == machine.id && !old.identity.is_same(&device.identity)
        });
        files.save_membership(Some(&Membership {
            device,
            hub: Some(hub),
            next: None,
        }))?;
        // One that is there is as good as a new one. Else it is dialed at once.
        if !self.link.is_connected() {
            self.link.stop();
        }
        Ok(ClientResponse::HubJoined(HubJoined {
            kind,
            supervised: self.supervised,
            key_replaced,
        }))
    }

    /// The hub is told first, while this machine still knows which it is.
    pub async fn leave(self: &Rc<Self>) -> io::Result<ClientResponse> {
        let _turn = self.change_hub().await;
        let files = self.hub_files();
        let before = files.membership()?;
        let id = before.as_ref().map(|it| &it.device.identity.machine_id);
        let mut left = HubLeft {
            was_joined: false,
            machine_id: id.map_or_else(|| self.own_id(), String::clone),
            hub_not_told: None,
            // Trust is in a machine's key and not in the hub. Whoever joins again, there or elsewhere, needn't
            // compare fingerprints anew, and no hub can use it: it hasn't the keys.
            trusted: files.trusted().ok().map(|it| it.len()),
        };
        self.link.stop();
        if let Some(mut own) = before
            && let Some(hub) = own.hub.take()
        {
            left.was_joined = true;
            left.hub_not_told =
                match timeout(TELL_LIMIT, self.tell_leaving(&hub, &own.device)).await {
                    Ok(Ok(())) => None,
                    // It has forgotten this key already.
                    Ok(Err(it)) if ["revoked", "unknown_machine"].contains(&&*it.code) => None,
                    Ok(Err(it)) => Some(it.message),
                    Err(_) => Some(format!("{} doesn't answer", hub.url)),
                };
            files.save_membership(Some(&own))?;
            self.forget_heard(None);
        }
        Ok(ClientResponse::HubLeft(left))
    }

    fn status(&self) -> io::Result<ClientResponse> {
        let files = self.hub_files();
        let own = self.own_at_hub()?;
        let mut problems = Vec::new();
        let view = self.link.view();
        problems.extend(view.problem.clone());
        if let Some(why) = self.config.borrow().last_reload_error(None) {
            problems.push(problem(
                "config_invalid",
                format!("the configuration has a mistake: {why}"),
                match self.hub_config() {
                    Some(_) => "Correct it. Until then what it said before is used.",
                    None => "Correct it. Until then no other machine may do anything here.",
                },
            ));
        }
        if self.says_no_tags() {
            problems.push(problem(
                "config_unusable",
                "hub.tags are too long, or have a control character in them".to_owned(),
                "Correct them in config.toml. Until then the other machines see none.",
            ));
        }
        let named = view.named.as_ref();
        if let Some(taken) = named.and_then(|it| it.name_conflict.as_ref()) {
            problems.push(problem(
                "name_conflict",
                format!("another machine in this hub is called {taken}, as this one is"),
                format!(
                    "The others know this one by the name above. Here {taken} may mean either, so name both by their IDs. \
                     Or choose another name for this one: change `name` in {} and run `meridian-next hub reconnect`.",
                    self.home.root.join("machine.json").display()
                ),
            ));
        }
        let drain = files.drain().err();
        problems.extend(drain.map(|it| told("drain_unreadable", &it)));
        let own_file = files.membership();
        let unreadable = own_file.as_ref().err().map(key_unreadable);
        // It may be why there is no connection, and that was said above.
        problems.extend(
            unreadable.filter(|it| view.problem.as_ref().is_none_or(|why| why.code != it.code)),
        );
        let place = self.link.place();
        if place.is_some()
            && let Some((ends, prevent)) = platform::ends_at_logout(self.supervised)
        {
            problems.push(problem("ends_at_logout", ends.to_owned(), prevent));
        }
        let (hub, identity) = place.map(|it| (it.hub, it.device.identity.clone())).unzip();
        let in_file = own_file.ok().flatten().map(|it| it.device.identity);
        let kind = identity.as_ref().or(in_file.as_ref()).map(|it| it.kind);
        let trusted = files.trusted();
        match &trusted {
            Err(error) => problems.push(told("trusted_peers_unreadable", error)),
            Ok(trusted) => {
                let judged = judge(&own, trusted, &view.known);
                problems.extend(judged.iter().filter_map(problem_of));
            }
        }
        let (connected_since, next_try) = match view.phase {
            Phase::Connected { since } => (Some(since), None),
            Phase::Waiting { next_try } => (None, Some(next_try)),
            Phase::Off | Phase::Unusable | Phase::Dialing => (None, None),
        };
        let (admission, retire_at) = self.admission();
        let status = HubStatus {
            connection: view.phase.connection(),
            hub_id: hub.as_ref().map(|it| it.hub_id.to_string()),
            url: hub.map(|it| it.url),
            connected_since,
            next_try,
            name: own.name,
            machine_id: own.machine_id,
            kind: kind.unwrap_or(Kind::Machine),
            fingerprint: identity.map(|it| it.fingerprint().to_string()),
            admission,
            retire_at,
            running: self.running(),
            trusted: trusted.ok().map(|it| it.len()),
            problems,
        };
        Ok(ClientResponse::HubStatus {
            status: Box::new(status),
            supervised: self.supervised,
        })
    }
}
