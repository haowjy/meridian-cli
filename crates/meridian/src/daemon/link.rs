//! The daemon's one connection to the hub that `[hub]` names: made, kept and made again, and what the hub says of
//! the other machines. Without `hub.url` there is no task for it. Nothing here is waited for by anything
//! local, and nothing the hub says counts as true.

use super::Daemon;
use super::hub_files::HubFiles;
use super::hub_requests::told;
use crate::config::schema::HubConfig;
use crate::hub::dial::{self, Welcomed};
use crate::hub::frame::{
    Admission, Capabilities, HubFrame, MachineFrame, Named, Names, Refusal, Status,
};
use crate::hub::keys::{Fingerprint, HubId, Kind};
use crate::hub::retry::{Now, Retry, Step};
use crate::hub::socket::{Address, Ended, Outbox, Socket, certificate_problem};
use crate::machine::{Machine, is_machine_id, is_machine_name};
use crate::transport::{Home, error, random_id};
use crate::wire::HubProblem;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{Mutex, Notify};
use tokio::task::{AbortHandle, spawn_blocking, spawn_local};
use tokio::time::{sleep, timeout};

/// A person has a few. Each takes some memory here, and a hub could name any number.
const MOST_MACHINES: usize = 2000;

pub fn unix() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.map_or(0, |it| it.as_secs())
}

/// Which hub, as `[hub]` has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubAddress {
    pub url: String,
    pub address: Address,
    pub hub_id: HubId,
    pub ca_cert: Option<PathBuf>,
}

impl HubAddress {
    /// `None` when the machine is in no hub.
    fn of(config: &HubConfig) -> Option<Result<Self, String>> {
        let url = config.url.clone()?;
        let read = || {
            let hub_id = config.hub_id.as_deref();
            let hub_id = hub_id
                .ok_or("hub.url is set, but hub.hub_id isn't, which says which hub is meant")?;
            let hub_id = HubId::parse(hub_id).ok_or("hub.hub_id isn't a hub's ID")?;
            let is_said = own_status(config, Admission::Accepting, None).is_valid();
            is_said
                .then_some(())
                .ok_or("hub.tags are too long, or have a control character in them")?;
            Ok(Self {
                address: Address::parse(&url)?,
                hub_id,
                ca_cert: config.ca_cert.clone(),
                url,
            })
        };
        Some(read())
    }
}

fn own_status(config: &HubConfig, admission: Admission, retire_at: Option<u64>) -> Status {
    Status {
        admission,
        retire_at,
        capabilities: Capabilities {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            // What can be launched here depends on the login shell's environment, which nobody asks for yet.
            harnesses: Vec::new(),
            tags: config.tags.clone(),
        },
        projects: Vec::new(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Off,
    Dialing,
    Waiting {
        next_try: u64,
    },
    Connected {
        since: u64,
    },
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
    pub online: bool,
    pub last_seen: Option<u64>,
    pub admission: Admission,
    pub retire_at: Option<u64>,
    pub os: String,
    pub arch: String,
    pub tags: Vec<String>,
}

#[derive(Default)]
pub struct View {
    pub phase: Phase,
    /// Why there is no connection. It stays while the next one is tried.
    pub problem: Option<HubProblem>,
    /// What the hub calls this machine.
    pub named: Option<Named>,
    /// By ID, as of the last connection.
    pub known: BTreeMap<String, Known>,
}

struct Running {
    hub: HubAddress,
    task: AbortHandle,
}

pub struct Link {
    /// Never on disk, where a copy of this machine would have the same.
    instance_id: String,
    running: RefCell<Option<Running>>,
    view: RefCell<View>,
    /// For the task: something it goes by has changed.
    wake: Notify,
    /// For whoever waits for the task: a dial has ended.
    tried: Notify,
    /// Counts the times that someone wanted a new connection, and which of those the last dial was for.
    wanted: Cell<u64>,
    served: Cell<u64>,
    /// Held while the machine joins or leaves.
    pub changing: Mutex<()>,
}

/// Why no connection came about, or it ended.
struct Failure {
    problem: HubProblem,
    lasting: bool,
}

impl Failure {
    fn of(hub: &HubAddress, ended: &Ended) -> Self {
        Self {
            problem: explain(&hub.url, ended),
            lasting: ended.is_lasting(),
        }
    }

    /// A file of this machine's own, which its owner may repair at any time.
    fn own(problem: &io::Error) -> Self {
        Self {
            problem: told("not_ready", problem),
            lasting: false,
        }
    }
}

/// What a hub sends may be anything, and goes to a terminal.
fn printable(text: &str) -> String {
    text.chars()
        .map(|it| if it.is_control() { ' ' } else { it })
        .collect()
}

pub fn explain(url: &str, ended: &Ended) -> HubProblem {
    const REJOIN: &str = "Run `meridian-next hub leave`, then join again with a new token. This machine then has a new \
         key, so the machines that trust it need `meridian-next hub trust --replace`.";
    const TOKEN: &str = "Make another on the hub's machine with `meridian-next hub token create`, and join with that.";
    let certificate = match ended {
        Ended::Broken(problem) => certificate_problem(problem),
        _ => None,
    };
    if let Some(why) = certificate {
        return HubProblem {
            code: "bad_certificate".to_owned(),
            message: format!("the certificate of {url} isn't accepted: {}", printable(&why)),
            next_step: "If the hub has a certificate of its own, join again with --ca-cert and the certificate that \
                        signed it."
                .to_owned(),
        };
    }
    let (code, message, next_step) = match ended {
        Ended::Broken(problem) => (
            "unreachable",
            format!("{url} can't be reached: {problem}"),
            "Look whether the hub runs and this machine is online. It is tried again by itself, at least every 30 \
             seconds.",
        ),
        Ended::WrongHub => (
            "wrong_hub",
            format!("another hub answers at {url} than the one that was meant"),
            "Look whether the address and the token are of the same hub. If the hub was set up anew: `meridian-next \
             hub leave`, then join it.",
        ),
        Ended::BadFrame => (
            "bad_frame",
            format!("what {url} sent can't be read"),
            "Look whether it is a Meridian hub, and whether both are up to date.",
        ),
        Ended::Closed(closed) => {
            let refusal = Refusal::ALL.into_iter().find(|it| closed.is(*it));
            let word = closed.reason.split(':').next().unwrap_or_default();
            let next_step = match refusal {
                Some(Refusal::VersionMismatch | Refusal::BadFrame) => {
                    "Upgrade Meridian here or on the hub's machine, whichever is older."
                }
                Some(Refusal::UnknownMachine) => {
                    "The hub has lost its data, or had another. Join again with a new token."
                }
                Some(Refusal::Revoked | Refusal::IdentityRevoked) => REJOIN,
                Some(Refusal::AlreadyEnrolled) => {
                    "This machine had another key before. On the hub's machine, run `meridian-next hub revoke` with this \
                     machine's name or ID, then join again."
                }
                Some(Refusal::Duplicate) => {
                    "This home was copied, and both copies run. On the copy, run `meridian-next hub leave` and delete \
                     `machine.json` from its home: it is a machine of its own then, and can join. After that, run \
                     `meridian-next hub unquarantine` on the hub's machine."
                }
                Some(Refusal::TokenKind) => {
                    "Make one with the right --kind, or set hub.kind in config.toml."
                }
                Some(Refusal::TokenUnknown | Refusal::TokenExpired | Refusal::TokenUsed) => TOKEN,
                Some(Refusal::BadSignature) => {
                    "Look whether Meridian is up to date on both machines."
                }
                Some(Refusal::TooSlow | Refusal::Superseded | Refusal::Busy) | None => {
                    "It is tried again by itself."
                }
            };
            let known = refusal.map(|_| printable(word));
            return HubProblem {
                code: known.unwrap_or_else(|| "closed".to_owned()),
                message: format!("the hub refuses: {}", printable(&ended.to_string())),
                next_step: next_step.to_owned(),
            };
        }
    };
    HubProblem {
        code: code.to_owned(),
        message: printable(&message),
        next_step: next_step.to_owned(),
    }
}

/// From 0 to 1.
fn random() -> f64 {
    let mut bytes = [0; 4];
    let filled = getrandom::fill(&mut bytes);
    filled.map_or(1.0, |()| {
        f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX)
    })
}

impl Link {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            instance_id: random_id()?,
            running: RefCell::default(),
            view: RefCell::default(),
            wake: Notify::new(),
            tried: Notify::new(),
            wanted: Cell::new(0),
            served: Cell::new(0),
            changing: Mutex::default(),
        })
    }

    pub fn view(&self) -> std::cell::Ref<'_, View> {
        self.view.borrow()
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.view().phase, Phase::Connected { .. })
    }

    /// What this machine says of itself may have changed.
    pub fn look(&self) {
        self.wake.notify_one();
    }

    /// Dial now, and return once that has gone one way or the other. False when it takes too long.
    pub async fn dial_now(&self, limit: Duration) -> bool {
        let number = self.wanted.get() + 1;
        self.wanted.set(number);
        self.wake.notify_one();
        let wait = async {
            loop {
                let tried = self.tried.notified();
                if self.served.get() >= number || self.running.borrow().is_none() {
                    return;
                }
                tried.await;
            }
        };
        timeout(limit, wait).await.is_ok()
    }

    fn is_wanted(&self) -> bool {
        self.wanted.get() > self.served.get()
    }

    /// Without a word: the hub learns it from the connection.
    pub fn stop(&self) {
        if let Some(Running { task, .. }) = self.running.take() {
            task.abort();
        }
        *self.view.borrow_mut() = View::default();
        self.tried.notify_waiters();
    }

    fn failed(&self, failure: Failure, next_try: Duration) {
        let mut view = self.view.borrow_mut();
        view.phase = Phase::Waiting {
            next_try: unix() + next_try.as_secs(),
        };
        view.problem = Some(failure.problem);
    }
}

/// The names that this machine goes by, and the ID its key must have been made for.
fn own_names(home: &Home, id: &str) -> io::Result<Names> {
    let machine = Machine::read_or_create(home)?;
    if machine.id != id {
        let what = format!(
            "this machine's ID is {} now, and its key was made for {id}\nRun `meridian-next hub leave`, then \
             join again.",
            machine.id
        );
        return Err(error(io::ErrorKind::InvalidData, what));
    }
    Ok(Names {
        name: machine.name,
        was: machine.was,
    })
}

impl Daemon {
    pub fn hub_files(&self) -> HubFiles {
        HubFiles::new(&self.home)
    }

    /// `None` until there has been a valid configuration.
    pub fn hub_config(&self) -> Option<HubConfig> {
        let config = self.config.borrow();
        config.current(None).map(|it| it.user_config.hub.clone())
    }

    pub fn hub_address(&self) -> Option<Result<HubAddress, String>> {
        HubAddress::of(&self.hub_config()?)
    }

    /// Connect to the hub that `[hub]` names now, or to none. Nothing happens when that is as it was.
    pub fn follow_hub(self: &Rc<Self>) {
        let link = &self.link;
        let wanted = self.hub_address();
        let running = link.running.borrow().as_ref().map(|it| it.hub.clone());
        if let (Some(Ok(wanted)), Some(running)) = (&wanted, &running)
            && wanted == running
        {
            link.look();
            return;
        }
        link.stop();
        match wanted {
            None => {}
            Some(Err(message)) => {
                link.view.borrow_mut().problem = Some(HubProblem {
                    code: "config_unusable".to_owned(),
                    message,
                    next_step: format!(
                        "Correct [hub] in {}, or run `meridian-next hub leave` and join again.",
                        self.home.root.join("config.toml").display()
                    ),
                });
            }
            Some(Ok(hub)) => {
                link.view.borrow_mut().phase = Phase::Dialing;
                let task = spawn_local(self.clone().keep_connected(hub.clone()));
                let task = task.abort_handle();
                link.running.replace(Some(Running { hub, task }));
            }
        }
    }

    /// Whether it takes new work. One whose file can't be read takes none.
    pub fn admission(&self) -> (Admission, Option<u64>) {
        let drain = match self.hub_files().drain() {
            Ok(None) => return (Admission::Accepting, None),
            Ok(Some(drain)) => drain.retire_at,
            Err(_) => None,
        };
        let admission = match self.running() {
            0 => Admission::Drained,
            _ => Admission::Draining,
        };
        (admission, drain)
    }

    /// Spawns and chats that aren't over.
    pub fn running(&self) -> usize {
        let threads = self.threads.borrow();
        let open = threads.values().filter(|it| it.borrow().state.is_open());
        open.count()
    }

    fn own_status(&self) -> Option<Status> {
        let (admission, retire_at) = self.admission();
        Some(own_status(&self.hub_config()?, admission, retire_at))
    }

    /// Until it is stopped.
    async fn keep_connected(self: Rc<Self>, hub: HubAddress) {
        let link = &self.link;
        let mut retry = Retry::new(Now::get());
        loop {
            if link.is_wanted() {
                retry.again(Now::get());
            }
            let limit = match retry.step(Now::get(), Instant::now()) {
                Step::Dial => None,
                Step::Sleep(limit) => Some(limit),
                Step::Ping | Step::Drop => continue,
            };
            if let Some(limit) = limit {
                let _ = timeout(limit, link.wake.notified()).await;
                continue;
            }
            let wanted = link.wanted.get();
            link.view.borrow_mut().phase = Phase::Dialing;
            let failure = match self.dial(&hub).await {
                Err(failure) => Some(failure),
                Ok((welcomed, said)) => {
                    let Welcomed { socket, named } = welcomed;
                    retry.connected(Now::get());
                    {
                        let mut view = link.view.borrow_mut();
                        view.phase = Phase::Connected { since: unix() };
                        view.problem = None;
                        view.named = Some(named);
                    }
                    link.served.set(wanted);
                    link.tried.notify_waiters();
                    let ended = self.stay(&mut retry, socket, said).await;
                    ended.map(|ended| Failure::of(&hub, &ended))
                }
            };
            if let Some(failure) = failure {
                let now = Now::get();
                retry.failed(now, failure.lasting, random());
                link.failed(failure, retry.left(now));
            }
            link.served.set(wanted);
            link.tried.notify_waiters();
        }
    }

    /// Reach the hub and come in. The files are read each time, since they may have been repaired.
    async fn dial(&self, hub: &HubAddress) -> Result<(Welcomed, Status), Failure> {
        let device = self
            .hub_files()
            .device()
            .map_err(|error| Failure::own(&error))?;
        let device = device.ok_or_else(|| Failure {
            problem: HubProblem {
                code: "no_key".to_owned(),
                message: "[hub] names a hub, but this machine has no key for it".to_owned(),
                next_step:
                    "Join it with a token, or run `meridian-next hub leave` to forget the hub."
                        .to_owned(),
            },
            lasting: false,
        })?;
        let id = device.identity.machine_id;
        let names = own_names(&self.home, &id).map_err(|error| Failure::own(&error))?;
        let ended = |ended: Ended| Failure::of(hub, &ended);
        let greeted = dial::greet(&hub.address, hub.ca_cert.as_deref(), hub.hub_id);
        let greeted = greeted.await.map_err(ended)?;
        let status = self.own_status().unwrap_or_default();
        let instance = self.link.instance_id.clone();
        let welcomed = greeted.hello(device.key, id, instance, names, status.clone());
        let welcomed = welcomed.await.map_err(ended)?;
        let Named {
            name,
            name_conflict,
        } = &welcomed.named;
        if ![Some(name), name_conflict.as_ref()]
            .into_iter()
            .flatten()
            .all(|it| is_machine_name(it))
        {
            return Err(ended(Ended::BadFrame));
        }
        Ok((welcomed, status))
    }

    /// Have the hub forget this machine's key. Any connection there was is superseded by the one this takes.
    pub async fn tell_leaving(&self, hub: &HubAddress) -> Result<(), HubProblem> {
        let told = async {
            let (welcomed, _) = self.dial(hub).await?;
            let left = welcomed.leave().await;
            left.map_err(|ended| Failure::of(hub, &ended))
        };
        told.await.map_err(|failure| failure.problem)
    }

    /// While the connection lasts. `None` when it was given up here, for another one at once.
    async fn stay(&self, retry: &mut Retry, socket: Socket, mut said: Status) -> Option<Ended> {
        let link = &self.link;
        let Socket {
            mut sender,
            mut receiver,
        } = socket;
        let outbox = Outbox::default();
        let work = sender.work(&outbox, || None);
        tokio::pin!(work);
        // The machines named since the connection began, until all have been.
        let mut named = Some(BTreeSet::new());
        let mut look = true;
        loop {
            if link.is_wanted() {
                retry.again(Now::get());
                return None;
            }
            if std::mem::take(&mut look)
                && let Some(status) = self.own_status().filter(|it| *it != said)
            {
                outbox.say(&MachineFrame::Status(status.clone()));
                said = status;
            }
            let limit = match retry.step(Now::get(), receiver.heard()) {
                Step::Ping => {
                    outbox.ping();
                    continue;
                }
                Step::Drop | Step::Dial => return None,
                Step::Sleep(limit) => limit,
            };
            tokio::select! {
                frame = receiver.receive() => {
                    let taken = match frame {
                        Ok(frame) => self.take_frame(frame, &mut named).await,
                        Err(ended) => Err(ended),
                    };
                    if let Err(ended) = taken {
                        return Some(ended);
                    }
                }
                ended = &mut work => {
                    return Some(ended.map_or_else(|it| it, |refusal| Ended::Closed(refusal.closed())));
                }
                () = link.wake.notified() => look = true,
                () = sleep(limit) => look = true,
            }
        }
    }

    async fn take_frame(
        &self,
        frame: HubFrame,
        named: &mut Option<BTreeSet<String>>,
    ) -> Result<(), Ended> {
        let (id, known) = match frame {
            HubFrame::Peer(peer) => {
                let peer = *peer;
                if !is_machine_id(&peer.identity.machine_id)
                    || !peer.names.is_valid()
                    || !peer.status.is_valid()
                {
                    return Err(Ended::BadFrame);
                }
                let identity = peer.identity;
                let id = identity.machine_id.clone();
                let kind = identity.kind;
                let check = move || identity.is_valid().then(|| identity.fingerprint());
                let fingerprint = spawn_blocking(check).await.map_err(io::Error::other)?;
                let capabilities = peer.status.capabilities;
                let known = fingerprint.map_or(Known::Forged, |fingerprint| {
                    Known::Machine(Box::new(KnownMachine {
                        name: peer.names.name,
                        kind,
                        fingerprint,
                        online: peer.online,
                        last_seen: peer.last_seen,
                        admission: peer.status.admission,
                        retire_at: peer.status.retire_at,
                        os: capabilities.os,
                        arch: capabilities.arch,
                        tags: capabilities.tags,
                    }))
                });
                (id, known)
            }
            HubFrame::Tombstone(it) if is_machine_id(&it.machine_id) => {
                let (at, left) = (it.at, it.left);
                (it.machine_id, Known::Gone { at, left })
            }
            HubFrame::PeersEnd => {
                if let Some(named) = named.take() {
                    let mut view = self.link.view.borrow_mut();
                    view.known.retain(|id, _| named.contains(id));
                }
                return Ok(());
            }
            HubFrame::Unknown => return Ok(()),
            _ => return Err(Ended::BadFrame),
        };
        if let Some(named) = named {
            named.insert(id.clone());
        }
        let mut view = self.link.view.borrow_mut();
        if view.known.len() >= MOST_MACHINES && !view.known.contains_key(&id) {
            let what = format!("it names more than {MOST_MACHINES} machines");
            return Err(error(io::ErrorKind::InvalidData, what).into());
        }
        view.known.insert(id, known);
        Ok(())
    }
}
