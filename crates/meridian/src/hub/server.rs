//! `meridian-next hub serve`: lets machines in, tells them of each other and connects them. All of it runs on one thread;
//! signing, checking signatures and writing files go to a few others.
//!
//! **A machine is told that it is enrolled only once its file is written**, and the writing goes on when its
//! connection ends meanwhile. Asked again, the hub gives the same answer.
//!
//! **What a machine says of itself reaches the others once a second at most, and gets no more of a connection than
//! its circuits** (`PACE` and `share` in `hub/server.rs`). Otherwise one machine uses up the connections of all.
//!
//! **Why to close a connection counts in the middle of a frame too** (`Sender::work`), and one frame may take a
//! minute. Whoever has stopped reading would otherwise stay after it was revoked.

use super::admin::{AdminRequest, AdminResponse, DataDir, LOCK};
use super::circuit::Relay;
use super::frame::{
    self, HubFrame, LEASE, MachineFrame, Named, Names, PROTOCOL_VERSION, Refusal, is_instance_id,
};
use super::keys::{HubId, Identity, Nonce, Proof, Session, Signature, SigningKey, Token, TokenId};
use super::log::Log;
use super::presence::{Conn, File, Machines, TokenRecord};
use super::registry::{self, Registry};
use super::retry::Now;
use super::socket::{self, Data, Ended, Outbox, Received, Socket};
use crate::ShimLock;
use crate::platform::{self, Listener, ServerStream};
use crate::transport::{Connection, error};
use crate::wire::{BUILD, now_ms, unix, utc};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, Notify, Semaphore};
use tokio::task::{AbortHandle, LocalSet, spawn_blocking, spawn_local};
use tokio::time::{interval, sleep, timeout};
use tokio_rustls::TlsAcceptor;

/// Connections that haven't proved who they are. One more ends the oldest, so that whoever opens many can't keep
/// a machine out, unless it opens this many in the moment a machine needs. Each holds some 150 KiB at most.
const MOST_STRANGERS: usize = 256;
/// For each half of the beginning: TLS and WebSocket, then the frames.
const GREETING_LIMIT: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_secs(1);
/// The others hear of a machine this often at most, and what it says of itself is written as often. Each thing it says
/// goes to every one of them, so it could else use up all their connections with its own.
const PACE: Duration = Duration::from_secs(1);
/// How often to look whether the certificate was renewed.
const CERTIFICATE_LOOK: Duration = Duration::from_secs(60);
/// Out of [`BLOCKING_THREADS`], so that strangers who have the hub sign things never hold up its files.
const SIGNING_THREADS: usize = 2;
const BLOCKING_THREADS: usize = 4;

pub struct Options {
    pub listen: SocketAddr,
    pub data_dir: PathBuf,
    /// The certificate and its key.
    pub tls: Option<(PathBuf, PathBuf)>,
}

/// What a hub says once machines can come.
pub struct Ready {
    pub listen: SocketAddr,
    pub hub_id: HubId,
}

/// A line of the hub's log, which goes on when nobody reads it any more.
fn say(line: &str) {
    let _ = writeln!(io::stderr(), "{} {line}", utc(now_ms()));
}

struct Hub {
    key: Arc<SigningKey>,
    hub_id: HubId,
    registry: Arc<Registry>,
    tls: RefCell<Option<TlsAcceptor>>,
    machines: RefCell<Machines>,
    log: RefCell<Log>,
    members: RefCell<HashMap<Conn, Rc<Member>>>,
    /// Machines that the others are to hear of again, and when they last did.
    changed: RefCell<BTreeSet<String>>,
    told: RefCell<HashMap<String, Instant>>,
    relay: RefCell<Relay>,
    /// The oldest first.
    strangers: RefCell<VecDeque<(Conn, AbortHandle)>>,
    last_conn: Cell<Conn>,
    unsaved: RefCell<BTreeSet<File>>,
    to_save: Notify,
    /// Held while a file is written, by the thread that writes it.
    disk: Arc<Mutex<()>>,
    signing: Semaphore,
}

/// A machine's connection.
struct Member {
    machine_id: String,
    outbox: Outbox,
    /// Machines it must hear of. What is said is made only when it can be sent, so a slow one costs nothing.
    news: RefCell<BTreeSet<String>>,
    /// It has heard of every machine there was when it came.
    knows_all: Cell<bool>,
    /// How many bytes more of news went to it than of circuits since then, while there were any.
    ahead: Cell<usize>,
}

/// News and circuits get half of a busy connection each. By their bytes: a frame of news can be as long as eight turns
/// of a circuit, and there is always another when a machine keeps changing.
fn share(
    ahead: &Cell<usize>,
    news: impl FnOnce() -> Option<Data>,
    mut circuits: impl FnMut() -> Option<Data>,
) -> Option<Data> {
    if ahead.get() > 0
        && let Some(data) = circuits()
    {
        ahead.set(ahead.get().saturating_sub(data.length()));
        return Some(data);
    }
    if let Some(data) = news() {
        ahead.set(data.length());
        return Some(data);
    }
    circuits()
}

/// Runs until it is killed, which it survives at any point.
pub fn run(options: Options, ready: impl FnOnce(&Ready)) -> io::Result<()> {
    let Options {
        listen,
        data_dir,
        tls,
    } = options;
    if tls.is_none() && !listen.ip().is_loopback() {
        let problem = format!(
            "other machines can reach {listen}, so it needs --tls-cert and --tls-key; or listen on 127.0.0.1, \
             behind a proxy that has TLS"
        );
        return Err(error(io::ErrorKind::InvalidInput, problem));
    }
    let data = DataDir::create(&data_dir)?;
    let Some(_lock) = ShimLock::try_acquire(&data.root.join(LOCK))? else {
        let problem = format!("a hub already runs with {}", data.root.display());
        return Err(error(io::ErrorKind::AlreadyExists, problem));
    };
    if let Err(error) = platform::raise_file_limit() {
        say(&format!("can't raise the limit on open files: {error}"));
    }
    let acceptor = tls
        .as_ref()
        .map(|(certificate, key)| socket::acceptor(certificate, key))
        .transpose()?;
    let registry = Registry::open(&data.root)?;
    let machines = registry.machines()?;
    let key = registry.key(!machines.is_empty())?;
    let machines = Machines::new(machines, registry.tokens()?);
    let hub = Rc::new(Hub {
        hub_id: key.hub_id(),
        key: Arc::new(key),
        registry: Arc::new(registry),
        tls: RefCell::new(acceptor),
        machines: RefCell::new(machines),
        log: RefCell::default(),
        members: RefCell::default(),
        changed: RefCell::default(),
        told: RefCell::default(),
        relay: RefCell::default(),
        strangers: RefCell::default(),
        last_conn: Cell::new(0),
        unsaved: RefCell::default(),
        to_save: Notify::new(),
        disk: Arc::default(),
        signing: Semaphore::new(SIGNING_THREADS),
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(BLOCKING_THREADS)
        .build()?;
    LocalSet::new().block_on(&runtime, async {
        let admin = Listener::bind(&data.root, &data.id)?;
        let listener = TcpListener::bind(listen).await?;
        ready(&Ready {
            listen: listener.local_addr()?,
            hub_id: hub.hub_id,
        });
        spawn_local(hub.clone().save_all());
        if let Some((certificate, key)) = tls {
            spawn_local(hub.clone().renew(certificate, key));
        }
        hub.serve(listener, admin).await
    })
}

impl Hub {
    async fn serve(self: Rc<Self>, listener: TcpListener, mut admin: Listener) -> io::Result<()> {
        let mut tick = interval(TICK);
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((tcp, _)) => self.take(tcp),
                    // Out of open files, or the other side was gone at once.
                    Err(error) => {
                        self.log.borrow_mut().stranger(&format!("{:?}", error.kind()));
                        sleep(Duration::from_millis(100)).await;
                    }
                },
                asked = admin.accept() => {
                    let hub = self.clone();
                    let stream = asked?;
                    spawn_local(async move { hub.answer(Connection::new(stream)).await });
                }
                _ = tick.tick() => {
                    self.machines.borrow_mut().tick(Instant::now(), unix());
                    self.settle();
                    let count = self.log.borrow_mut().count(Instant::now());
                    count.iter().for_each(|it| say(it));
                }
            }
        }
    }

    fn take(self: &Rc<Self>, tcp: TcpStream) {
        let conn = self.last_conn.get() + 1;
        self.last_conn.set(conn);
        let mut strangers = self.strangers.borrow_mut();
        if strangers.len() >= MOST_STRANGERS
            && let Some((_, oldest)) = strangers.pop_front()
        {
            oldest.abort();
        }
        let hub = self.clone();
        let task = spawn_local(async move {
            hub.meet(conn, tcp).await;
            hub.is_no_stranger(conn);
        });
        strangers.push_back((conn, task.abort_handle()));
    }

    fn is_no_stranger(&self, conn: Conn) {
        self.strangers.borrow_mut().retain(|(it, _)| *it != conn);
    }

    /// One connection, from its beginning to its end.
    async fn meet(self: &Rc<Self>, conn: Conn, tcp: TcpStream) {
        let tls = self.tls.borrow().clone();
        let Ok(Ok(mut socket)) = timeout(GREETING_LIMIT, socket::accept(tcp, tls)).await else {
            return;
        };
        let greeted = timeout(GREETING_LIMIT, self.greet(conn, &mut socket)).await;
        let refusal = match greeted {
            Ok(Ok(Some(member))) => match self.stay(conn, &member, &mut socket).await {
                Ok(refusal) => refusal,
                Err(_) => return,
            },
            // Enrolled, or has left, which was all.
            Ok(Ok(None)) => {
                let _ = timeout(GREETING_LIMIT, socket.receiver.receive::<MachineFrame>()).await;
                return;
            }
            Ok(Err(Over::Known(refusal))) => refusal,
            Ok(Err(Over::Refused(refusal))) => self.stranger(refusal),
            Ok(Err(Over::Ended(Ended::BadFrame))) => self.stranger(Refusal::BadFrame),
            Ok(Err(Over::Ended(_))) => return,
            Err(_) => self.stranger(Refusal::TooSlow),
        };
        socket.close(refusal.closed()).await;
    }

    fn stranger(&self, refusal: Refusal) -> Refusal {
        let closed = refusal.closed();
        self.log.borrow_mut().stranger(closed.parts().0);
        refusal
    }

    /// Someone who has proved who they are.
    fn refuse(&self, whose: &File, who: &str, refusal: Refusal) -> Over {
        let line = self.log.borrow_mut().refused(whose, who, refusal);
        line.iter().for_each(|it| say(it));
        Over::Known(refusal)
    }

    /// A machine's name and ID.
    fn who(&self, id: &str) -> String {
        let machines = self.machines.borrow();
        let name = machines.record(id).map_or("", |it| it.name.as_str());
        format!("{name} ({id})")
    }

    async fn greet(
        self: &Rc<Self>,
        conn: Conn,
        socket: &mut Socket,
    ) -> Result<Option<Rc<Member>>, Over> {
        let MachineFrame::Open {
            protocol_version,
            nonce,
            ..
        } = socket.receiver.receive().await?
        else {
            return Err(Refusal::BadFrame.into());
        };
        if protocol_version != PROTOCOL_VERSION {
            return Err(Refusal::VersionMismatch.into());
        }
        let session = Session {
            hub_id: self.hub_id,
            machine_nonce: nonce,
            hub_nonce: Nonce::random(),
            protocol_version,
        };
        let (key, signed) = (self.key.clone(), session.clone());
        let sig = self.aside(move || signed.sign_challenge(&key)).await?;
        let challenge = HubFrame::Challenge {
            protocol_version,
            build: BUILD.to_owned(),
            hub_key: self.key.verify_key().clone(),
            nonce: session.hub_nonce.clone(),
            sig,
        };
        socket.sender.send(&challenge).await?;
        match socket.receiver.receive().await? {
            MachineFrame::Enroll {
                token_id,
                proof,
                identity,
                names,
                sig,
            } => {
                let shown = (token_id, proof, sig);
                let named = self.enroll(session, shown, identity, names).await?;
                socket.sender.send(&HubFrame::Enrolled(named)).await?;
                Ok(None)
            }
            MachineFrame::Hello {
                machine_id,
                instance_id,
                names,
                status,
                sig,
            } => {
                if !names.is_valid() || !status.is_valid() || !is_instance_id(&instance_id) {
                    return Err(Refusal::BadFrame.into());
                }
                let known = self.machines.borrow().record(&machine_id).cloned();
                let known = known.ok_or(Refusal::UnknownMachine)?.identity;
                let (identity, instance) = (known.clone(), instance_id.clone());
                let is_it = self.aside(move || session.is_hello(&identity, &instance, &sig));
                if !is_it.await? {
                    return Err(Refusal::UnknownMachine.into());
                }
                let now = Now::get();
                let mut machines = self.machines.borrow_mut();
                let named = machines.hello(now, conn, &known, &instance_id, names, status);
                let others = machines.others(&machine_id);
                drop(machines);
                let (id, whose) = (machine_id.clone(), File::Machine(machine_id.clone()));
                if named.is_ok() {
                    self.log.borrow_mut().forget(&whose);
                }
                let member = named.map(|named| self.add_member(conn, machine_id, named, others));
                self.settle();
                let member = member.map_err(|it| self.refuse(&whose, &self.who(&id), it))?;
                Ok(Some(member))
            }
            MachineFrame::Leave { machine_id, sig } => {
                self.let_go(session, &machine_id, sig).await?;
                socket.sender.send(&HubFrame::Left).await?;
                Ok(None)
            }
            _ => Err(Refusal::BadFrame.into()),
        }
    }

    /// From here on nobody ends it for being one too many.
    fn add_member(
        &self,
        conn: Conn,
        machine_id: String,
        named: Named,
        others: BTreeSet<String>,
    ) -> Rc<Member> {
        self.is_no_stranger(conn);
        let member = Rc::new(Member {
            machine_id,
            outbox: Outbox::default(),
            news: RefCell::new(others),
            knows_all: Cell::new(false),
            ahead: Cell::new(0),
        });
        member.outbox.say(&HubFrame::Welcome(named));
        self.relay.borrow_mut().join(conn, &member.machine_id);
        self.members.borrow_mut().insert(conn, member.clone());
        member
    }

    /// Until the hub has a reason to end it, or it is gone.
    async fn stay(
        &self,
        conn: Conn,
        member: &Member,
        socket: &mut Socket,
    ) -> Result<Refusal, Ended> {
        let Socket { sender, receiver } = socket;
        let silence = receiver.silence(LEASE);
        let listen = async {
            loop {
                let frame = match receiver.receive_any().await {
                    Ok(Received::Frame(frame)) => Ok(frame),
                    Ok(Received::Data(message)) => match self.relay_data(conn, &message) {
                        Ok(()) => continue,
                        Err(refusal) => return Ok(refusal),
                    },
                    Err(ended) => Err(ended),
                };
                match frame {
                    Ok(MachineFrame::Status(status)) if status.is_valid() => {
                        let mut machines = self.machines.borrow_mut();
                        machines.status(&member.machine_id, conn, unix(), status);
                        drop(machines);
                        self.settle();
                    }
                    Ok(MachineFrame::Unknown) => {}
                    Ok(frame) => {
                        if let Err(refusal) = self.relay_frame(conn, frame) {
                            return Ok(refusal);
                        }
                    }
                    Err(Ended::BadFrame) => return Ok(Refusal::BadFrame),
                    Err(ended) => return Err(ended),
                }
            }
        };
        let ended = tokio::select! {
            ended = listen => ended,
            ended = sender.work(&member.outbox, || self.next_for(conn, member)) => ended,
            () = silence => Ok(Refusal::TooSlow),
        };
        self.members.borrow_mut().remove(&conn);
        self.end_circuits(conn);
        let heard = socket.receiver.heard();
        let mut machines = self.machines.borrow_mut();
        machines.closed(&member.machine_id, conn, heard);
        ended
    }

    /// Returns once it is on disk.
    async fn let_go(&self, session: Session, id: &str, sig: Signature) -> Result<(), Over> {
        let known = self.machines.borrow().record(id).cloned();
        let known = known.ok_or(Refusal::UnknownMachine)?.identity;
        let identity = known.clone();
        let is_it = self.aside(move || session.is_leave(&identity, &sig));
        if !is_it.await? {
            return Err(Refusal::UnknownMachine.into());
        }
        let left = self.machines.borrow_mut().leave(unix(), &known);
        self.settle();
        let whose = File::Machine(id.to_owned());
        left.map_err(|it| self.refuse(&whose, &self.who(id), it))?;
        if let Err(error) = self.save(&whose).await {
            say(&format!(
                "can't save that {id} has left, and will try again: {error}"
            ));
            return Err(Over::Known(Refusal::Busy));
        }
        Ok(())
    }

    /// What a machine says of its circuits, and nothing else.
    fn relay_frame(&self, conn: Conn, frame: MachineFrame) -> Result<(), Refusal> {
        let mut relay = self.relay.borrow_mut();
        match frame {
            MachineFrame::CircuitOpen { circuit, to } => {
                let is_known = self.machines.borrow().is_known(&to);
                relay.open(conn, circuit, &to, is_known)?;
            }
            MachineFrame::CircuitWindow { circuit, bytes } => {
                relay.window(conn, circuit, bytes)?;
            }
            MachineFrame::CircuitClose { circuit, reason } => relay.close(conn, circuit, reason)?,
            _ => return Err(Refusal::BadFrame),
        }
        drop(relay);
        self.wake_relayed();
        Ok(())
    }

    fn relay_data(&self, conn: Conn, message: &[u8]) -> Result<(), Refusal> {
        let (circuit, bytes) = frame::decode_data(message).ok_or(Refusal::BadFrame)?;
        let mut relay = self.relay.borrow_mut();
        relay.data(conn, circuit, bytes)?;
        drop(relay);
        self.wake_relayed();
        Ok(())
    }

    /// Now, though the connection itself may take a while to end.
    fn end_circuits(&self, conn: Conn) {
        self.relay.borrow_mut().leave(conn);
        self.wake_relayed();
    }

    fn wake_relayed(&self) {
        let woken = self.relay.borrow_mut().take_woken();
        let members = self.members.borrow();
        for member in woken.iter().filter_map(|conn| members.get(conn)) {
            member.outbox.wake();
        }
    }

    fn next_for(&self, conn: Conn, member: &Member) -> Option<Data> {
        let first = self.relay.borrow_mut().next_first(conn);
        let first = first.map(|frame| socket::data(&frame));
        first.or_else(|| {
            let circuits = || Some(self.relay.borrow_mut().next_turn(conn)?.into());
            share(&member.ahead, || self.news_for(member), circuits)
        })
    }

    fn news_for(&self, member: &Member) -> Option<Data> {
        let mut news = member.news.borrow_mut();
        while let Some(id) = news.pop_first() {
            if let Some(frame) = self.machines.borrow().view(&id, unix()) {
                return Some(socket::data(&frame));
            }
        }
        let ends = !member.knows_all.replace(true);
        ends.then(|| socket::data(&HubFrame::PeersEnd))
    }

    /// Do what follows from the last change.
    fn settle(&self) {
        let outcome = self.machines.borrow_mut().take_outcome();
        for (id, event) in outcome.events {
            let line = self.log.borrow_mut().happened(&id, &self.who(&id), event);
            line.iter().for_each(|it| say(it));
        }
        let members = self.members.borrow();
        for (conn, refusal) in outcome.closing {
            self.end_circuits(conn);
            if let Some(member) = members.get(&conn) {
                member.outbox.close(refusal);
            }
        }
        let changed = self.to_tell(outcome.changed);
        if !changed.is_empty() {
            for member in members.values() {
                let news = changed.iter().filter(|it| **it != member.machine_id);
                member.news.borrow_mut().extend(news.cloned());
                member.outbox.wake();
            }
        }
        if !outcome.unsaved.is_empty() {
            let machines = self.machines.borrow();
            let gone = outcome.unsaved.iter().filter(|it| !machines.has(it));
            gone.for_each(|it| self.log.borrow_mut().forget(it));
            self.unsaved.borrow_mut().extend(outcome.unsaved);
            self.to_save.notify_one();
        }
    }

    /// Whom the others are to hear of now. The rest are told of in a later tick, as they are by then.
    fn to_tell(&self, changed: BTreeSet<String>) -> BTreeSet<String> {
        let now = Instant::now();
        let mut told = self.told.borrow_mut();
        told.retain(|_, at| now.duration_since(*at) < PACE);
        let mut waiting = self.changed.borrow_mut();
        waiting.extend(changed);
        let ready: BTreeSet<_> = waiting
            .extract_if(.., |id| !told.contains_key(id))
            .collect();
        told.extend(ready.iter().map(|id| (id.clone(), now)));
        ready
    }

    /// Off this thread, so that no other connection waits for it.
    async fn aside<T: Send + 'static>(
        &self,
        what: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, Ended> {
        let _turn = self.signing.acquire().await.map_err(io::Error::other)?;
        Ok(spawn_blocking(what).await.map_err(io::Error::other)?)
    }

    /// Written, as things stand once it is its turn, when this returns.
    async fn save(&self, file: &File) -> io::Result<()> {
        // The thread that writes gives it back, even if nobody waits for it any more.
        let turn = self.disk.clone().lock_owned().await;
        let contents = self.contents(file);
        let (registry, file) = (self.registry.clone(), file.clone());
        let write = move || {
            let _turn = turn;
            registry.write(&file, contents.as_deref())
        };
        spawn_blocking(write).await.map_err(io::Error::other)?
    }

    fn contents(&self, file: &File) -> Option<Vec<u8>> {
        let machines = self.machines.borrow();
        match file {
            File::Machine(id) => machines.record(id).map(registry::contents),
            File::Token(id) => machines.token(id).map(registry::contents),
        }
    }

    async fn save_all(self: Rc<Self>) {
        loop {
            let files = std::mem::take(&mut *self.unsaved.borrow_mut());
            if files.is_empty() {
                self.to_save.notified().await;
                continue;
            }
            for file in files {
                if let Err(error) = self.save(&file).await {
                    say(&format!("can't save {file:?}, and will try again: {error}"));
                    self.unsaved.borrow_mut().insert(file);
                    sleep(Duration::from_secs(5)).await;
                }
            }
            sleep(PACE).await;
        }
    }

    async fn enroll(
        self: &Rc<Self>,
        session: Session,
        (token_id, proof, sig): (TokenId, Proof, Signature),
        identity: Identity,
        names: Names,
    ) -> Result<Named, Over> {
        if !names.is_valid() {
            return Err(Refusal::BadFrame.into());
        }
        let token = self.machines.borrow().token(&token_id).cloned();
        let has_token = token.is_some();
        // One that is gone may still have enrolled this machine, whose last reply was lost.
        let is_proved =
            token.is_none_or(|it| session.is_proof((&it.id, &it.key), &identity, &proof));
        if !is_proved {
            return Err(Refusal::TokenUnknown.into());
        }
        let signed = identity.clone();
        let is_signed =
            self.aside(move || signed.is_valid() && session.is_enroll(&token_id, &signed, &sig));
        if !is_signed.await? {
            return Err(Refusal::BadSignature.into());
        }
        let hub = self.clone();
        let who = format!("{} ({})", names.name, identity.machine_id);
        // On its own, so that it is finished even when the machine leaves or is too slow.
        let enrolled = spawn_local(async move {
            let id = identity.machine_id.clone();
            let named = hub.take_in(&token_id, identity, names)?;
            let saved = hub.save(&File::Machine(id.clone())).await;
            if let Err(error) = &saved {
                say(&format!("can't enroll {id}: {error}"));
                hub.machines.borrow_mut().withdraw(&id);
            }
            let is_enrolled = saved.is_ok() && hub.machines.borrow_mut().confirm(&id);
            hub.settle();
            is_enrolled.then_some(named).ok_or(Refusal::Busy)
        });
        let enrolled = enrolled.await.map_err(io::Error::other);
        enrolled.map_err(Ended::from)?.map_err(|refusal| {
            if !has_token {
                return Over::Refused(refusal);
            }
            self.refuse(
                &File::Token(token_id),
                &format!("{who}, with a token,"),
                refusal,
            )
        })
    }

    fn take_in(&self, token: &TokenId, identity: Identity, names: Names) -> Result<Named, Refusal> {
        let mut machines = self.machines.borrow_mut();
        machines.enroll(unix(), token, identity, names)
    }

    /// A program of the hub's own user.
    async fn answer(&self, mut connection: Connection<ServerStream>) {
        let Ok(Some(request)) = connection.receive().await else {
            return;
        };
        let response = self.administer(request).await;
        let response = response.unwrap_or_else(|error| AdminResponse::Error {
            message: error.to_string(),
        });
        let _ = connection.send(&response).await;
    }

    async fn administer(&self, request: AdminRequest) -> io::Result<AdminResponse> {
        let (who, change): (_, fn(&mut Machines, &str) -> bool) = match request {
            AdminRequest::CreateToken {
                kind,
                ttl_seconds,
                uses,
            } => {
                let token = Token::generate(self.hub_id);
                let id = token.id();
                let expires_at = unix().saturating_add(ttl_seconds);
                self.machines.borrow_mut().add_token(TokenRecord {
                    id,
                    key: token.key(),
                    kind,
                    uses,
                    expires_at,
                });
                if let Err(error) = self.save(&File::Token(id)).await {
                    self.machines.borrow_mut().remove_token(&id);
                    return Err(error);
                }
                return Ok(AdminResponse::Token {
                    token: token.text(),
                    kind,
                    uses,
                    expires_at,
                });
            }
            AdminRequest::Revoke { machine } => (machine, |all, id| all.revoke(id, unix())),
            AdminRequest::Unquarantine { machine } => (machine, Machines::unquarantine),
        };
        let mut machines = self.machines.borrow().find(&who);
        if machines.len() > 1 {
            return Ok(AdminResponse::Several {
                name: who,
                machines,
            });
        }
        let found = machines.pop();
        let found = found.ok_or_else(|| io::Error::other(format!("this hub has no machine {who}")));
        let id = found?.machine_id;
        let changed = change(&mut self.machines.borrow_mut(), &id);
        self.settle();
        let saved = self.save(&File::Machine(id.clone())).await;
        saved.map_err(|problem| {
            let why = format!("done, but not saved, so a restart now would undo it: {problem}");
            error(problem.kind(), why)
        })?;
        let machines = self.machines.borrow();
        let record = machines.record(&id);
        Ok(AdminResponse::Machine {
            name: record.map_or(String::new(), |it| it.name.clone()),
            machine_id: id,
            changed,
        })
    }

    /// Certificates last for weeks, and the hub for longer.
    async fn renew(self: Rc<Self>, certificate: PathBuf, key: PathBuf) {
        let mut seen = None;
        loop {
            let (certificate, key) = (certificate.clone(), key.clone());
            let look = move || {
                let changed = |path: &PathBuf| std::fs::metadata(path)?.modified();
                let now = (changed(&certificate)?, changed(&key)?);
                match seen == Some(now) {
                    true => Ok(None),
                    false => Ok(Some((now, socket::acceptor(&certificate, &key)?))),
                }
            };
            let looked: io::Result<_> = spawn_blocking(look).await.unwrap_or(Ok(None));
            match looked {
                Ok(Some((now, acceptor))) => {
                    seen = Some(now);
                    *self.tls.borrow_mut() = Some(acceptor);
                }
                Ok(None) => {}
                // It may be half replaced. The one there is goes on.
                Err(error) => say(&format!("can't read the certificate again: {error}")),
            }
            sleep(CERTIFICATE_LOOK).await;
        }
    }
}

/// Why nobody was let in.
enum Over {
    Refused(Refusal),
    /// Someone who has a key or a token of this hub. The log has it.
    Known(Refusal),
    Ended(Ended),
}

impl From<Refusal> for Over {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<Ended> for Over {
    fn from(ended: Ended) -> Self {
        Self::Ended(ended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_without_end_leaves_circuits_their_half() {
        let ahead = Cell::new(0);
        let of = |length: usize| Some(Data(vec![0; length].into()));
        let mut went = [0; 2];
        for _ in 0..1000 {
            let data = share(&ahead, || of(40_000), || of(8_000)).unwrap();
            went[usize::from(data.length() == 8_000)] += data.length();
        }
        assert!(went[0].abs_diff(went[1]) <= 40_000, "{went:?}");
        // Whoever has nothing to say holds up nobody.
        assert_eq!(share(&ahead, || of(1), || None).unwrap().length(), 1);
        assert_eq!(share(&ahead, || None, || of(2)).unwrap().length(), 2);
        assert!(share(&ahead, || None, || None).is_none());
    }
}
