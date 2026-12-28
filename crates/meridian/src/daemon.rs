//! The one daemon of a home. It alone writes threads' journals, and learns what CLIs do only from
//! their shims' logs. All of it runs on one thread, so what has no `await` in it can't interleave.

mod hub_files;
mod hub_problems;
mod hub_requests;
mod hub_trust;
mod index;
mod link;
mod peers;
mod process;
mod requests;
mod room;
pub mod state;
mod thread;

use crate::ShimLock;
use crate::config::schema::HubConfig;
use crate::config::snapshot::ConfigStore;
use crate::image::Image;
use crate::limits::Origin;
use crate::platform::{self, ServerStream, private_directory};
use crate::service;
use crate::transport::{Connection, DaemonKey, HOME_VARIABLE, Home, Listener, error};
use crate::wire::{ClientResponse, Opening};
use index::{Found, Index};
use link::Link;
use state::{Fact, ProcessState, State};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;
use thread::Thread;
use tokio::sync::{Mutex, Notify};
use tokio::task::{LocalSet, spawn_local, yield_now};
use tokio::time::{interval, sleep};

type Shared = Rc<RefCell<Thread>>;

/// Of everything under `state/`.
const STATE_VERSION: u32 = 1;

/// Every thread is in one project until projects are resolved.
const PROJECT: &str = "default";

struct Daemon {
    home: Home,
    key: DaemonKey,
    /// The program shims are started from, and start a daemon from in turn.
    image: Image,
    /// It runs as the home's service.
    supervised: bool,
    /// Shims not yet given their launch, which only this daemon has.
    starting: Cell<usize>,
    index: Rc<Index>,
    /// The open ones, and any other that someone is looking at.
    threads: RefCell<HashMap<String, Shared>>,
    last_spawn: Cell<u64>,
    last_chat: Cell<u64>,
    /// Held by whoever reads a piece of a log, until everyone else has had a turn.
    reading: Mutex<()>,
    /// Something [`follow_up`](Self::follow_up) should have written couldn't be.
    unwritten: Cell<bool>,
    stop: Notify,
    config: RefCell<ConfigStore>,
    link: Link,
}

/// How often to look whether an install has replaced this program, and to try again what couldn't be
/// written.
const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// Why a daemon left.
enum Left {
    /// It was asked to.
    Told,
    /// Its program was replaced, or the system ended it.
    ForTheNext,
}

/// Runs until it is told to stop, or its program is replaced: the next one is then started from the
/// new one. Its shims run on.
pub fn run(home: Home) -> io::Result<()> {
    match ShimLock::try_acquire(&home.run("daemon.lock"))? {
        Some(lock) => hold(home, lock, false).map(drop),
        None => Ok(()),
    }
}

/// The daemon of the home's service. Success means that it isn't wanted until something needs it, and
/// anything else that the system starts it again: the unit, the plist and the task's loop say so.
pub fn run_as_service() -> io::Result<ExitCode> {
    /// `EX_TEMPFAIL`.
    const START_AGAIN: u8 = 75;
    const PAUSE: Duration = Duration::from_millis(250);
    let root = std::env::var_os(HOME_VARIABLE).unwrap_or_default();
    // Another one may hold the lock: one that was started before the service was there, or could be.
    loop {
        let Some(home) = service::wanted(Path::new(&root)) else {
            return Ok(ExitCode::SUCCESS);
        };
        if let Some(lock) = ShimLock::try_acquire(&home.run("daemon.lock"))? {
            return Ok(match hold(home, lock, true)? {
                Left::Told => ExitCode::SUCCESS,
                Left::ForTheNext => START_AGAIN.into(),
            });
        }
        let ask = service::ask_to_stop(&home, Origin::owner());
        // It fails while that one is still starting.
        let _ = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(ask);
        std::thread::sleep(PAUSE);
    }
}

fn hold(home: Home, _lock: ShimLock, supervised: bool) -> io::Result<Left> {
    if let Err(error) = platform::raise_file_limit() {
        eprintln!("can't raise the limit on open files: {error}");
    }
    let state = home.root.join("state");
    private_directory(&state)?;
    check_version(&state)?;
    let image = Image::own(&home)?;
    fs::create_dir_all(home.launchers())?;
    platform::link_program(&image.path, &home.launchers(), "meridian")?;
    let (index, empty) = Index::open(&state)?;
    let index = Rc::new(index);
    let daemon = Rc::new(Daemon {
        key: DaemonKey::load(&home)?,
        image,
        supervised,
        starting: Cell::new(0),
        index: index.clone(),
        threads: RefCell::default(),
        last_spawn: Cell::new(0),
        last_chat: Cell::new(0),
        reading: Mutex::default(),
        unwritten: Cell::new(false),
        stop: Notify::new(),
        config: RefCell::new(ConfigStore::new(&home.root)),
        link: Link::new()?,
        home,
    });
    if empty {
        daemon.index_everything()?;
    }
    index.ready()?;
    daemon.last_spawn.set(index.last_number('p')?);
    daemon.last_chat.set(index.last_number('c')?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        // Shims being started, and dead ones cleaned up after. Looking up the hub's name can hang for half a
        // minute, and is given up before that, so up to three may be at it.
        .max_blocking_threads(8)
        .build()?;
    let result = LocalSet::new().block_on(&runtime, daemon.serve());
    runtime.shutdown_timeout(Duration::from_secs(1));
    let left = result?;
    index.mark_stopped()?;
    Ok(left)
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
    async fn serve(self: Rc<Self>) -> io::Result<Left> {
        let mut terminated = platform::Termination::new()?;
        self.recover()?;
        // Before anyone can ask how it stands with the hub.
        if let Err(error) = self.reload_config() {
            eprintln!("{error}");
        }
        self.follow_hub();
        let mut listener = Listener::bind(&self.home.root, &self.home.id)?;
        let mut look = interval(LOOK_AGAIN);
        let mut hub_changes = self.config.borrow().subscribe_hub();
        let left = loop {
            tokio::select! {
                Ok(()) = hub_changes.changed() => self.follow_hub(),
                accepted = listener.accept() => match accepted {
                    // Whoever it is finds the next daemon and asks that.
                    Ok(_) if self.image.is_replaced() => break Left::ForTheNext,
                    Ok(stream) => {
                        let daemon = self.clone();
                        spawn_local(async move {
                            // It fails when the other side breaks off, or is a shim that isn't let in.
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
                        break Left::ForTheNext;
                    }
                    if self.unwritten.get() {
                        self.follow_up();
                        self.forget_closed();
                    }
                    if self.config.borrow().check_changed(None)
                        && let Err(error) = self.reload_config()
                    {
                        eprintln!("{error}");
                    }
                }
                () = self.stop.notified() => break Left::Told,
                () = terminated.asked() => break Left::ForTheNext,
            }
        };
        drop(listener);
        while self.starting.get() > 0 {
            sleep(Duration::from_millis(5)).await;
        }
        Ok(left)
    }

    /// What `[hub]` says now. A mistake anywhere in the file is an error, and what was read before stays in use.
    fn reload_config(&self) -> io::Result<HubConfig> {
        let mut config = self.config.borrow_mut();
        let read = config.reload(None);
        read.map_err(|why| error(io::ErrorKind::InvalidData, why.to_string()))?;
        let read = config.current(None).expect("it was just read");
        Ok(read.user_config.hub.clone())
    }

    async fn answer(self: Rc<Self>, mut connection: Connection<ServerStream>) -> io::Result<()> {
        match connection.receive().await {
            Ok(Some(Opening::Client(hello))) => self.serve_client(connection, *hello).await,
            Ok(Some(Opening::Shim(hello))) => self.serve_shim(connection, hello).await,
            Ok(None) => Ok(()),
            // Perhaps an operation from a newer build.
            Err(error) => connection.send(&refusal(&error)).await,
        }
    }

    fn unread_thread(&self, project: &str, handle: String) -> Thread {
        let directory = self.home.root.join("state").join("projects").join(project);
        Thread::new(&directory, project, handle, self.index.clone())
    }

    fn next_thread(&self, project: &str, prefix: char) -> Thread {
        let last = match prefix {
            'p' => &self.last_spawn,
            'c' => &self.last_chat,
            other => panic!("unexpected thread handle prefix: {other}"),
        };
        // The index may have lost sight of one.
        let mut next = last.get() + 1;
        loop {
            let thread = self.unread_thread(project, format!("{prefix}{next}"));
            if !thread.is_on_disk() {
                last.set(next);
                return thread;
            }
            next += 1;
        }
    }

    fn index_everything(&self) -> io::Result<()> {
        let projects = self.home.root.join("state").join("projects");
        for project in names_in(&projects)? {
            for handle in names_in(&projects.join(&project).join("threads"))? {
                if handle.starts_with('.') {
                    continue;
                }
                if let Err(error) = self.unread_thread(&project, handle.clone()).load(0) {
                    eprintln!("{error}");
                    // So that its handle stays taken, and whoever asks for it is told.
                    self.index.add_unreadable(&handle, &project)?;
                }
            }
        }
        Ok(())
    }

    fn load(&self, found: &Found) -> io::Result<Option<Shared>> {
        let thread = self.unread_thread(&found.project, found.handle.clone());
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

    /// Reads only the journals of threads that a killed or stopped daemon left open. What their logs
    /// have gained since is read once clients are answered.
    fn recover(self: &Rc<Self>) -> io::Result<()> {
        for found in self.index.open_threads()? {
            if let Err(error) = self.load(&found) {
                eprintln!("{error}");
            }
        }
        // Cancels first, before anyone is answered.
        let threads = self.in_memory();
        for thread in &threads {
            let covers = thread.borrow().state.cancel.clone();
            self.mark_cancelled(&covers.unwrap_or_default());
        }
        for thread in threads {
            let running: Vec<_> = {
                let state = &thread.borrow().state;
                let about = |it: &ProcessState| (it.proc_num, it.is_tui(), it.has_server());
                state.running().map(about).collect()
            };
            for (proc_num, is_tui, has_server) in running {
                if is_tui {
                    thread.borrow_mut().behind |= has_server;
                    spawn_local(self.clone().supervise_chat(thread.clone(), proc_num, None));
                } else {
                    thread.borrow_mut().behind = true;
                    spawn_local(self.clone().supervise(thread.clone(), proc_num, None));
                }
            }
        }
        self.follow_up();
        self.forget_closed();
        Ok(())
    }

    /// For each thread that waits for reports, the running spawns they come from.
    fn waits(&self) -> HashMap<String, Vec<String>> {
        let mut waits: HashMap<_, Vec<_>> = HashMap::new();
        for thread in self.threads.borrow().values() {
            let thread = thread.borrow();
            for asker in thread
                .state
                .open_assignment()
                .into_iter()
                .flat_map(State::owed_to)
            {
                let holding = waits.entry(asker.to_owned()).or_default();
                if !holding.contains(&thread.handle) {
                    holding.push(thread.handle.clone());
                }
            }
        }
        waits.values_mut().for_each(|holding| holding.sort());
        waits
    }

    /// The running spawns whose reports a thread waits for.
    fn holding(&self, handle: &str) -> Vec<String> {
        self.waits().remove(handle).unwrap_or_default()
    }

    /// End every assignment that nothing keeps open, then complete every cancel whose CLIs are gone. Called
    /// after any change. It goes by how things stand, not by what changed, so the next call also does
    /// what an earlier one couldn't write.
    fn follow_up(&self) {
        let failed = Cell::new(false);
        let record = |thread: &mut Thread, fact| {
            let written = thread.record(vec![fact]);
            if let Err(error) = &written {
                failed.set(true);
                if !self.unwritten.get() {
                    eprintln!("can't write {}'s journal: {error}", thread.handle);
                }
            }
            written.is_ok()
        };
        // The end of one may be what another waits for.
        let mut more = true;
        while std::mem::take(&mut more) {
            let mut waits = self.waits();
            for thread in self.in_memory() {
                let mut thread = thread.borrow_mut();
                if thread.behind {
                    continue;
                }
                let running = waits.remove(&thread.handle).unwrap_or_default();
                if let Some((outcome, reason)) = thread.state.ending(&running) {
                    let ended = Fact::AssignmentEnded {
                        outcome,
                        reason,
                        running,
                    };
                    more |= record(&mut thread, ended);
                }
            }
        }
        for thread in self.in_memory() {
            let covers = thread.borrow().state.cancel.clone();
            if covers.is_some_and(|covers| !covers.iter().any(|it| self.runs(it))) {
                record(&mut thread.borrow_mut(), Fact::CancelCompleted);
            }
        }
        self.unwritten.set(failed.get());
    }

    fn runs(&self, (handle, proc_num): &(String, u32)) -> bool {
        self.threads.borrow().get(handle).is_some_and(|thread| {
            let process = &thread.borrow().state.process;
            process.proc_num == *proc_num && process.ended.is_none()
        })
    }

    /// Take in a piece of what its logs gained and, once there is no more, what follows from it.
    async fn take_in(&self, thread: &Shared) -> io::Result<()> {
        let _reading = self.reading.lock().await;
        thread
            .borrow_mut()
            .read_logs(&|thread, proc_num, native_id, shown| {
                let visited = self.visit(thread, proc_num, native_id, shown);
                visited.map(|(_, facts)| facts)
            })?;
        if thread.borrow().behind {
            yield_now().await;
            return Ok(());
        }
        self.follow_up();
        Ok(())
    }

    /// From here on nothing more is started or sent for these processes.
    fn mark_cancelled(&self, covers: &[(String, u32)]) {
        for (handle, proc_num) in covers {
            let Some(thread) = self.threads.borrow().get(handle).cloned() else {
                continue;
            };
            let mut thread = thread.borrow_mut();
            if thread.state.process.proc_num == *proc_num && thread.state.process.ended.is_none() {
                thread.state.process.cancelling = true;
                // One whose CLI was never let start is simply given up.
                if !thread.state.process.authorized {
                    thread.given_up.insert(*proc_num);
                }
                thread.wake();
            }
        }
    }

    /// The programs that have this conversation open, by the thread that each was started for: a TUI while
    /// it shows it, and a spawn's CLI.
    fn open_in(&self, handle: &str) -> Vec<String> {
        let mut open_in = Vec::new();
        for thread in self.threads.borrow().values() {
            let thread = thread.borrow();
            for process in thread.state.running() {
                let shown = process.shown.as_ref().map(|it| &it.thread);
                if shown.unwrap_or(&thread.handle) == handle {
                    open_in.push(thread.handle.clone());
                }
            }
        }
        open_in.sort();
        open_in
    }

    /// The thread whose TUI has gone on elsewhere while this conversation still works in it.
    fn working_in(&self, handle: &str) -> Option<String> {
        let threads = self.threads.borrow();
        let works = |process: &ProcessState| {
            let mut held = process.held.iter();
            held.any(|it| it.thread == handle && process.active.contains(&it.native_id))
        };
        let mut threads = threads.values().map(|it| it.borrow());
        let found = threads.find(|it| it.state.running().any(works));
        found.map(|it| it.handle.clone())
    }

    /// The threads whose programs have a conversation open that this one is, or that its own TUI shows.
    fn conflicts(&self, handle: &str) -> Vec<String> {
        let thread = self.threads.borrow().get(handle).cloned();
        let mut conversations = vec![handle.to_owned()];
        if let Some(thread) = thread {
            let thread = thread.borrow();
            let shown = thread.state.running().filter_map(|it| it.shown.as_ref());
            conversations.extend(shown.map(|it| it.thread.clone()));
        }
        conversations.sort();
        conversations.dedup();
        let mut others = Vec::new();
        for conversation in conversations {
            let mut open_in = self.open_in(&conversation);
            if open_in.len() > 1 {
                if let Some(own) = open_in.iter().position(|it| it == handle) {
                    open_in.remove(own);
                }
                others.append(&mut open_in);
            }
        }
        others.sort();
        others.dedup();
        others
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
