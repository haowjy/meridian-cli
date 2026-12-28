//! What the owner asks of this machine's place at a hub: joining and leaving, whom it trusts, and whether it takes
//! new work. Each step is on disk before the next, in an order that lets the same request finish it.

use super::Daemon;
use super::hub_files::{Device, Drain};
use super::hub_problems::{explain, failed, invalid, key_unreadable, not_joined, problem, told};
use super::hub_trust::{parse_fingerprint, problem_of};
use super::link::Phase;
use super::peers::judge;
use crate::config::edit::{edit_section, user_file};
use crate::config::schema::HubConfig;
use crate::hub::dial;
use crate::hub::frame::Names;
use crate::hub::keys::{Identity, Kind, SigningKey, Token};
use crate::hub::socket::Address;
use crate::limits::{Caller, refused};
use crate::machine::Machine;
use crate::transport::error;
use crate::wire::{HubAnswer, HubEnrolled, HubLeft, HubRequest, HubStatus, unix};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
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
            HubRequest::Enroll {
                url,
                token,
                ca_cert,
            } => self.enroll(&url, &token, ca_cert).await,
            HubRequest::Join {
                url,
                hub_id,
                ca_cert,
            } => {
                self.join(&url, &hub_id, ca_cert).await?;
                self.status()
            }
            HubRequest::Leave => self.leave().await,
            HubRequest::Status => {
                // An error in it is in the answer.
                let _ = self.reload_config();
                self.follow_hub();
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
                                "the hub hasn't let this machine in yet, or hasn't named all the others. It goes on by itself, and \
                                 `meridian-next hub status` says how it stands",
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

    /// The key is on disk before the hub hears of it. The configuration names the hub only afterwards, in
    /// [`join`](Self::join). Cut off anywhere, the same two requests go on from there.
    async fn enroll(
        &self,
        url: &str,
        token: &str,
        ca_cert: Option<PathBuf>,
    ) -> io::Result<HubAnswer> {
        let _turn = self.link.changing.lock().await;
        let address = Address::parse(url).map_err(invalid)?;
        let token = Token::parse(token).ok_or_else(|| {
            invalid(
                "this is no enrollment token, which begins with mhub_. `meridian-next hub token create` on the hub's \
                 machine prints one",
            )
        })?;
        // It is written at the end, which a mistake in it would prevent.
        let config = self.reload_config()?;
        user_file(&self.home.root)?;
        let hub_id = token.hub_id;
        if let (Some(url), Some(joined)) = (&config.url, &config.hub_id)
            && *joined != hub_id.to_string()
        {
            return Err(invalid(format!(
                "this machine is in another hub, {url}, and can be in only one. Leave that first with \
                 `meridian-next hub leave`. The machines it trusts stay trusted"
            )));
        }
        if ca_cert.as_ref().is_some_and(|it| it.to_str().is_none()) {
            return Err(invalid("the path of --ca-cert isn't UTF-8"));
        }
        let Device { key, identity } = self.own_device(&config).await?;
        let kind = identity.kind;
        let machine = Machine::read_or_create(&self.home)?;
        let names = Names::new(machine.name, machine.was);
        let ca_cert = ca_cert.or(config.ca_cert);
        let enrolled = async {
            let greeted = dial::greet(&address, ca_cert.as_deref(), hub_id).await?;
            greeted.enroll(key, token, identity, names).await
        };
        let enrolled = enrolled.await;
        enrolled.map_err(|ended| {
            let mut problem = explain(url, &ended);
            // Here nothing tries again by itself.
            if !ended.is_lasting() && problem.code != "bad_certificate" {
                problem.next_step =
                    "Nothing is lost: once the hub can be reached at that address, run the same \
                                     command again."
                        .to_owned();
            }
            failed(&problem)
        })?;
        Ok(HubAnswer::Enrolled(HubEnrolled {
            hub_id: hub_id.to_string(),
            kind,
            supervised: self.supervised,
        }))
    }

    /// Be in the hub from now on. A connection that is there or on its way is as good as a new one.
    async fn join(
        self: &Rc<Self>,
        url: &str,
        hub_id: &str,
        ca_cert: Option<PathBuf>,
    ) -> io::Result<()> {
        {
            let _turn = self.link.changing.lock().await;
            let mut changes = vec![("url", Some(url)), ("hub_id", Some(hub_id))];
            let ca_cert = ca_cert.as_deref().and_then(Path::to_str);
            changes.extend(ca_cert.map(|it| ("ca_cert", Some(it))));
            edit_section(&self.home.root, "hub", &changes)?;
            self.reload_config()?;
            self.follow_hub();
        }
        self.link.connect(DIAL_LIMIT).await;
        Ok(())
    }

    /// This machine's key, made if it has none.
    async fn own_device(&self, config: &HubConfig) -> io::Result<Device> {
        let machine = Machine::read_or_create(&self.home)?;
        let kind = config.kind;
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
        let own = self.own()?;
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
        let drain = files.drain().err();
        problems.extend(drain.map(|it| told("drain_unreadable", &it)));
        let device = files.device();
        let unreadable = device.as_ref().err().map(key_unreadable);
        // It may be why there is no connection, and that was said above.
        problems.extend(
            unreadable.filter(|it| view.problem.as_ref().is_none_or(|why| why.code != it.code)),
        );
        let identity = device.ok().flatten().map(|it| it.identity);
        let configured = config.as_ref().map_or(Kind::Machine, |it| it.kind);
        let kind = identity.as_ref().map_or(configured, |it| it.kind);
        if kind != configured {
            let (is, wants) = (kind.name(), configured.name());
            problems.push(problem(
                "kind_differs",
                format!(
                    "hub.kind is {wants}, but this machine joined as a {is}, which its key says for good"
                ),
                format!(
                    "To stay a {is}, set hub.kind to {is} in config.toml. To become a {wants}, run `meridian-next hub \
                     leave` and join again."
                ),
            ));
        }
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
            url: config.as_ref().and_then(|it| it.url.clone()),
            hub_id: config.as_ref().and_then(|it| it.hub_id.clone()),
            connected_since,
            next_try,
            name: own.name,
            machine_id: own.machine_id,
            kind,
            fingerprint: identity.map(|it| it.fingerprint().to_string()),
            admission,
            retire_at,
            running: self.running(),
            trusted: trusted.ok().map(|it| it.len()),
            problems,
        };
        Ok(HubAnswer::Status {
            status: Box::new(status),
            supervised: self.supervised,
        })
    }
}
