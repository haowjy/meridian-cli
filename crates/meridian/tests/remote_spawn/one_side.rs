//! One of the two machines is the test itself, so that it can answer late, twice, or not at all. **Each of these breaks
//! when one rule of `specs/remote_spawn.qnt` is left out**, and says which.

use super::by_hand::{Here, Mine};
use super::home::{Home, LIMIT, in_runtime, output_of, text};
use super::machines::machine;
use super::serving::Hub;
use super::{AGENT, LONG, count, install_agent, start, until, zero};
use meridian::hub::keys::{Fingerprint, Kind};
use meridian::hub::peer::{self, Trusted};
use meridian::limits::{Claim, Origin, Sandbox, Who};
use meridian::transport::{Connection, is_random_id};
use meridian::wire::{
    Accepted, ClientHello, ClientRequest, ClientResponse, NEVER_STARTED, NewSpawn, Opening,
    PortableGrant, PortableLimits, RemoteStart, Status, Task, ThreadList, ThreadState,
};
use meridian_engine::adapter::{HarnessKind, NetworkPolicy, RootMode};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;
use tokio::sync::{Mutex, mpsc};
use tokio::task::{LocalSet, spawn_local};

/// Longer than it takes to ask again the first times.
const QUIET: Duration = Duration::from_secs(4);

/// Keys as a Meridian makes them.
pub const K: &str = "0000000000000000000000000000000a";
pub const L: &str = "0000000000000000000000000000000b";
const LATE: &str = "0000000000000000000000000000000c";
pub const NEW: &str = "0000000000000000000000000000000d";

pub enum Command {
    /// Without a request it only connects.
    Ask(Option<Box<Opening>>, Sender<Option<ClientResponse>>),
    Leave(Sender<()>),
    ComeBack(Sender<()>),
}

/// What the other machine asks of this one. Dropped, it is cut off without an answer.
pub struct Heard {
    key: Option<String>,
    pub request: ClientRequest,
    reply: mpsc::UnboundedSender<ClientResponse>,
}

impl Heard {
    pub fn answer(self, answer: ClientResponse) {
        self.says(answer);
    }

    /// And more is to come, as for whoever is attached.
    pub fn says(&self, answer: ClientResponse) {
        // It may not listen any more, which is what some of these are about.
        let _ = self.reply.send(answer);
    }

    pub fn done(self) {
        self.answer(ClientResponse::Done);
    }

    /// That it runs, and asks for these permissions.
    pub fn stands(self, asks: &[&str]) {
        self.answer(ClientResponse::Thread(Box::new(running(asks))));
    }

    /// Its key, which has to be one of a start.
    pub fn start(&self) -> String {
        match &self.request {
            ClientRequest::RemoteStart(_) => self.key.clone().unwrap(),
            other => panic!("{other:?}"),
        }
    }

    pub fn known(&self) -> String {
        match &self.request {
            ClientRequest::RemoteKnown { start } => start.clone(),
            other => panic!("{other:?}"),
        }
    }

    pub fn cancel(&self) -> String {
        match &self.request {
            ClientRequest::RemoteCancel { start } => start.clone(),
            other => panic!("{other:?}"),
        }
    }

    pub fn report(&self) -> ThreadState {
        match &self.request {
            ClientRequest::RemoteReport { state, .. } => *state.clone(),
            other => panic!("{other:?}"),
        }
    }
}

/// A machine on a thread of its own, since commands of the other one are waited for here.
pub struct Hand {
    hub: Shared,
    id: String,
    commands: mpsc::UnboundedSender<Command>,
    heard: Receiver<Heard>,
    /// See [`Self::hears_looks`].
    looks: Arc<AtomicBool>,
}

impl Hand {
    /// It and that home trust each other.
    pub fn start(hub: &Shared, name: &'static str, other: &Home) -> Self {
        Self::of_kind(hub, name, Kind::Machine, other)
    }

    fn of_kind(hub: &Shared, name: &'static str, kind: Kind, other: &Home) -> Self {
        let trusted = Trusted {
            machine_id: other.id(),
            fingerprint: Fingerprint::parse(&other.fingerprint()).unwrap(),
        };
        let (commands, asked) = mpsc::unbounded_channel();
        let (hears, heard) = channel();
        let (say, mine) = channel();
        let looks = Arc::new(AtomicBool::new(false));
        let (its, takes_looks) = (hub.clone(), looks.clone());
        std::thread::spawn(move || {
            in_runtime(LocalSet::new().run_until(async {
                let here = Here::of_kind(&*its.lock().await, name, kind).await;
                say.send(here.mine.clone()).unwrap();
                work(&its, here, &trusted, asked, hears, takes_looks).await;
            }));
        });
        let mine: Mine = mine.recv().unwrap();
        let id = mine.id().to_owned();
        other.sees(&id, |it| it["presence"] == "online");
        let fingerprint = mine.identity.fingerprint().to_string();
        other.hub(&["trust", &id, "--fingerprint", &fingerprint]);
        Self {
            hub: hub.clone(),
            id,
            commands,
            heard,
            looks,
        }
    }

    /// From here on [`Self::next`] has the looks at a spawn too. Before that each is cut off: when one comes depends on
    /// how soon this machine is found to be there, and it settles nothing.
    pub fn hears_looks(&self) {
        self.looks.store(true, Ordering::SeqCst);
    }

    /// Send it, and hear the answer when the receiver is read.
    pub fn send(
        &self,
        key: Option<&str>,
        who: Who,
        request: ClientRequest,
    ) -> Receiver<Option<ClientResponse>> {
        let (say, answer) = channel();
        let opening = Opening::client(Origin::elsewhere(who), key.map(str::to_owned), request);
        let command = Command::Ask(Some(Box::new(opening)), say);
        self.commands.send(command).ok().unwrap();
        answer
    }

    pub fn ask(&self, key: Option<&str>, request: ClientRequest) -> ClientResponse {
        self.ask_as(Who::Owner, key, request)
    }

    pub fn ask_as(&self, who: Who, key: Option<&str>, request: ClientRequest) -> ClientResponse {
        let mut said = None;
        // Nothing comes while its daemon is being replaced.
        until("an answer", || {
            let answer = self.send(key, who.clone(), request.clone());
            said = answer
                .recv_timeout(LIMIT)
                .expect("it answers or is cut off");
            said.is_some()
        });
        said.unwrap()
    }

    /// What it is asked next.
    pub fn next(&self) -> Heard {
        self.heard.recv_timeout(LIMIT).expect("it is asked")
    }

    pub fn hears_nothing(&self) {
        match self.heard.recv_timeout(QUIET) {
            Err(RecvTimeoutError::Timeout) => {}
            Err(gone) => panic!("{gone}"),
            Ok(heard) => panic!("{:?}", heard.request),
        }
    }

    pub fn change(&self, command: impl FnOnce(Sender<()>) -> Command) {
        let (say, done) = channel();
        self.commands.send(command(say)).ok().unwrap();
        done.recv_timeout(LIMIT).unwrap();
    }

    /// Its connections end. The hub says for 45 seconds more that it is there.
    pub fn vanish(&self) {
        self.change(Command::Leave);
    }

    /// And one that has been started again says that it isn't.
    pub fn leave(&self, other: &Home) {
        self.vanish();
        self.is_missed(other);
    }

    pub fn is_missed(&self, other: &Home) {
        self.hub.blocking_lock().restart();
        other.output(&["hub", "reconnect"]);
        other.sees(&self.id, |it| it["presence"] == "offline");
    }

    pub fn come_back(&self) {
        self.change(Command::ComeBack);
    }
}

async fn work(
    hub: &Shared,
    here: Here,
    trusted: &Trusted,
    mut asked: mpsc::UnboundedReceiver<Command>,
    hears: Sender<Heard>,
    takes_looks: Arc<AtomicBool>,
) {
    let mine = here.mine.clone();
    let mut here = Some(here);
    loop {
        let incoming = async {
            match &here {
                Some(here) => here.circuits.accept().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            command = asked.recv() => match command {
                None => return,
                Some(Command::Ask(opening, say)) => {
                    let Some(here) = &here else {
                        let _ = say.send(None);
                        continue;
                    };
                    let (circuits, device) = (here.circuits.clone(), mine.device());
                    let trusted = trusted.clone();
                    spawn_local(async move {
                        let peer = peer::connect(&circuits, &device, &trusted).await;
                        let answer = async {
                            let mut asking = Connection::new(peer.ok()?);
                            if let Some(opening) = opening {
                                asking.send(&opening).await.ok()?;
                            }
                            // Of whoever is attached, all that comes.
                            loop {
                                let answer = asking.receive().await.ok()?;
                                let goes_on = matches!(
                                    answer,
                                    Some(ClientResponse::Thread(_) | ClientResponse::Line { .. })
                                );
                                let _ = say.send(answer);
                                if !goes_on {
                                    break;
                                }
                            }
                            spawn_local(async move { asking.finish().await });
                            Some(())
                        };
                        if answer.await.is_none() {
                            let _ = say.send(None);
                        }
                    });
                }
                Some(Command::Leave(done)) => {
                    let gone = here.take().unwrap();
                    gone.link.abort();
                    let _ = gone.link.await;
                    drop(gone.circuits);
                    done.send(()).unwrap();
                }
                Some(Command::ComeBack(done)) => {
                    here = Some(Here::connect(&*hub.lock().await, mine.clone()).await);
                    done.send(()).unwrap();
                }
            },
            incoming = incoming => {
                let Some(incoming) = incoming else {
                    return;
                };
                let (device, trusted, hears) = (mine.device(), trusted.clone(), hears.clone());
                let takes_looks = takes_looks.clone();
                spawn_local(async move {
                    let Ok(peer) = peer::accept(incoming, &device, &trusted).await else {
                        return;
                    };
                    let mut connection = Connection::new(peer);
                    let Ok(Some(Opening::Client(hello))) = connection.receive().await else {
                        return;
                    };
                    let ClientHello { key, request, .. } = *hello;
                    // Whoever asks for a thread by its name alone has it answered.
                    let is_look = matches!(&request, ClientRequest::Show { handle, .. } if is_random_id(handle));
                    if is_look && !takes_looks.load(Ordering::SeqCst) {
                        return;
                    }
                    if let ClientRequest::RemoteReport { state, .. } = &request
                        && !state.status.is_over()
                    {
                        let _ = connection.send(&ClientResponse::Done).await;
                        let _ = connection.finish().await;
                        return;
                    }
                    let (reply, mut answers) = mpsc::unbounded_channel();
                    let _ = hears.send(Heard { key, request, reply });
                    let mut is_answered = false;
                    while let Some(answer) = answers.recv().await {
                        is_answered = true;
                        let _ = connection.send(&answer).await;
                    }
                    if is_answered {
                        let _ = connection.finish().await;
                    }
                });
            }
        }
    }
}

/// Also by the machine that is played here, from its own thread.
pub type Shared = Arc<Mutex<Hub>>;

pub fn hub() -> Shared {
    Arc::new(Mutex::new(Hub::start()))
}

/// A real one that has worked in the project which both have.
pub fn real(hub: &Shared, name: &str) -> Home {
    let home = machine(name);
    home.share();
    home.join(&hub.blocking_lock());
    zero(&home);
    home
}

pub fn asks_for(agent: &[&str]) -> RemoteStart {
    let args = [&["--fill", "3"], agent].concat();
    RemoteStart {
        handle: "p9".to_owned(),
        task: Task {
            prompt: "one".to_owned(),
            ..Task::default()
        },
        spawn: NewSpawn {
            harness: Some(HarnessKind::Fake),
            program: Some(AGENT.into()),
            args: args.iter().map(|it| (*it).to_owned()).collect(),
            ..NewSpawn::default()
        },
        project: Some("both".to_owned()),
        limits: None,
        asked_in: None,
    }
}

pub fn started(agent: &[&str]) -> ClientRequest {
    ClientRequest::RemoteStart(Box::new(asks_for(agent)))
}

pub fn cancelled(key: &str) -> ClientRequest {
    ClientRequest::RemoteCancel {
        start: key.to_owned(),
    }
}

pub fn known(key: &str) -> ClientRequest {
    ClientRequest::RemoteKnown {
        start: key.to_owned(),
    }
}

pub fn handle_of(answer: ClientResponse) -> String {
    match answer {
        ClientResponse::Accepted(accepted) => accepted.handle,
        other => panic!("{other:?}"),
    }
}

pub fn code_of(answer: ClientResponse) -> String {
    match answer {
        ClientResponse::Error { code, message, .. } => code.unwrap_or(message),
        other => panic!("{other:?}"),
    }
}

pub fn error(code: &str) -> ClientResponse {
    ClientResponse::Error {
        message: format!("no: {code}"),
        code: Some(code.to_owned()),
        how: None,
        successors: Vec::new(),
    }
}

pub fn accepted() -> ClientResponse {
    ClientResponse::Accepted(Accepted {
        handle: "p7".to_owned(),
        message: "m1".to_owned(),
        assignment: "m1".to_owned(),
        joined: false,
        note: false,
        warnings: Vec::new(),
        successors: Vec::new(),
    })
}

// ---- the machine that runs it ----

/// `AcceptedKept`, and the first half of `RefusalRemembered`.
#[test]
fn a_start_that_comes_again_runs_once_and_a_refusal_stays_one() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let owner = || Who::Owner;
    // Both arrive before either is accepted.
    let both = [K, K].map(|key| laptop.send(Some(key), owner(), started(&LONG)));
    let both = both.map(|it| handle_of(it.recv_timeout(LIMIT).unwrap().unwrap()));
    assert_eq!(both, ["p2", "p2"]);
    desk.wait_for("p2", "cli.authorized");
    desk.kill_daemon();
    assert_eq!(handle_of(laptop.ask(Some(K), started(&LONG))), "p2");
    assert_eq!(count(&desk.said("p2"), "cli.authorized"), 1);

    desk.hub(&["drain"]);
    let refused = || code_of(laptop.ask(Some(LATE), started(&[])));
    assert_eq!(refused(), "machine_draining");
    desk.hub(&["drain", "--cancel"]);
    // That machine has said that it never runs.
    assert_eq!(refused(), "machine_draining");
    assert_eq!(desk.spawns(), 2);
    assert_eq!(handle_of(laptop.ask(Some(NEW), started(&[]))), "p3");
}

/// What it would have to keep for good is what a Meridian makes, and nothing else.
#[test]
fn a_key_of_another_form_is_refused_and_not_kept() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let long = "0".repeat(1 << 20);
    for key in [&*long, "k", &K.to_uppercase()] {
        assert_eq!(code_of(laptop.ask(None, cancelled(key))), "refused");
        assert_eq!(code_of(laptop.ask(Some(key), started(&[]))), "refused");
    }
    let mut named = asks_for(&[]);
    named.handle = "p9\n".to_owned();
    let named = ClientRequest::RemoteStart(Box::new(named));
    assert_eq!(code_of(laptop.ask(Some(K), named)), "refused");
    assert_eq!(desk.spawns(), 1);
}

/// The other machine forgets what it was asked only once nothing about it can still be on its way.
#[test]
fn a_connection_that_asks_for_nothing_is_ended() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let (say, answer) = channel();
    laptop.commands.send(Command::Ask(None, say)).ok().unwrap();
    // It gets 10 seconds.
    let answer = answer.recv_timeout(Duration::from_secs(20)).unwrap();
    assert!(answer.is_none(), "{answer:?}");
}

/// The other half: a cancel that overtakes its start.
#[test]
fn a_cancel_ends_what_its_start_began_and_nothing_else() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    assert_eq!(code_of(laptop.ask(None, cancelled(K))), NEVER_STARTED);
    assert_eq!(code_of(laptop.ask(Some(K), started(&LONG))), NEVER_STARTED);
    assert_eq!(desk.spawns(), 1);

    let there = handle_of(laptop.ask(Some(L), started(&LONG)));
    // Without a conversation there would be nothing for its owner to continue.
    desk.wait_until(&there, |it| it.native_id.is_some());
    for _ in 0..2 {
        assert!(matches!(
            laptop.ask(None, cancelled(L)),
            ClientResponse::Thread(_)
        ));
    }
    let report = laptop.next();
    assert_eq!(report.report().status, Status::Cancelled);
    report.done();
    desk.wait_for(&there, "report.taken");
    // What its owner has it do since isn't that machine's to end.
    let again = ["spawn", "--continue", &there, "--bg", "--prompt", "for me"];
    desk.run(&again);
    assert!(matches!(
        laptop.ask(None, cancelled(L)),
        ClientResponse::Thread(_)
    ));
    desk.wait_until(&there, |it| it.status == Status::Running);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(desk.show(&there).status, Status::Running);
    desk.output(&["spawn", "cancel", &there]);
    // Whoever cancels what is over hasn't got its report. The owner's own is none of its business.
    let again = laptop.next();
    let report = again.report();
    assert!(!report.report.contains("for me"), "{report:?}");
    assert_eq!(report.status, Status::Cancelled);
    again.done();
    laptop.hears_nothing();
}

/// `OweAgain`: the other machine was set back to before it had the report, or before it had the answer to its start.
#[test]
fn whoever_asks_after_a_start_gets_the_report_that_it_had() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let there = handle_of(laptop.ask(Some(K), started(&[])));
    laptop.next().done();
    desk.wait_for(&there, "report.taken");
    let is_known = |answer| assert!(matches!(answer, ClientResponse::Thread(_)), "{answer:?}");
    for asks in [
        &(|| is_known(laptop.ask(None, known(K)))) as &dyn Fn(),
        &|| is_known(laptop.ask(None, cancelled(K))),
        &|| assert_eq!(handle_of(laptop.ask(Some(K), started(&[]))), there),
    ] {
        asks();
        let again = laptop.next();
        let ClientRequest::RemoteReport { start, .. } = &again.request else {
            panic!("{:?}", again.request);
        };
        assert_eq!(start, K);
        assert_eq!(again.report().status, Status::Ok);
        again.done();
        let taken = count(&desk.said(&there), "report.owed") + 1;
        until("it is taken", || {
            count(&desk.said(&there), "report.taken") == taken
        });
    }
    assert_eq!(count(&desk.said(&there), "cli.authorized"), 1);
    // And what isn't known never begins.
    assert_eq!(code_of(laptop.ask(None, known(L))), NEVER_STARTED);
    assert_eq!(code_of(laptop.ask(Some(L), started(&[]))), NEVER_STARTED);
    laptop.hears_nothing();
}

/// `AskUntilAnswered`, `OnlyAnswersSettle`, `TakenKept` and `DrainCountsAll`.
#[test]
fn a_report_is_sent_until_it_is_taken_and_until_then_nothing_is_drained() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let there = handle_of(laptop.ask(Some(K), started(&[])));
    desk.wait_for(&there, "cli.authorized");
    desk.hub(&["drain"]);
    let state = |it: &Value| it["admission"].as_str().unwrap().to_owned();
    // Cut off, refused, and cut off again by this one's end.
    drop(laptop.next());
    laptop.next().answer(error("not_trusted"));
    let third = laptop.next();
    assert_eq!(state(&desk.status()), "draining");
    desk.kill_daemon();
    drop(third);
    assert_eq!(state(&desk.status()), "draining");
    let last = laptop.next();
    let ClientRequest::RemoteReport { handle, start, .. } = &last.request else {
        panic!("{:?}", last.request);
    };
    assert_eq!((handle.as_str(), start.as_str()), ("p9", K));
    let report = last.report();
    assert_eq!(
        (report.status, report.handle.as_str()),
        (Status::Ok, &*there)
    );
    assert!(report.report.contains("echo: one"), "{report:?}");
    last.done();
    desk.until(&["status"], |it| state(it) == "drained");
    desk.kill_daemon();
    laptop.hears_nothing();
    assert_eq!(state(&desk.status()), "drained");
}

/// `TrustWhenDone`, at its last moment: accepted, and the CLI not begun.
#[test]
fn a_spawn_whose_machine_loses_its_trust_never_begins() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let fingerprint = desk.sees(&laptop.id, |_| true)["fingerprint"].clone();
    // The daemon and its shim are quicker sometimes.
    for tries in 1.. {
        assert!(tries < 40, "the trust never ended in time");
        let there = handle_of(laptop.ask(Some(&format!("{tries:032x}")), started(&LONG)));
        let distrust = ClientRequest::HubDistrust {
            machine: laptop.id.clone(),
        };
        let answer = desk.ask(Claim::Owner, None, distrust);
        assert!(matches!(answer, ClientResponse::HubTrust(_)), "{answer:?}");
        let had_begun = desk.said(&there).contains("cli.authorized");
        if !had_begun {
            let state = desk.end(&there);
            assert_eq!(state.status, Status::Failed);
            let why = state.reason.unwrap();
            assert!(why.contains("doesn't trust"), "{why}");
            assert!(!desk.said(&there).contains("cli.authorized"));
            break;
        }
        desk.output(&["spawn", "cancel", &there]);
        let fingerprint = fingerprint.as_str().unwrap();
        desk.hub(&["trust", &laptop.id, "--fingerprint", fingerprint]);
    }
    // Once it is trusted again it is told.
    let fingerprint = fingerprint.as_str().unwrap();
    desk.hub(&["trust", &laptop.id, "--fingerprint", fingerprint]);
    loop {
        let heard = laptop.next();
        let status = heard.report().status;
        heard.done();
        if status == Status::Failed {
            break;
        }
    }
}

#[test]
fn what_an_agent_may_give_its_spawn_goes_along() {
    let hub = hub();
    let desk = real(&hub, "desk");
    install_agent(&desk);
    std::fs::create_dir(desk.work.path().join("part")).unwrap();
    let laptop = Hand::start(&hub, "laptop", &desk);
    let agent = || Who::Thread("p3".to_owned());
    let limits = |change: &dyn Fn(&mut PortableLimits)| {
        let mut limits = PortableLimits {
            may_spawn: true,
            remaining_depth: 2,
            sandbox: Sandbox::DangerFullAccess,
            grants: whole_project(),
            network: NetworkPolicy::Open,
        };
        change(&mut limits);
        limits
    };
    let asked = |number: u32, limits: PortableLimits, change: &dyn Fn(&mut RemoteStart)| {
        let mut start = asks_for(&[]);
        start.spawn.program = None;
        start.limits = Some(limits);
        change(&mut start);
        let start = ClientRequest::RemoteStart(Box::new(start));
        laptop.ask_as(agent(), Some(&format!("f{number:031x}")), start)
    };
    let says = |answer: ClientResponse, words: &str| match answer {
        ClientResponse::Error { message, .. } => assert!(message.contains(words), "{message}"),
        other => panic!("{other:?}"),
    };
    let nothing = |_: &mut RemoteStart| {};
    let no_argument = |it: &mut RemoteStart| it.spawn.args.clear();
    let all = limits(&|_| {});
    // Nothing holds the fake one to a sandbox.
    for sandbox in [Sandbox::ReadOnly, Sandbox::WorkspaceWrite] {
        let narrow = limits(&|it| it.sandbox = sandbox);
        let answer = asked(sandbox as u32, narrow.clone(), &no_argument);
        says(answer, "can't be held to this agent's limits");
        let answer = asked(4 + sandbox as u32, narrow, &nothing);
        says(answer, "no program and no arguments");
    }
    says(
        asked(10, all.clone(), &|it| it.spawn.program = Some(AGENT.into())),
        "only a person",
    );
    says(
        asked(11, all.clone(), &|it| it.project = None),
        "only in its own project",
    );
    says(
        asked(12, all.clone(), &|it| it.limits = None),
        "what whoever asks may give",
    );
    says(
        asked(13, all.clone(), &|it| {
            it.spawn.task_dir = Some("../x".into())
        }),
        "isn't a place below",
    );
    let part = limits(&|it| {
        it.sandbox = Sandbox::WorkspaceWrite;
        it.grants[0].place = "part".to_owned();
    });
    says(
        asked(14, part, &no_argument),
        "outside of where this session may work",
    );
    assert_eq!(desk.spawns(), 1);

    // It holds desk's own spawn to them.
    let child = json!(["spawn", "--bg", "--harness", "fake", "--prompt", "two"]).to_string();
    let with_child = |it: &mut RemoteStart| {
        it.spawn.args = vec!["--run-meridian".to_owned(), child.clone()];
    };
    let report_of = |answer| {
        let there = handle_of(answer);
        let heard = laptop.next();
        let report = heard.report();
        heard.done();
        assert_eq!(report.handle, there);
        assert_eq!(report.parent.unwrap(), format!("{}/p3", laptop.id));
        report.report
    };
    let none = limits(&|it| it.may_spawn = false);
    says(asked(20, none, &nothing), "may not spawn");
    let last = limits(&|it| it.remaining_depth = 0);
    let report = report_of(asked(21, last, &with_child));
    assert!(report.contains("deepest level"), "{report}");
    let report = report_of(asked(22, all.clone(), &with_child));
    assert!(report.contains("## p4: ok"), "{report}");

    // And an owner's to what this one's owner allows.
    desk.configure("remote_sandbox_ceiling = \"workspace-write\"");
    let names_a_program = laptop.ask(Some(K), started(&[]));
    says(names_a_program, "`hub.remote_sandbox_ceiling` is");
    let answer = asked(23, all, &no_argument);
    says(answer, "can't be held to this agent's limits");
}

/// Only the agent's own limits are for the machine that it is on to know.
#[test]
fn a_ceiling_that_is_set_later_holds_for_an_agent_and_its_own_spawn_too() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let (agent, start) = asked_by_agent(&LONG);
    install_agent(&desk);
    let handle = handle_of(laptop.ask_as(agent.clone(), Some(K), start));
    desk.wait_until(&handle, |it| it.status == Status::Running);
    let note = || {
        let request = ClientRequest::Message {
            handle: handle.clone(),
            text: "more".to_owned(),
            may_join: true,
            wake: false,
            held: None,
            env: Vec::new(),
        };
        laptop.ask_as(agent.clone(), None, request)
    };
    assert_eq!(handle_of(note()), handle);
    desk.configure("remote_sandbox_ceiling = \"read-only\"");
    let refused = note();
    assert_eq!(code_of(refused), "refused");
}

fn whole_project() -> Vec<PortableGrant> {
    vec![PortableGrant {
        place: String::new(),
        mode: RootMode::Rw,
    }]
}

/// A start by an agent, and whom it is from.
fn asked_by_agent(agent: &[&str]) -> (Who, ClientRequest) {
    let mut start = asks_for(agent);
    start.spawn.program = None;
    start.limits = Some(PortableLimits {
        may_spawn: true,
        remaining_depth: 2,
        sandbox: Sandbox::DangerFullAccess,
        grants: whole_project(),
        network: NetworkPolicy::Open,
    });
    let who = Who::Thread("p3".to_owned());
    (who, ClientRequest::RemoteStart(Box::new(start)))
}

#[test]
fn an_agent_in_a_sandbox_makes_nothing_run_here_unless_the_owner_lets_it() {
    let hub = hub();
    let desk = real(&hub, "desk");
    install_agent(&desk);
    let sandbox = Hand::of_kind(&hub, "box", Kind::Sandbox, &desk);
    let ask = |key: Option<&str>, request| sandbox.ask_as(asked_by_agent(&[]).0, key, request);
    let start = |key: &str| ask(Some(key), asked_by_agent(&LONG).1);
    let is_denied = |answer| match answer {
        ClientResponse::Error { code, message, .. } => {
            assert_eq!(code.as_deref(), Some("remote_policy_denied"), "{message}");
            assert!(message.contains("hub.sandbox_may_spawn"), "{message}");
        }
        other => panic!("{other:?}"),
    };
    let message = |handle: &str, wake| {
        let request = ClientRequest::Message {
            handle: handle.to_owned(),
            text: "more".to_owned(),
            may_join: true,
            wake,
            held: None,
            env: Vec::new(),
        };
        ask(None, request)
    };
    let show = |handle: &str| {
        let request = ClientRequest::Show {
            handle: handle.to_owned(),
            assignment: None,
        };
        assert!(matches!(ask(None, request), ClientResponse::Thread(_)));
    };
    let wakes_nothing = |handle: &str| {
        for wake in [false, true] {
            assert_eq!(code_of(message(handle, wake)), "not_running");
        }
        assert_eq!(count(&desk.said(handle), "process.started"), 1);
    };

    is_denied(start(K));
    wakes_nothing("p1");
    show("p1");
    let args = ["spawn", "--bg", "--harness", "fake", "--prompt", "two"];
    let own = desk.run(&[&args[..], &["--arg", "--hold-ms", "--arg", "600000"]].concat());
    desk.wait_until(&own, |it| it.status == Status::Running);
    assert!(matches!(message(&own, false), ClientResponse::Accepted(it) if it.note && it.joined));
    assert_eq!(desk.spawns(), 2);

    desk.configure("sandbox_may_spawn = true");
    // The machine that asked was told no for good.
    is_denied(start(K));
    let there = handle_of(start(L));
    desk.wait_for(&there, "cli.authorized");

    // What it has here already stays its own.
    desk.configure("");
    is_denied(start(LATE));
    assert_eq!(handle_of(start(L)), there);
    show(L);
    assert!(matches!(ask(None, known(L)), ClientResponse::Thread(_)));
    assert!(matches!(message(L, false), ClientResponse::Accepted(it) if !it.note && it.joined));
    assert!(matches!(ask(None, cancelled(L)), ClientResponse::Thread(_)));
    let report = sandbox.next();
    assert_eq!(report.report().status, Status::Cancelled);
    report.done();
    wakes_nothing(&there);
    assert_eq!(desk.spawns(), 3);

    // At the last moment: accepted, and the CLI not begun. The daemon and its shim are quicker sometimes.
    for tries in 1.. {
        assert!(tries < 40, "it was never forbidden in time");
        desk.configure("sandbox_may_spawn = true");
        let config = std::fs::read_to_string(desk.file("config.toml")).unwrap();
        let config = config.replace("sandbox_may_spawn = true", "");
        let reload = ClientRequest::ConfigReload {
            project_root: None,
            force: false,
            dry_run: false,
        };
        let there = handle_of(start(&format!("{tries:032x}")));
        std::fs::write(desk.file("config.toml"), config).unwrap();
        let answer = desk.ask(Claim::Owner, None, reload);
        assert!(
            matches!(answer, ClientResponse::ConfigReloaded(_)),
            "{answer:?}"
        );
        // The next daemon would know who asked from there.
        assert!(desk.said(&there).contains(r#""kind":"sandbox""#));
        let had_begun = desk.said(&there).contains("cli.authorized");
        if !had_begun {
            eprintln!("[SANDBOX] forbidden in time at try {tries}");
            let state = desk.end(&there);
            assert_eq!(state.status, Status::Failed);
            let why = state.reason.unwrap();
            assert!(why.contains("hub.sandbox_may_spawn"), "{why}");
            assert!(!desk.said(&there).contains("cli.authorized"));
            break;
        }
        desk.output(&["spawn", "cancel", &there]);
    }
    // And the machine that asked hears it, instead of waiting.
    until("the failure", || {
        let heard = sandbox.next();
        let status = heard.report().status;
        heard.done();
        status == Status::Failed
    });
}

#[test]
fn a_start_that_this_machine_cannot_place_says_what_to_do() {
    let hub = hub();
    let desk = machine("desk");
    desk.share();
    desk.join(&hub.blocking_lock());
    let laptop = Hand::start(&hub, "laptop", &desk);
    assert_eq!(
        code_of(laptop.ask(Some(K), started(&[]))),
        "project_unknown"
    );
    zero(&desk);
    assert_eq!(handle_of(laptop.ask(Some(L), started(&[]))), "p2");
    laptop.next().done();
    // A second checkout.
    let other = desk.root.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("meridian.toml"), "[project]\nid = \"both\"\n").unwrap();
    let args = ["spawn", "--harness", "fake", "--program", AGENT];
    desk.run_in(&other, &[&args[..], &["--prompt", "x"]].concat());
    assert_eq!(
        code_of(laptop.ask(Some(LATE), started(&[]))),
        "project_ambiguous"
    );
    let mut there = asks_for(&[]);
    (there.project, there.spawn.task_dir) = (None, Some(other.clone()));
    let there = ClientRequest::RemoteStart(Box::new(there));
    assert_eq!(handle_of(laptop.ask(Some(NEW), there)), "p4");
    assert_eq!(laptop.next().report().status, Status::Ok);
}

/// Neither is a new thing to ask for: without them the other machine's spawn would hang here for ever.
#[test]
fn a_cancel_and_a_report_need_no_remote_access() {
    let hub = hub();
    let desk = real(&hub, "desk");
    let laptop = Hand::start(&hub, "laptop", &desk);
    let there = handle_of(laptop.ask(Some(K), started(&LONG)));
    desk.wait_for(&there, "cli.authorized");
    for (access, key) in [("off", L), ("read-only", LATE)] {
        desk.configure(&format!("remote_access = \"{access}\""));
        assert_eq!(
            code_of(laptop.ask(Some(key), started(&[]))),
            "remote_policy_denied"
        );
    }
    desk.configure("remote_access = \"off\"");
    assert!(matches!(
        laptop.ask(None, cancelled(K)),
        ClientResponse::Thread(_)
    ));
    let report = laptop.next();
    assert_eq!(report.report().status, Status::Cancelled);
    report.done();
}

// ---- the machine that asks ----

impl Home {
    /// Asked for on desk, with whatever that is answered.
    pub fn asks_desk(&self) -> std::process::Child {
        let args = [&start("one", &[])[..], &["--bg", "--json"]].concat();
        self.in_background(&args)
    }

    fn status_of(&self, handle: &str) -> Status {
        self.show(handle).status
    }
}

#[track_caller]
pub fn answer_of(child: std::process::Child) -> Value {
    let output = output_of(child);
    serde_json::from_str(&text(&output.stdout)).unwrap_or_else(|_| panic!("{output:?}"))
}

pub fn report(handle: &str, key: &str, state: &ThreadState) -> ClientRequest {
    ClientRequest::RemoteReport {
        handle: handle.to_owned(),
        start: key.to_owned(),
        state: Box::new(state.clone()),
    }
}

/// How p7 stands on desk.
pub fn running(asks: &[&str]) -> ThreadState {
    said(1, asks)
}

/// And which of what desk says this is.
pub fn said(sequence: u64, asks: &[&str]) -> ThreadState {
    let ask = |id: &&str| json!({"id": id, "tool": "Bash", "detail": "rm x", "opened_ms": 1});
    serde_json::from_value(json!({
        "handle": "p7", "assignment": "m1", "sequence": sequence, "status": "running", "report": "", "unfinished_text": "so far",
        "ended": false, "permissions": asks.iter().map(ask).collect::<Vec<_>>(), "waiting_for": [],
        "undelivered": [], "leftovers": [], "leftovers_may_be_incomplete": false,
        "cursor": {"proc_num": 1, "line": 1},
    }))
    .unwrap()
}

/// A state that says how one went, taken from a real one.
pub fn ended(home: &Home, text: &str) -> ThreadState {
    let mut state = home.show("p1");
    (state.handle, state.report) = ("p7".to_owned(), text.to_owned());
    state
}

/// `FailOnlyUnsent`, `AskUntilAnswered` and `AskedKept`.
#[test]
fn it_is_over_at_once_only_while_nobody_can_have_heard_of_it() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    desk.leave(&laptop);
    let (code, message) = laptop.error(&start("one", &[]));
    assert_eq!(code, "machine_offline");
    assert!(message.contains("p2 never started"), "{message}");
    assert!(laptop.show("p2").ended);

    desk.come_back();
    laptop.sees(&desk.id, |it| it["presence"] == "online");
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    drop(first);
    // Asked once more, by a daemon that can't know what became of it, once desk is there.
    let second = desk.next();
    assert_eq!(second.start(), key);
    // While it seems to be there, each try to reach it fails.
    desk.vanish();
    let answer = answer_of(asked);
    assert_eq!(answer["handle"], "p3", "{answer}");
    let warning = answer["warnings"][0].as_str().unwrap();
    assert!(warning.contains("hasn't answered yet"), "{warning}");
    desk.is_missed(&laptop);
    laptop.kill_daemon();
    let is_away = |it: &ThreadState| {
        let why = it.runs_on.as_ref().unwrap().silence.as_ref();
        why.is_some_and(|it| it.code == "machine_offline")
    };
    let waits = laptop.wait_until("p3", is_away);
    assert_eq!((waits.status, waits.ended), (Status::Starting, false));
    desk.come_back();
    let third = desk.next();
    assert_eq!(third.start(), key);
    third.answer(accepted());
    laptop.wait_for("p3", "\"p7\"");
    // The start was sent before, so this doesn't say how it stands.
    let known = desk.next();
    assert_eq!(known.known(), key);
    known.stands(&[]);
    // It has it, so nobody asks for it again.
    laptop.kill_daemon();
    assert_eq!(
        laptop.show("p3").runs_on.unwrap().handle.unwrap(),
        "desk/p7"
    );
    let known = desk.next();
    assert_eq!(known.known(), key);
    known.stands(&[]);
    desk.hears_nothing();
    let state = ended(&laptop, "all of it");
    for _ in 0..2 {
        let done = desk.ask(None, report("p3", &key, &state));
        assert!(matches!(done, ClientResponse::Done));
    }
    let shown = laptop.show("p3");
    assert_eq!(
        (shown.status, shown.report.as_str()),
        (Status::Ok, "all of it")
    );
    assert_eq!(
        count(&laptop.said("p3"), "all of it"),
        0,
        "the text has a file"
    );
    assert_eq!(count(&laptop.said("p3"), "assignment.ended"), 1);
}

/// `AskAfterReturn`. Desk could have been set back while it was away, and this machine while it was.
#[test]
fn what_was_accepted_is_asked_after_once_whenever_either_machine_comes_back() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    desk.hears_nothing();
    laptop.kill_daemon();
    laptop.show("p2");
    // Until it is answered.
    drop(desk.next());
    let again = desk.next();
    assert_eq!(again.known(), key);
    again.stands(&[]);
    desk.hears_nothing();
    // So soon that the hub never said that it was away.
    desk.vanish();
    desk.come_back();
    let again = desk.next();
    assert_eq!(again.known(), key);
    again.answer(error(NEVER_STARTED));
    let ended = laptop.end("p2");
    assert_eq!(ended.status, Status::Failed);
    let why = ended.reason.unwrap();
    assert!(why.contains("desk has no memory of it"), "{why}");
    // By now desk may have given its name to something else.
    assert_eq!(ended.runs_on.unwrap().handle, None);
    let text = laptop.run(&["spawn", "show", "p2"]);
    let refusal = laptop.refusal(&["message", "p2", "go on"]);
    assert!(refusal.contains("nothing to continue"), "{refusal}");
    for said in [text, refusal] {
        assert!(
            !said.contains("desk/p7") && !said.contains("--continue"),
            "{said}"
        );
    }
    desk.hears_nothing();
}

/// `LatestIsHeard` and `CancelKept`.
#[test]
fn nothing_that_is_said_too_late_is_believed() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    let cancel = laptop.in_background(&["spawn", "cancel", "p2", "--json"]);
    let second = desk.next();
    assert_eq!(second.cancel(), key);
    first.answer(error("machine_draining"));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(laptop.status_of("p2"), Status::Cancelling);
    // Still owed after both of these. The daemon asks again before it is killed, so that nothing of it comes later.
    drop(second);
    let again = desk.next();
    assert_eq!(again.cancel(), key);
    laptop.kill_daemon();
    drop(again);
    let third = desk.next();
    assert_eq!(third.cancel(), key);
    third.stands(&[]);
    desk.hears_nothing();
    let mut state = ended(&laptop, "");
    (state.status, state.reason) = (Status::Cancelled, Some("cancelled".to_owned()));
    desk.ask(None, report("p2", &key, &state));
    let shown = laptop.end("p2");
    assert_eq!(shown.status, Status::Cancelled);
    for child in [asked, cancel] {
        output_of(child);
    }

    // What isn't trusted now may be later, and is no answer.
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(error("not_trusted"));
    let second = desk.next();
    assert_eq!(second.start(), key);
    // And a build that doesn't know the request never will.
    second.answer(error("unknown_operation"));
    let answer = answer_of(asked);
    assert_eq!(answer["error"]["code"], "unknown_operation", "{answer}");
    assert!(laptop.show("p3").ended);
    desk.hears_nothing();

    // One that knows no skills would leave them out, so with some it is another request.
    let with_skills = [
        &start("one", &[])[..],
        &["--skills", "a,b", "--bg", "--json"],
    ]
    .concat();
    let asked = laptop.in_background(&with_skills);
    let first = desk.next();
    let ClientRequest::RemoteStartWithSkills(start) = &first.request else {
        panic!("{:?}", first.request);
    };
    assert_eq!(start.spawn.skills, ["a", "b"]);
    first.answer(error("unknown_operation"));
    assert_eq!(answer_of(asked)["error"]["code"], "unknown_operation");
}

/// `GiveUpKept` and `GiveUpCancels`.
#[test]
fn whoever_gives_up_waits_no_longer_and_the_cancel_is_still_owed() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    assert_eq!(answer_of(asked)["handle"], "p2");
    desk.leave(&laptop);
    let cancel = laptop.in_background(&["spawn", "cancel", "p2"]);
    laptop.wait_until("p2", |it| it.status == Status::Cancelling);
    let text = laptop.run(&["spawn", "show", "p2"]);
    assert!(text.contains("spawn cancel p2 --give-up"), "{text}");
    laptop.output(&["spawn", "cancel", "p2", "--give-up"]);
    let shown = laptop.show("p2");
    assert_eq!((shown.status, shown.ended), (Status::Cancelled, true));
    assert_eq!(shown.reason.unwrap(), "given up");
    let text = laptop.run(&["spawn", "show", "p2"]);
    let expected = "It may still run there, and is cancelled once desk can be reached";
    assert!(text.contains(expected), "{text}");
    assert!(output_of(cancel).status.code().is_some());
    laptop.kill_daemon();
    laptop.show("p2");
    desk.come_back();
    let owed = desk.next();
    assert_eq!(owed.cancel(), key);
    owed.stands(&[]);
    laptop.wait_for("p2", "there.cancel_taken");
    let text = laptop.run(&["spawn", "show", "p2"]);
    assert!(!text.contains("may still run"), "{text}");
    laptop.kill_daemon();
    laptop.show("p2");
    desk.hears_nothing();
    // Its report changes nothing any more, and is taken.
    let done = desk.ask(None, report("p2", &key, &ended(&laptop, "late")));
    assert!(matches!(done, ClientResponse::Done));
    assert_eq!(laptop.status_of("p2"), Status::Cancelled);
}

/// A machine that was set back to an older copy gives a name again.
#[test]
fn a_report_of_another_start_is_taken_and_changes_nothing() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let other = Hand::start(&hub, "other", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    let state = ended(&laptop, "not this one's");
    for (from, handle, key) in [
        (&desk, "p2", "an older one"),
        (&desk, "p99", &*key),
        (&desk, "p1", &*key),
        (&other, "p2", &*key),
    ] {
        let done = from.ask(None, report(handle, key, &state));
        assert!(matches!(done, ClientResponse::Done), "{handle}: {done:?}");
    }
    assert!(!laptop.show("p2").ended);
    assert_eq!(laptop.show("p1").report, "echo: zero");
    let news = desk.ask(None, report("p2", &key, &running(&[])));
    assert!(matches!(news, ClientResponse::Done));
    assert!(!laptop.show("p2").ended);
    desk.ask(None, cancelled("nothing"));
}

/// But for those that it runs for this one, which are this one's by their names here.
#[test]
fn a_machine_tells_only_of_its_own_threads() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let id = laptop.id();
    let list = laptop.json(&["spawn", "list", "--view", "all"]);
    let of = |handle: &str, spawn: &str| {
        let mut row = list["spawns"][0].clone();
        (row["handle"], row["spawn_id"]) = (json!(handle), json!(spawn));
        row["status"] = json!("running");
        serde_json::from_value(row).unwrap()
    };
    let own = format!("{id}/p1");
    let threads = vec![
        of(&own, &own),
        of("p7", &own),
        of("p1", "p1"),
        of("aaaaaaaaaaaa/p1", "p1"),
    ];
    let list = ThreadList {
        threads,
        ..ThreadList::default()
    };
    let looks = laptop.in_background(&["live", "--global", "--refresh", "--json"]);
    desk.next().answer(ClientResponse::Threads(list));
    let live = answer_of(looks);
    let rows = live["spawns"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{live}");
    assert_eq!(rows[0]["handle"], "desk/p1");

    let mut state = laptop.show("p1");
    state.handle = own;
    let shows = laptop.in_background(&["spawn", "show", "desk/p1", "--json"]);
    desk.next().answer(ClientResponse::Thread(Box::new(state)));
    assert_eq!(answer_of(shows)["error"]["code"], "unreadable_answer");
}

/// A person's terminal does what a text says, and a program gets it as it came.
#[test]
fn a_text_from_another_machine_moves_no_terminal() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let sly = "a\u{1b}]52;c;eA==\u{7}\u{9b}2J\np9  forged";
    let mut row = laptop.json(&["spawn", "list", "--view", "all"])["spawns"][0].clone();
    (row["desc"], row["agent"]) = (json!(sly), json!(sly));
    row["status"] = json!("running");
    let list = ThreadList {
        threads: vec![serde_json::from_value(row).unwrap()],
        ..ThreadList::default()
    };
    let mut state = laptop.show("p1");
    (state.report, state.description) = (sly.to_owned(), Some(sly.to_owned()));
    let answers = [
        (
            &["live", "--global", "--refresh"][..],
            ClientResponse::Threads(list),
        ),
        (
            &["spawn", "show", "desk/p1"],
            ClientResponse::Thread(Box::new(state)),
        ),
        (
            &["spawn", "show", "desk/p1"],
            ClientResponse::Error {
                message: sly.to_owned(),
                code: None,
                how: None,
                successors: Vec::new(),
            },
        ),
    ];
    for (args, answer) in answers {
        let shown = laptop.in_background(args);
        desk.next().answer(answer.clone());
        let shown = output_of(shown);
        let text = text(&shown.stdout) + &text(&shown.stderr);
        assert!(text.contains("a]52;c;eA=="), "{text}");
        assert!(
            !text.contains(|it: char| it.is_control() && it != '\n'),
            "{text:?}"
        );
        assert!(args[0] != "live" || !text.contains("\np9"), "{text}");

        let shown = laptop.in_background(&[args, &["--json"]].concat());
        desk.next().answer(answer);
        let shown = answer_of(shown).to_string();
        let as_it_came = json!(sly.lines().next()).to_string();
        assert!(shown.contains(as_it_came.trim_matches('"')), "{shown}");
    }
}

/// What it was told while the connection was cut it hears of by asking, and whatever came before that counts for nothing.
#[test]
fn a_request_that_opens_while_the_connection_is_cut_reaches_whoever_waits() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    desk.hears_looks();
    let waits = laptop.in_background(&["spawn", "wait", "p2", "--json"]);
    // Once to know what to wait for, and once to wait for it.
    for _ in 0..2 {
        let looks = desk.next();
        assert!(matches!(looks.request, ClientRequest::Show { .. }));
        looks.stands(&[]);
    }
    desk.vanish();
    // It never got the news that p7 asks for something.
    desk.come_back();
    let known = desk.next();
    assert_eq!(known.known(), key);
    known.stands(&["ask-1"]);
    let output = output_of(waits);
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    let waited: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        (&waited["wait"], &waited["permissions"][0]["id"]),
        (&json!("permission"), &json!("ask-1"))
    );
    let row = || laptop.json(&["spawn", "list"])["spawns"][0].clone();
    assert_eq!(row()["waiting_permission"], true, "{}", row());

    // An answer that is taken counts at once, though a list from before it still comes.
    let live = laptop.in_background(&["live", "--refresh", "--json"]);
    let list = desk.next();
    let allow = ClientRequest::Answer {
        handle: "p2".to_owned(),
        request_id: "ask-1".to_owned(),
        allow: true,
        message: None,
    };
    let sent = std::thread::scope(|scope| {
        let sent = scope.spawn(|| laptop.ask(Claim::Owner, None, allow));
        desk.next().done();
        sent.join().unwrap()
    });
    assert!(matches!(sent, ClientResponse::Done), "{sent:?}");
    let mut old = row();
    (old["handle"], old["spawn_id"]) = (json!("p7"), json!("p7"));
    (old["waiting_permission"], old["machine"]) = (json!(true), Value::Null);
    list.answer(ClientResponse::Threads(ThreadList {
        threads: vec![serde_json::from_value(old).unwrap()],
        ..ThreadList::default()
    }));
    let live = answer_of(live);
    assert_eq!(live["spawns"].as_array().unwrap().len(), 1, "{live}");
    assert_eq!(live["spawns"][0]["waiting_permission"], false, "{live}");
}

/// `ToldKept`.
#[test]
fn a_wait_says_once_that_the_machine_cannot_be_reached() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let project = laptop.work.path().join("meridian.toml");
    let config = "[project]\nid = \"both\"\n[timeouts]\nremote_unreachable_seconds = 1\n";
    std::fs::write(project, config).unwrap();
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    desk.leave(&laptop);
    // Nobody waits by the time that it is to be told, so whoever comes next is.
    std::thread::sleep(Duration::from_secs(2));
    let waited = laptop.json(&["spawn", "wait", "p2"]);
    assert_eq!(
        (&waited["wait"], &waited["ended"]),
        (&json!("unreachable"), &json!(false))
    );
    // The hub is started again so that it misses desk, and on a slow machine that takes longer than the wait's one second.
    let why = &waited["runs_on"]["silence"]["code"];
    assert!(
        why == "machine_offline" || why == "hub_not_connected",
        "{why}"
    );
    let table = laptop.run(&["spawn", "list"]);
    for words in [
        "can't be reached, was ",
        "Note: desk isn't connected to the hub",
    ] {
        assert!(table.contains(words), "{table}");
    }
    // It waits on, through another daemon too.
    let mut waits = laptop.in_background(&["spawn", "wait", "p2"]);
    std::thread::sleep(Duration::from_secs(2));
    laptop.kill_daemon();
    std::thread::sleep(Duration::from_secs(2));
    assert!(waits.try_wait().unwrap().is_none());
    assert_eq!(
        count(&laptop.said("p2"), "there.told"),
        1,
        "{}",
        laptop.said("p2")
    );
    desk.come_back();
    // A machine that has only just come back knows of its report first.
    until("the report", || {
        let sent = desk.send(
            None,
            Who::Owner,
            report("p2", &key, &ended(&laptop, "done")),
        );
        matches!(sent.recv_timeout(LIMIT), Ok(Some(ClientResponse::Done)))
    });
    let output = output_of(waits);
    assert!(text(&output.stdout).contains("done"), "{output:?}");
}

/// What isn't asked for twice, nobody here says was done.
#[test]
fn a_message_that_is_cut_off_may_have_arrived() {
    let hub = hub();
    let laptop = real(&hub, "laptop");
    let desk = Hand::start(&hub, "desk", &laptop);
    let asked = laptop.asks_desk();
    let first = desk.next();
    let key = first.start();
    first.answer(accepted());
    answer_of(asked);
    // By either name it is this machine's own, and desk is told the key of its start.
    for name in ["p2", "desk/p7"] {
        let sent = laptop.in_background(&["message", name, "more", "--json"]);
        let heard = desk.next();
        let ClientRequest::Message {
            handle, text, env, ..
        } = &heard.request
        else {
            panic!("{:?}", heard.request);
        };
        assert_eq!(
            (handle.as_str(), text.as_str(), env.len()),
            (key.as_str(), "more", 0)
        );
        drop(heard);
        assert_eq!(answer_of(sent)["error"]["code"], "outcome_unknown");
    }
    let sent = laptop.in_background(&["message", "p2", "more", "--json"]);
    desk.next().answer(accepted());
    assert_eq!(answer_of(sent)["handle"], "p2");
}
