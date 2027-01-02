//! The daemon's one connection to the hub that `[hub]` names: made, kept and made again, and what the hub says of
//! the other machines. Without `hub.url` there is no task for it. Nothing here is waited for by anything
//! local, and nothing the hub says counts as true.
//!
//! **`Daemon::follow_hub` starts and ends the link from the last valid configuration**, whenever `[hub]` in that has
//! changed (`subscribe_hub`).
//!
//! **The connection counts as there once the hub has named every machine** (`peers_end`), and what the hub said
//! before is replaced as a whole at that moment (`Daemon::take_frame`). Whoever acts on "all machines" would else act
//! on some.
//!
//! **A connection that ends without a word is tried again soon; a refusal is not** (`Ended::is_lasting`). Taking the
//! first for the second keeps a machine away for five minutes whenever the hub restarts. A clone's refusal is tried
//! again like that too: once its copy is gone nobody has to tell it.
//!
//! **A new daemon has a new instance ID, and one that comes back after another drove it out is a clone.** Never keep
//! an instance ID on disk: every copy of the machine would have the same.
//!
//! **A machine keeps what it hears of one that left or was revoked only if it trusts that one**
//! (`Daemon::take_frame`). Those entries grow for ever, and it ends a connection on which a hub names more machines
//! than it will hold.

use super::Daemon;
use super::hub_files::HubFiles;
use super::hub_problems::{explain, key_unreadable, problem, told};
use super::peers::{Known, KnownMachine};
use crate::config::schema::HubConfig;
use crate::hub::dial::{self, Welcomed};
use crate::hub::frame::{
    Admission, Capabilities, HubFrame, MachineFrame, Named, Names, Status, from_now, until,
};
use crate::hub::keys::{Device, HubId};
use crate::hub::retry::{Now, Retry, Step};
use crate::hub::socket::{Address, Ended, Outbox, Socket};
use crate::hub::stream::{Circuits, Line};
use crate::machine::{Machine, is_machine_id, is_machine_name};
use crate::transport::{Home, error, random_id};
use crate::wire::{HubConnection, HubProblem, unix};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, MutexGuard, Notify};
use tokio::task::{AbortHandle, spawn_blocking, spawn_local};
use tokio::time::{sleep, timeout};

/// A person has a few. Each takes some memory here, and a hub could name any number.
const MOST_MACHINES: usize = 2000;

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
            let is_said = own_status(config, Admission::Accepting).is_valid();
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

/// What is told of this machine, and when it goes away.
type Said = (Status, Option<u64>);

/// As it is sent now.
fn told_now((status, retire_at): &Said) -> Status {
    Status {
        retires_in: retire_at.map(|at| until(at, unix())),
        ..status.clone()
    }
}

fn own_status(config: &HubConfig, admission: Admission) -> Status {
    Status {
        admission,
        retires_in: None,
        capabilities: Capabilities {
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            tags: config.tags.clone(),
        },
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Off,
    /// `[hub]` names one, but what it says can't be used.
    Unusable,
    /// Until the hub has named every machine.
    Dialing,
    Waiting {
        next_try: u64,
    },
    Connected {
        since: u64,
    },
}

impl Phase {
    pub fn connection(self) -> HubConnection {
        match self {
            Self::Off => HubConnection::NotJoined,
            Self::Unusable => HubConnection::Unusable,
            Self::Dialing => HubConnection::Connecting,
            Self::Waiting { .. } => HubConnection::Waiting,
            Self::Connected { .. } => HubConnection::Connected,
        }
    }
}

#[derive(Default)]
pub struct View {
    pub phase: Phase,
    /// Why there is no connection. It stays while the next one is tried.
    pub problem: Option<HubProblem>,
    /// What the hub calls this machine.
    pub named: Option<Named>,
    /// By ID, as of the last connection on which the hub named them all.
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
    /// Of the last connection, which may be over: then they lead nowhere. With what this machine is there.
    online: RefCell<Option<(Circuits, Rc<Device>)>>,
    /// For the task: something it goes by has changed.
    wake: Notify,
    /// For whoever waits for another machine: one has come or gone, this one has, or whom it trusts has changed.
    pub news: Notify,
    /// For whoever waits for the task: a dial has gone one way or the other.
    tried: Notify,
    /// Counts the times that someone wanted a new connection, and which of those the last dial was for: it was
    /// begun after them.
    wanted: Cell<u64>,
    served: Cell<u64>,
    /// Held through [`Changing`].
    changing: Mutex<()>,
}

/// While it is there, this machine joins or leaves, and nothing starts the link. Afterwards the link follows the
/// configuration again, however that went.
pub struct Changing<'a> {
    daemon: &'a Rc<Daemon>,
    turn: Option<MutexGuard<'a, ()>>,
}

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        self.turn = None;
        self.daemon.follow_hub();
    }
}

/// Why no connection came about, or it ended.
struct Failure {
    problem: HubProblem,
    lasting: bool,
}

impl Failure {
    fn of(hub: &HubAddress, machine_id: &str, ended: &Ended) -> Self {
        Self {
            problem: explain(&hub.url, machine_id, ended),
            lasting: ended.is_lasting(),
        }
    }

    /// With a file of this machine's own, which its owner may repair at any time.
    fn own(problem: HubProblem) -> Self {
        Self {
            problem,
            lasting: false,
        }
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
            online: RefCell::default(),
            wake: Notify::new(),
            news: Notify::new(),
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

    /// Whether it can be reached, as far as the hub says.
    pub fn is_there(&self, machine_id: &str) -> bool {
        self.connection_of(machine_id).is_some()
    }

    /// The same, and which of its connections that is.
    pub fn connection_of(&self, machine_id: &str) -> Option<u64> {
        let view = self.view();
        match (view.phase, view.known.get(machine_id)?) {
            (Phase::Connected { .. }, Known::Machine(it)) => it.connection,
            _ => None,
        }
    }

    pub fn note_reached(&self, machine_id: &str, was_reached: bool) {
        if let Some(Known::Machine(it)) = self.view.borrow_mut().known.get_mut(machine_id) {
            it.was_reached = was_reached;
        }
    }

    /// To reach other machines with.
    pub fn online(&self) -> Option<(Circuits, Rc<Device>)> {
        self.online.borrow().clone()
    }

    /// This machine isn't trusted any more, or not with that key. Whatever goes on with it ends now.
    pub fn cut(&self, machine_id: &str) {
        if let Some((circuits, _)) = &*self.online.borrow() {
            circuits.cut(machine_id);
        }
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
        self.settled(limit, || self.served.get() >= number).await
    }

    /// The same, but only if there is no connection, and none is being made.
    pub async fn connect(&self, limit: Duration) -> bool {
        let phase = self.view().phase;
        match phase {
            Phase::Waiting { .. } => self.dial_now(limit).await,
            _ => self.settled(limit, || true).await,
        }
    }

    /// Returns once no dial is under way, and this holds too.
    pub async fn settled(&self, limit: Duration, holds: impl Fn() -> bool) -> bool {
        let wait = async {
            loop {
                let tried = self.tried.notified();
                let is_dialing = self.view().phase == Phase::Dialing;
                if self.running.borrow().is_none() || (holds() && !is_dialing) {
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
        *self.online.borrow_mut() = None;
        self.tried.notify_waiters();
        self.news.notify_waiters();
    }

    fn failed(&self, failure: Failure, next_try: Duration) {
        let mut view = self.view.borrow_mut();
        view.phase = Phase::Waiting {
            next_try: unix() + next_try.as_secs_f64().ceil() as u64,
        };
        view.problem = Some(failure.problem);
        self.news.notify_waiters();
    }
}

/// The names that this machine goes by, and the ID its key must have been made for.
fn own_names(home: &Home, id: &str) -> io::Result<Names> {
    let machine = Machine::read_or_create(home)?;
    if machine.id != id {
        let what = format!(
            "this machine's ID is {} now, and its key was made for {id}\nJoin again with a new token, as the machine \
             that it is now. If `machine.json` was lost by mistake, put it back instead.",
            machine.id
        );
        return Err(error(io::ErrorKind::InvalidData, what));
    }
    Ok(Names::new(machine.name, machine.was))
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

    /// For joining and leaving, one at a time.
    pub async fn change_hub(self: &Rc<Self>) -> Changing<'_> {
        Changing {
            daemon: self,
            turn: Some(self.link.changing.lock().await),
        }
    }

    /// Connect to the hub that `[hub]` names now, or to none. Nothing happens when that is as it was, nor while this
    /// machine joins or leaves: the link must not come back with the key that is being given up.
    pub fn follow_hub(self: &Rc<Self>) {
        let link = &self.link;
        if link.changing.try_lock().is_err() {
            return;
        }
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
                let next_step = format!(
                    "Correct [hub] in {}, or run `meridian-next hub leave` and join again.",
                    self.home.root.join("config.toml").display()
                );
                let mut view = link.view.borrow_mut();
                view.phase = Phase::Unusable;
                view.problem = Some(problem("config_unusable", message, next_step));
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
        let admission = match self.running() == 0 && !self.owes_reports() {
            true => Admission::Drained,
            false => Admission::Draining,
        };
        (admission, drain)
    }

    /// Spawns and chats that aren't over.
    pub fn running(&self) -> usize {
        let threads = self.threads.borrow();
        let alive = threads.values().filter(|it| it.borrow().state.is_alive());
        alive.count()
    }

    /// Whether a machine that is trusted still waits for how something went. One that isn't can't be told.
    fn owes_reports(&self) -> bool {
        let threads = self.threads.borrow();
        threads.values().any(|it| {
            let thread = it.borrow();
            let mut owed = thread.state.owed_reports();
            owed.any(|it| self.trusts(it).is_some())
        })
    }

    fn own_status(&self) -> Option<Said> {
        let (admission, retire_at) = self.admission();
        Some((own_status(&self.hub_config()?, admission), retire_at))
    }

    /// For what is said to its owner. Empty before it has an identity.
    pub fn own_id(&self) -> String {
        let machine = Machine::read(&self.home).ok().flatten();
        machine.map_or(String::new(), |it| it.id)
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
            link.served.set(link.wanted.get());
            link.view.borrow_mut().phase = Phase::Dialing;
            let failure = match self.dial(&hub).await {
                Err(failure) => Some(failure),
                Ok((welcomed, device, said)) => {
                    retry.connected(Now::get());
                    let ended = self.stay(&mut retry, welcomed, device, said).await;
                    ended.map(|ended| Failure::of(&hub, &self.own_id(), &ended))
                }
            };
            if let Some(failure) = failure {
                let now = Now::get();
                retry.failed(now, failure.lasting, random());
                link.failed(failure, retry.left(now));
                link.tried.notify_waiters();
            }
        }
    }

    /// Reach the hub and come in. The files are read each time, since they may have been repaired.
    async fn dial(&self, hub: &HubAddress) -> Result<(Welcomed, Device, Said), Failure> {
        let device = self.device().map_err(Failure::own)?;
        let id = device.identity.machine_id.clone();
        let names = own_names(&self.home, &id);
        let names = names.map_err(|error| Failure::own(told("not_ready", &error)))?;
        let own_id = id.clone();
        let ended = |ended: Ended| Failure::of(hub, &own_id, &ended);
        let greeted = dial::greet(&hub.address, hub.ca_cert.as_deref(), hub.hub_id);
        let greeted = greeted.await.map_err(ended)?;
        let said = self.own_status().unwrap_or_default();
        let instance = self.link.instance_id.clone();
        let welcomed = greeted.hello(device.key.clone(), id, instance, names, told_now(&said));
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
        Ok((welcomed, device, said))
    }

    fn device(&self) -> Result<Device, HubProblem> {
        let device = self.hub_files().device();
        device
            .map_err(|error| key_unreadable(&error))?
            .ok_or_else(|| {
                problem(
                    "no_key",
                    "[hub] names a hub, but this machine has no key for it".to_owned(),
                    "Join it with a token, or run `meridian-next hub leave` to forget the hub.",
                )
            })
    }

    pub async fn tell_leaving(&self, hub: &HubAddress) -> Result<(), HubProblem> {
        let Device { key, identity } = self.device()?;
        let id = identity.machine_id;
        let told = async {
            let greeted = dial::greet(&hub.address, hub.ca_cert.as_deref(), hub.hub_id).await?;
            greeted.leave(key, id.clone()).await
        };
        told.await.map_err(|ended| explain(&hub.url, &id, &ended))
    }

    /// While the connection lasts. `None` when it was given up here, for another one at once.
    async fn stay(
        self: &Rc<Self>,
        retry: &mut Retry,
        welcomed: Welcomed,
        device: Device,
        mut said: Said,
    ) -> Option<Ended> {
        let link = &self.link;
        let Welcomed { socket, named } = welcomed;
        let Socket {
            mut sender,
            mut receiver,
        } = socket;
        let outbox = Rc::new(Outbox::default());
        let line = Line::new(outbox.clone());
        let device = Rc::new(device);
        spawn_local(self.clone().take_circuits(line.circuits(), device.clone()));
        *link.online.borrow_mut() = Some((line.circuits(), device));
        let work = sender.work(&outbox, || line.next());
        tokio::pin!(work);
        // What the hub says at first, until that is all of it.
        let mut first = Some((named, BTreeMap::new()));
        let mut look = true;
        loop {
            if link.is_wanted() {
                retry.again(Now::get());
                return None;
            }
            if std::mem::take(&mut look)
                && let Some(new) = self.own_status().filter(|it| *it != said)
            {
                outbox.say(&MachineFrame::Status(told_now(&new)));
                said = new;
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
                received = receiver.receive_any() => {
                    let taken = match received.and_then(|it| line.take(it)) {
                        Ok(Some(frame)) => self.take_frame(frame, &mut first).await,
                        other => other.map(drop),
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
        first: &mut Option<(Named, BTreeMap<String, Known>)>,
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
                        connection: peer.online.then_some(peer.connection.unwrap_or_default()),
                        was_reached: false,
                        last_seen: peer.seen_ago.map(|it| unix().saturating_sub(it)),
                        admission: peer.status.admission,
                        retire_at: peer.status.retires_in.map(|it| from_now(it, unix())),
                        os: capabilities.os,
                        arch: capabilities.arch,
                        tags: capabilities.tags,
                    }))
                });
                (id, known)
            }
            HubFrame::Tombstone(it) if is_machine_id(&it.machine_id) => {
                // Only of a trusted one does anybody here want to know. A hub names each that ever left, however many.
                let trusted = self.hub_files().trusted().unwrap_or_default();
                if !trusted.iter().any(|peer| peer.machine_id == it.machine_id) {
                    match first {
                        Some((_, known)) => known.remove(&it.machine_id),
                        None => self.link.view.borrow_mut().known.remove(&it.machine_id),
                    };
                    return Ok(());
                }
                let (at, left) = (unix().saturating_sub(it.ago), it.left);
                (it.machine_id, Known::Gone { at, left })
            }
            HubFrame::PeersEnd => {
                if let Some((named, known)) = first.take() {
                    *self.link.view.borrow_mut() = View {
                        phase: Phase::Connected { since: unix() },
                        problem: None,
                        named: Some(named),
                        known,
                    };
                    self.link.tried.notify_waiters();
                    self.link.news.notify_waiters();
                }
                return Ok(());
            }
            HubFrame::Unknown => return Ok(()),
            _ => return Err(Ended::BadFrame),
        };
        let mut view = self.link.view.borrow_mut();
        let all = match first {
            Some((_, known)) => known,
            None => &mut view.known,
        };
        if all.len() >= MOST_MACHINES && !all.contains_key(&id) {
            let what = format!("it names more than {MOST_MACHINES} machines");
            return Err(error(io::ErrorKind::InvalidData, what).into());
        }
        all.insert(id, known);
        self.link.news.notify_waiters();
        Ok(())
    }
}
