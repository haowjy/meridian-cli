//! What the owner asks of this machine's place at a hub: joining and leaving, whom it trusts, and whether it takes
//! new work. Each step is on disk before the next, in an order that lets the same request finish it.
//!
//! **`join` greets the hub, then writes the device key, then enrolls, then installs the service, then writes `[hub]`.
//! `leave` tells the hub, then forgets the ID, then clears `[hub]`, then deletes the key, then removes the service.**
//! Run again, either goes on from wherever it was killed. In another order the hub could know a key that nobody has.
//! What the machine was is in the key's file, so after that kill only this says it right. A new key is deleted at
//! once when the hub's own answer is no, never after one that can't be read; and one without `[hub]` is no
//! membership.
//!
//! **Joining is two requests, `Enroll` and `Join`, with the service between them**, so that only the daemon that
//! stays dials. From `Enroll` on, neither the service nor a slow hub makes the command fail: the answer says what is
//! missing.
//!
//! **Leaving a hub keeps the trusted peers.** Trust is in a machine's key, and a hub can't use it.

use super::Daemon;
use super::hub_files::Drain;
use super::hub_problems::{explain, failed, invalid, key_unreadable, not_joined, problem, told};
use super::hub_trust::problem_of;
use super::link::Phase;
use super::peers::judge;
use crate::config::edit::{edit_section, user_file};
use crate::config::schema::HubConfig;
use crate::hub::dial;
use crate::hub::frame::Names;
use crate::hub::keys::{Device, Kind, SigningKey, Token};
use crate::hub::socket::{Address, Ended};
use crate::limits::Caller;
use crate::machine::Machine;
use crate::platform;
use crate::transport::error;
use crate::wire::{ClientResponse, HubEnrolled, HubLeft, HubStatus, refused_as, unix};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

/// A dial takes 20 seconds at most, and then the hub names its machines. Another may have been under way.
const DIAL_LIMIT: Duration = Duration::from_secs(45);
/// Leaving works without the hub, so it isn't waited for as long.
const TELL_LIMIT: Duration = Duration::from_secs(8);

fn is_configured(config: &HubConfig) -> bool {
    config.url.is_some() || config.hub_id.is_some()
}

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

    /// As the configuration has it now. A mistake in that is in the answer. The hub's address can hold a password, so
    /// only the owner sees it, as with `config show`.
    pub fn show_status(self: &Rc<Self>, caller: &Caller) -> io::Result<ClientResponse> {
        let _ = self.reread_user_configuration();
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
        let turn = self.change_hub().await;
        self.reread_user_configuration()?;
        drop(turn);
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

    /// The key is on disk before the hub hears of it, and is gone again when the hub refuses it. The configuration names the hub only afterwards, in
    /// [`join`](Self::join). Cut off anywhere, the same two requests go on from there.
    pub async fn enroll(
        self: &Rc<Self>,
        url: &str,
        token: &str,
        ca_cert: Option<PathBuf>,
    ) -> io::Result<ClientResponse> {
        let _turn = self.change_hub().await;
        let address = Address::parse(url).map_err(invalid)?;
        let token = Token::parse(token).ok_or_else(|| {
            invalid(
                "this is no enrollment token, which begins with mhub_. `meridian-next hub token create` on the hub's \
                 machine prints one",
            )
        })?;
        // It is written at the end, which a mistake in it would prevent.
        let config = &self.reread_user_configuration()?.user_config.hub;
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
        let ca_cert = ca_cert.or_else(|| config.ca_cert.clone());
        let machine = Machine::read_or_create(&self.home)?;
        let device = self.own_device(&machine, config.kind)?;
        let is_new = device.is_none();
        let failed = |ended: Ended| {
            let mut problem = explain(url, &machine.id, &ended);
            // Here nothing tries again by itself.
            if ["unreachable", "closed", "too_slow", "busy"].contains(&&*problem.code) {
                problem.next_step = "Look whether the address is right and the hub runs, then run the same command again."
                    .to_owned();
            }
            failed(&problem)
        };
        let greeted = dial::greet(&address, ca_cert.as_deref(), hub_id).await;
        let greeted = greeted.map_err(failed)?;
        // Only now, so that a hub that was never reached leaves no key behind.
        let Device { key, identity } = match device {
            Some(device) => device,
            None => self.new_device(&machine.id, config.kind).await?,
        };
        let kind = identity.kind;
        let names = Names::new(machine.name.clone(), machine.was.clone());
        if let Err(ended) = greeted.enroll(key, token, identity, names).await {
            // After anything else than the hub's own no it may have taken it in, and the next try needs the same key.
            if is_new && matches!(&ended, Ended::Closed(it) if it.is_lasting()) {
                self.hub_files().delete_device()?;
            }
            return Err(failed(ended));
        }
        Ok(ClientResponse::HubEnrolled(HubEnrolled {
            hub_id: hub_id.to_string(),
            kind,
            supervised: self.supervised,
        }))
    }

    /// Be in the hub from now on. A connection that is there or on its way is as good as a new one.
    pub async fn join(
        self: &Rc<Self>,
        url: &str,
        hub_id: &str,
        ca_cert: Option<PathBuf>,
    ) -> io::Result<ClientResponse> {
        {
            let _turn = self.change_hub().await;
            let mut changes = vec![("url", Some(url)), ("hub_id", Some(hub_id))];
            let ca_cert = ca_cert.as_deref().and_then(Path::to_str);
            changes.extend(ca_cert.map(|it| ("ca_cert", Some(it))));
            edit_section(&self.home.root, "hub", &changes)?;
            self.reread_user_configuration()?;
        }
        self.link.connect(DIAL_LIMIT).await;
        self.status()
    }

    /// This machine's key, if it has one.
    fn own_device(&self, machine: &Machine, kind: Kind) -> io::Result<Option<Device>> {
        let device = self.hub_files().device()?;
        if let Some(Device { identity, .. }) = &device
            && (identity.machine_id != machine.id || identity.kind != kind)
        {
            return Err(invalid(format!(
                "this machine's key was made for the {} {}, and it is the {} {} now. Run `meridian-next hub leave`, which \
                 deletes that key, then join",
                identity.kind.name(),
                identity.machine_id,
                kind.name(),
                machine.id
            )));
        }
        Ok(device)
    }

    async fn new_device(&self, machine_id: &str, kind: Kind) -> io::Result<Device> {
        let machine_id = machine_id.to_owned();
        let make = move || Device::new(SigningKey::generate(), &machine_id, kind);
        let device = spawn_blocking(make).await?;
        self.hub_files().save_device(&device)?;
        Ok(device)
    }

    /// The hub is told first, while there is a key to say it with. Then this home forgets its ID, which the hub holds for
    /// that key and would take no other for, then the hub, so that nobody dials it, and last the key: cut off anywhere,
    /// the same command still finds it, and in it what this machine was.
    pub async fn leave(self: &Rc<Self>) -> io::Result<ClientResponse> {
        let _turn = self.change_hub().await;
        let config = &self.reread_user_configuration()?.user_config.hub;
        let files = self.hub_files();
        let was_joined = is_configured(config);
        let has_key = files.has_device();
        let device = files.device().ok().flatten();
        let mut left = HubLeft {
            was_joined,
            was_unfinished: has_key && !was_joined,
            machine_id: device.map_or_else(|| self.own_id(), |it| it.identity.machine_id),
            hub_not_told: None,
            // Trust is in a machine's key and not in the hub. Whoever joins again, there or elsewhere, needn't
            // compare fingerprints anew, and no hub can use it: it hasn't the keys.
            trusted: files.trusted().ok().map(|it| it.len()),
        };
        self.link.stop();
        if was_joined {
            left.hub_not_told = match self.hub_address() {
                Some(Ok(hub)) => match timeout(TELL_LIMIT, self.tell_leaving(&hub)).await {
                    Ok(Ok(())) => None,
                    // It has forgotten this key already.
                    Ok(Err(it)) if ["revoked", "unknown_machine"].contains(&&*it.code) => None,
                    Ok(Err(it)) => Some(it.message),
                    Err(_) => Some(format!("{} doesn't answer", hub.url)),
                },
                Some(Err(why)) => Some(why),
                None => Some("the configuration names none".to_owned()),
            };
        }
        if was_joined || has_key {
            Machine::forget(&self.home)?;
            self.forget_hub()?;
        }
        Ok(ClientResponse::HubLeft(left))
    }

    fn forget_hub(&self) -> io::Result<()> {
        let changes = [("url", None), ("hub_id", None), ("ca_cert", None)];
        edit_section(&self.home.root, "hub", &changes)?;
        self.forget_heard(None);
        self.hub_files().delete_device()?;
        self.reread_user_configuration().map(drop)
    }

    fn status(&self) -> io::Result<ClientResponse> {
        let files = self.hub_files();
        let own = self.own_at_hub()?;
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
                    "The others know this one by the name above. Here {taken} may mean either, so name both by their IDs. \
                     Or choose another name for this one: change `name` in {} and run `meridian-next hub reconnect`.",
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
        let is_joined = config.as_ref().is_some_and(is_configured);
        // A key alone is no membership.
        let identity = device.ok().flatten().map(|it| it.identity);
        if identity.is_some() && !is_joined {
            problems.push(problem(
                "join_unfinished",
                "a join was cut off before this machine was in the hub".to_owned(),
                "Run the same `meridian-next hub join` again, or `meridian-next hub leave` to forget it.",
            ));
        }
        let identity = identity.filter(|_| is_joined);
        if is_joined && let Some((ends, prevent)) = platform::ends_at_logout(self.supervised) {
            problems.push(problem("ends_at_logout", ends.to_owned(), prevent));
        }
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
        Ok(ClientResponse::HubStatus {
            status: Box::new(status),
            supervised: self.supervised,
        })
    }
}
