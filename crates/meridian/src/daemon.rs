//! The one daemon of a home. It alone writes threads' journals, and learns what CLIs do only from
//! their workers' logs. All of it runs on one thread, so what has no `await` in it can't interleave.

mod index;
mod process;
mod requests;
mod state;
mod thread;

use crate::WorkerLock;
use crate::image::Image;
use crate::limits::refused;
use crate::platform::{self, ServerStream, private_directory};
use crate::transport::{Connection, DaemonKey, Home, Listener, error};
use crate::wire::{ClientResponse, Opening};
use index::{Found, Index};
use state::{Fact, ProcessEnd, State};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use thread::Thread;
use tokio::sync::Notify;
use tokio::task::{LocalSet, spawn_local};
use tokio::time::{interval, sleep};

type Shared = Rc<RefCell<Thread>>;

/// Of everything under `state/`.
const STATE_VERSION: u32 = 1;

/// Every thread is in one project until projects are resolved.
const PROJECT: &str = "default";

struct Daemon {
    home: Home,
    key: DaemonKey,
    /// The program workers are started from, and start a daemon from in turn.
    image: Image,
    /// Workers not yet given their launch, which only this daemon has.
    starting: Cell<usize>,
    index: Rc<Index>,
    /// The open ones, and any other that someone is looking at.
    threads: RefCell<HashMap<String, Shared>>,
    last_number: Cell<u64>,
    stop: Notify,
}

/// How often to look whether an install has replaced this program.
const LOOK_FOR_UPGRADE: Duration = Duration::from_secs(5);

/// Runs until it is told to stop, or its program is replaced: the next one is then started from the
/// new one. Its workers run on.
pub fn run(home: Home) -> io::Result<()> {
    let Some(_lock) = WorkerLock::try_acquire(&home.run("daemon.lock"))? else {
        return Ok(());
    };
    let state = home.root.join("state");
    private_directory(&state)?;
    check_version(&state)?;
    let image = Image::own(&home)?;
    fs::create_dir_all(home.shims())?;
    platform::link_program(&image.path, &home.shims(), "meridian")?;
    let (index, empty) = Index::open(&state)?;
    let index = Rc::new(index);
    let daemon = Rc::new(Daemon {
        key: DaemonKey::load(&home)?,
        image,
        starting: Cell::new(0),
        index: index.clone(),
        threads: RefCell::default(),
        last_number: Cell::new(0),
        stop: Notify::new(),
        home,
    });
    if empty {
        daemon.index_everything()?;
    }
    index.ready()?;
    daemon.last_number.set(index.last_number()?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        // Workers being started, and dead ones cleaned up after.
        .max_blocking_threads(4)
        .build()?;
    let result = LocalSet::new().block_on(&runtime, daemon.serve());
    runtime.shutdown_timeout(Duration::from_secs(1));
    result.and_then(|()| index.mark_stopped())
}

fn check_version(state: &Path) -> io::Result<()> {
    let path = state.join("state-version");
    match fs::read_to_string(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            thread::write_whole(state, "state-version", STATE_VERSION.to_string().as_bytes())
        }
        found => match found?.trim().parse::<u32>() {
            Ok(..=STATE_VERSION) => Ok(()),
            _ => {
                let problem = format!("{} was written by a newer Meridian", state.display());
                Err(error(io::ErrorKind::Unsupported, problem))
            }
        },
    }
}

impl Daemon {
    async fn serve(self: Rc<Self>) -> io::Result<()> {
        self.recover()?;
        let mut listener = Listener::bind(&self.home.root, &self.home.id)?;
        let mut look = interval(LOOK_FOR_UPGRADE);
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    // Whoever it is finds the next daemon and asks that.
                    Ok(_) if self.image.is_replaced() => break,
                    Ok(stream) => {
                        let daemon = self.clone();
                        spawn_local(async move {
                            // It fails when the other side breaks off, or is a worker that isn't let in.
                            let _ = daemon.clone().answer(Connection::new(stream)).await;
                            daemon.forget_closed();
                        });
                    }
                    Err(error) => {
                        eprintln!("can't accept a connection: {error}");
                        sleep(Duration::from_millis(100)).await;
                    }
                },
                _ = look.tick() => {
                    if self.image.is_replaced() {
                        break;
                    }
                }
                () = self.stop.notified() => break,
            }
        }
        drop(listener);
        while self.starting.get() > 0 {
            sleep(Duration::from_millis(5)).await;
        }
        Ok(())
    }

    async fn answer(self: Rc<Self>, mut connection: Connection<ServerStream>) -> io::Result<()> {
        match connection.receive().await {
            Ok(Some(Opening::Client(hello))) => self.serve_client(connection, *hello).await,
            Ok(Some(Opening::Worker(hello))) => self.serve_worker(connection, hello).await,
            Ok(None) => Ok(()),
            // Perhaps an operation from a newer build.
            Err(error) => connection.send(&refusal(&error)).await,
        }
    }

    fn unread_thread(&self, project: &str, number: u64) -> Thread {
        let directory = self.home.root.join("state").join("projects").join(project);
        Thread::new(&directory, project, number, self.index.clone())
    }

    fn index_everything(&self) -> io::Result<()> {
        let projects = self.home.root.join("state").join("projects");
        for project in names_in(&projects)? {
            for handle in names_in(&projects.join(&project).join("threads"))? {
                let number = handle.strip_prefix('p').and_then(|it| it.parse().ok());
                let Some(number) = number else { continue };
                if let Err(error) = self.unread_thread(&project, number).load(0) {
                    eprintln!("can't read {handle}: {error}");
                }
            }
        }
        Ok(())
    }

    fn load(&self, found: &Found) -> io::Result<Option<Shared>> {
        let number = found.handle.trim_start_matches('p').parse();
        let number = number.map_err(io::Error::other)?;
        let thread = self.unread_thread(&found.project, number);
        let thread = thread.load(found.offset)?;
        Ok(thread.map(|thread| self.add(thread)))
    }

    fn add(&self, thread: Thread) -> Shared {
        let handle = thread.handle.clone();
        let thread = Rc::new(RefCell::new(thread));
        self.threads.borrow_mut().insert(handle, thread.clone());
        thread
    }

    fn thread(&self, handle: &str) -> io::Result<Shared> {
        if let Some(thread) = self.threads.borrow().get(handle) {
            return Ok(thread.clone());
        }
        let found = self.index.find(handle)?;
        let thread = found.map(|found| self.load(&found)).transpose()?.flatten();
        thread.ok_or_else(|| error(io::ErrorKind::NotFound, format!("no thread {handle}")))
    }

    fn in_memory(&self) -> Vec<Shared> {
        self.threads.borrow().values().cloned().collect()
    }

    /// Never while someone holds it: a second copy would write the same journal.
    fn forget_closed(&self) {
        let mut threads = self.threads.borrow_mut();
        threads.retain(|_, it| Rc::strong_count(it) > 1 || it.borrow().state.is_open());
    }

    /// Reads only the threads that a killed or stopped daemon left open.
    fn recover(self: &Rc<Self>) -> io::Result<()> {
        for found in self.index.open_threads()? {
            let loaded = self.load(&found).and_then(|thread| match thread {
                Some(thread) => thread.borrow_mut().catch_up(),
                None => Ok(()),
            });
            if let Err(error) = loaded {
                eprintln!("can't read {}: {error}", found.handle);
            }
        }
        // Cancels first, before anyone is answered.
        let threads = self.in_memory();
        for thread in &threads {
            let covers = thread.borrow().state.cancel.clone();
            self.mark_cancelled(&covers.unwrap_or_default());
        }
        for thread in threads {
            let end = thread.borrow().state.ended.clone();
            match end {
                None => drop(spawn_local(self.clone().supervise(thread.clone(), None))),
                Some(end) if end.unread && !thread.borrow().state.unreadable => {
                    let end = ProcessEnd {
                        unread: false,
                        ..end
                    };
                    thread.borrow_mut().end_process(end)?;
                }
                Some(_) => {}
            }
            self.review(&thread)?;
        }
        self.complete_cancels()?;
        self.forget_closed();
        Ok(())
    }

    /// The running spawns whose reports a thread waits for. One that only a newer Meridian can read
    /// holds nobody up.
    fn holding(&self, handle: &str) -> Vec<String> {
        let mut holding = Vec::new();
        for thread in self.threads.borrow().values() {
            let thread = thread.borrow();
            let prompt = thread.state.open_prompt();
            let holds = prompt.is_some_and(|it| State::owed_to(it).any(|to| to == handle));
            if holds && !thread.state.unreadable {
                holding.push(thread.handle.clone());
            }
        }
        holding.sort();
        holding
    }

    /// End its prompt if nothing keeps that open, and then those that waited for its report.
    fn review(&self, thread: &Shared) -> io::Result<()> {
        let handle = thread.borrow().handle.clone();
        let holding = self.holding(&handle);
        let mut askers = Vec::new();
        {
            let mut thread = thread.borrow_mut();
            let Some(prompt) = thread.state.open_prompt() else {
                return Ok(());
            };
            let ending = thread.state.ending(&holding);
            if ending.is_some() || thread.state.unreadable {
                askers.extend(State::owed_to(prompt).map(str::to_owned));
            }
            if let Some((outcome, reason)) = ending {
                thread.record(vec![Fact::PromptEnded {
                    outcome,
                    reason,
                    running: holding,
                }])?;
            }
        }
        for asker in askers {
            let asker = self.threads.borrow().get(&asker).cloned();
            asker.map_or(Ok(()), |asker| self.review(&asker))?;
        }
        Ok(())
    }

    /// Take in what its log gained, and what follows from that.
    fn take_in(&self, thread: &Shared) -> io::Result<()> {
        thread.borrow_mut().read_log()?;
        self.review(thread)
    }

    /// From here on nothing more is started or sent for these processes.
    fn mark_cancelled(&self, covers: &[(String, u32)]) {
        for (handle, proc_num) in covers {
            let Some(thread) = self.threads.borrow().get(handle).cloned() else {
                continue;
            };
            let mut thread = thread.borrow_mut();
            if thread.state.proc_num == *proc_num && thread.state.ended.is_none() {
                thread.state.cancelling = true;
                // One whose CLI was never let start is simply given up.
                thread.given_up |= thread.state.authorized.is_none();
                thread.wake();
            }
        }
    }

    /// A cancel is complete once every CLI it covers is proved gone.
    fn complete_cancels(&self) -> io::Result<()> {
        for thread in self.in_memory() {
            let Some(covers) = thread.borrow().state.cancel.clone() else {
                continue;
            };
            let runs = |(handle, proc_num): &(String, u32)| {
                let covered = self.threads.borrow().get(handle).cloned();
                covered.is_some_and(|covered| {
                    let covered = &covered.borrow().state;
                    covered.proc_num == *proc_num && covered.ended.is_none()
                })
            };
            if !covers.iter().any(runs) {
                thread.borrow_mut().record(vec![Fact::CancelCompleted])?;
            }
        }
        Ok(())
    }

    /// Whether `handle` is a spawn of `above`, at any depth.
    fn is_below(&self, handle: &str, above: &str) -> io::Result<bool> {
        let mut at = handle.to_owned();
        loop {
            let known = self.threads.borrow().get(&at).cloned();
            let parent = match known {
                Some(thread) => thread.borrow().state.parent.clone(),
                None => self.index.parent(&at)?,
            };
            match parent {
                None => return Ok(false),
                Some(parent) if parent == above => return Ok(true),
                Some(parent) => at = parent,
            }
        }
    }
}

fn names_in(directory: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let name = |entry: io::Result<fs::DirEntry>| entry.map(|it| it.file_name().into_string().ok());
    let names: io::Result<Vec<_>> = entries.map(name).collect();
    Ok(names?.into_iter().flatten().collect())
}

fn refusal(error: &io::Error) -> ClientResponse {
    ClientResponse::Error {
        message: error.to_string(),
    }
}

fn runs_an_older_build() -> io::Error {
    refused(
        "this spawn runs an older Meridian, which can't do that. It can be cancelled, or continued once it has ended",
    )
}
