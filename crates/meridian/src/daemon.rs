//! The one daemon of a home. It alone writes threads' journals, and learns what CLIs do only from
//! their shims' logs. All of it runs on one thread, so what has no `await` in it can't interleave.

mod callers;
mod context;
mod converse;
mod courier;
mod forward;
mod guests;
mod heard;
mod hub_files;
mod hub_problems;
mod hub_requests;
mod hub_trust;
mod index;
mod launch;
mod link;
mod live;
mod peers;
mod place;
mod process;
mod remote;
mod requests;
mod room;
mod run_for;
mod run_there;
mod settings;
mod silence;
pub mod state;
mod thread;
mod views;

use crate::ShimLock;
use crate::config::snapshot::ConfigStore;
use crate::image::Image;
use crate::limits::Origin;
use crate::platform::{self, ServerStream, client_pid, private_directory};
use crate::service;
use crate::transport::{
    Connection, DaemonKey, HOME_VARIABLE, Home, Listener, error, replace_private,
};
use crate::wire::{ClientRequest, ClientResponse, Opening, Refusal};
use forward::Route;
use guests::{Guests, MOST_STARTING_FOR_ALL};
use heard::Others;
use index::{Found, Index};
use link::Link;
use remote::Via;
use silence::Unmet;
use state::{Debt, Fact, ProcessState, State};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;
use thread::Thread;
use tokio::sync::{Mutex, Notify};
use tokio::task::{LocalSet, spawn_local, yield_now};
use tokio::time::{Instant, interval, sleep};

type Shared = Rc<RefCell<Thread>>;

/// Of everything under `state/`.
const STATE_VERSION: u32 = 1;

/// Of a thread outside of any project.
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
    config: RefCell<ConfigStore>,
    /// The open ones, and any other that someone is looking at.
    threads: RefCell<HashMap<String, Shared>>,
    last_spawn: Cell<u64>,
    last_chat: Cell<u64>,
    /// See [`ThreadState::sequence`](crate::wire::ThreadState::sequence).
    last_told: Cell<u64>,
    /// Held by whoever reads a piece of a log, until everyone else has had a turn.
    reading: Mutex<()>,
    /// Something [`follow_up`](Self::follow_up) should have written couldn't be.
    unwritten: Cell<bool>,
    stop: Notify,
    link: Link,
    guests: Guests,
    others: Others,
    unmet: Unmet,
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

/// Writes a line to stderr without panicking if the log file is full or closed.
pub(crate) fn log_error(args: std::fmt::Arguments<'_>) {
    let _ = io::Write::write_fmt(&mut io::stderr(), format_args!("{args}\n"));
}

macro_rules! daemon_log {
    ($($arg:tt)*) => {
        $crate::daemon::log_error(format_args!($($arg)*))
    };
}
pub(crate) use daemon_log;

/// Runs until it is told to stop, or its program is replaced: the next one is then started from the
/// new one. Its shims run on.
pub fn run(home: Home) -> io::Result<()> {
    const LIMIT: Duration = Duration::from_secs(5);
    let begun = Instant::now();
    // The last one may still hold the lock while it leaves, and a client that looks holds it for an instant. This one
    // isn't needed where another answers.
    loop {
        if let Some(lock) = ShimLock::try_acquire(&home.run("daemon.lock"))? {
            return hold(home, lock, false).map(drop);
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        if runtime.block_on(home.connect()).is_ok() || begun.elapsed() > LIMIT {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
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
        daemon_log!("can't raise the limit on open files: {error}");
    }
    let state = home.root.join("state");
    private_directory(&state, &home.root)?;
    check_version(&state)?;
    let image = Image::own(&home)?;
    fs::create_dir_all(home.launchers())?;
    platform::link_program(&image.path, &home.launchers(), "meridian")?;
    let (index, empty) = Index::open(&state)?;
    let index = Rc::new(index);
    if empty {
        index_everything(&home, &index)?;
    }
    index.ready()?;
    if let Err(error) = index::delete_older(&state) {
        daemon_log!("can't delete the index of an older version: {error}");
    }
    let mut config = ConfigStore::new(&home.root);
    if let Err(problem) = config.reload(None) {
        daemon_log!("the user's configuration can't be used: {problem}");
    }
    let open = index.open_threads()?.into_iter().map(|it| it.handle);
    let daemon = Rc::new(Daemon {
        key: DaemonKey::load(&home, &open.collect::<Vec<_>>())?,
        image,
        supervised,
        starting: Cell::new(0),
        index: index.clone(),
        config: RefCell::new(config),
        threads: RefCell::default(),
        last_spawn: Cell::new(index.last_number('p')?),
        last_chat: Cell::new(index.last_number('c')?),
        last_told: Cell::default(),
        reading: Mutex::default(),
        unwritten: Cell::new(false),
        stop: Notify::new(),
        link: Link::new()?,
        guests: Guests::default(),
        others: Others::default(),
        unmet: Unmet::default(),
        home,
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        // Shims being started, dead ones cleaned up after, and Mars, which may take seconds. Looking up the hub's
        // name can hang for half a minute, and is given up before that, so up to three may be at it. What other machines
        // wait for has threads besides these.
        .max_blocking_threads(16 + MOST_STARTING_FOR_ALL)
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
            replace_private(&path, STATE_VERSION.to_string().as_bytes())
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
        let mut hub_changes = self.subscribe_hub();
        self.follow_hub();
        let mut listener = Listener::bind(&self.home.root, &self.home.id)?;
        let mut look = interval(LOOK_AGAIN);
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
                        daemon_log!("can't accept a connection: {error}");
                        sleep(Duration::from_millis(100)).await;
                    }
                },
                _ = look.tick() => {
                    if self.image.is_replaced() {
                        break Left::ForTheNext;
                    }
                    self.refresh_configuration();
                    if self.unwritten.get() {
                        self.follow_up();
                        self.forget_closed();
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

    async fn answer(self: Rc<Self>, mut connection: Connection<ServerStream>) -> io::Result<()> {
        match connection.receive().await {
            Ok(Some(Opening::Client(hello))) => match hello.request {
                ClientRequest::ReportConversation {
                    native_id,
                    shown,
                    tool_use_id,
                } => {
                    let reporter = client_pid(connection.stream())?;
                    let call = tool_use_id.as_deref();
                    let reported =
                        self.report_conversation(&hello.origin, reporter, native_id, shown, call);
                    let answer = reported.unwrap_or_else(|error| refusal(&error));
                    connection.send(&answer).await
                }
                _ => {
                    let mut hello = *hello;
                    match self.addressee(&mut hello) {
                        Ok(Route::Here) => {
                            self.serve_client(&mut connection, hello, Via::Local, None)
                                .await
                        }
                        Ok(Route::StartOn(machine)) => {
                            self.serve_client(&mut connection, hello, Via::Local, Some(machine))
                                .await
                        }
                        Ok(Route::Ask(other)) => self.forward(connection, hello, &other).await,
                        Err(error) => connection.send(&refusal(&error)).await,
                    }
                }
            },
            Ok(Some(Opening::Shim(hello))) => self.serve_shim(connection, hello).await,
            Ok(None) => Ok(()),
            // Perhaps an operation from a newer build.
            Err(error) => connection.send(&refusal(&error)).await,
        }
    }

    fn next_thread(&self, project: &str, prefix: char) -> io::Result<Thread> {
        let last = match prefix {
            'p' => &self.last_spawn,
            'c' => &self.last_chat,
            other => panic!("unexpected thread handle prefix: {other}"),
        };
        // The index may have lost sight of one, and a handle means one thread in all projects.
        let mut projects = names_in(&projects(&self.home))?;
        projects.push(project.to_owned());
        let mut next = last.get() + 1;
        loop {
            let handle = format!("{prefix}{next}");
            let thread =
                |project: &String| unread_thread(&self.home, &self.index, project, handle.clone());
            if !projects.iter().any(|it| thread(it).is_on_disk()) {
                last.set(next);
                return Ok(thread(&project.to_owned()));
            }
            next += 1;
        }
    }

    fn load(&self, found: &Found) -> io::Result<Option<Shared>> {
        let thread = unread_thread(
            &self.home,
            &self.index,
            &found.project,
            found.handle.clone(),
        );
        let thread = thread.load(Some(found))?;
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
                daemon_log!("{error}");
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
                let here = state.running().filter(|it| it.remote().is_none());
                here.map(about).collect()
            };
            let (is_asked, unreported) = {
                let state = &thread.borrow().state;
                let runs = state.process.ended.is_none();
                let is_asked = state
                    .process
                    .remote()
                    .is_some_and(|it| runs || it.owes_cancel);
                let unreported = state.assignments.iter().filter(|it| it.untaken().is_some());
                let unreported: Vec<_> = unreported.map(|it| it.id.clone()).collect();
                (is_asked, unreported)
            };
            if is_asked {
                spawn_local(self.clone().supervise_there(thread.clone(), false));
            }
            for assignment in unreported {
                spawn_local(self.clone().deliver_report(thread.clone(), assignment));
            }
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

    /// The spawns of a thread that have something to do now, whoever gave it to them.
    fn running_below(&self, handle: &str) -> Vec<String> {
        let threads = self.threads.borrow();
        let threads = threads.values().map(|it| it.borrow());
        let running = threads.filter(|it| {
            it.state.parent.as_deref() == Some(handle) && it.state.open_assignment().is_some()
        });
        let mut running: Vec<_> = running.map(|it| it.handle.clone()).collect();
        running.sort();
        running
    }

    /// The reports that each thread is still to get from what runs, by the thread. They stay owed to whoever asked,
    /// also when another thread goes on with the spawn.
    fn debts(&self) -> HashMap<String, Vec<Debt>> {
        let mut debts: HashMap<_, Vec<_>> = HashMap::new();
        for thread in self.threads.borrow().values() {
            let thread = thread.borrow();
            let Some(assignment) = thread.state.open_assignment() else {
                continue;
            };
            for asker in State::owed_to(assignment) {
                debts.entry(asker.to_owned()).or_default().push(Debt {
                    spawn: thread.handle.clone(),
                    assignment: assignment.id.clone(),
                });
            }
        }
        debts.values_mut().for_each(|debts| {
            debts.sort();
            debts.dedup();
        });
        debts
    }

    /// The debts that keep a thread's assignment open.
    fn holds(&self, state: &State) -> Vec<Debt> {
        let mut debts = self.debts().remove(&state.handle).unwrap_or_default();
        debts.retain(|it| state.is_held_by(it));
        debts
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
                    daemon_log!("can't write {}'s journal: {error}", thread.handle);
                }
            }
            written.is_ok()
        };
        // The end of one may be what another waits for.
        let mut more = true;
        while std::mem::take(&mut more) {
            let mut debts = self.debts();
            for thread in self.in_memory() {
                let (handle, ending) = {
                    let thread = thread.borrow();
                    if thread.behind {
                        continue;
                    }
                    let mut holds = debts.remove(&thread.handle).unwrap_or_default();
                    holds.retain(|it| thread.state.is_held_by(it));
                    (thread.handle.clone(), thread.state.ending(&holds))
                };
                if let Some((outcome, reason)) = ending {
                    let ended = Fact::AssignmentEnded {
                        outcome,
                        reason,
                        running: self.running_below(&handle),
                    };
                    more |= record(&mut thread.borrow_mut(), ended);
                }
            }
        }
        for thread in self.in_memory() {
            let covers = thread.borrow().state.cancel.clone();
            if covers.is_some_and(|covers| !covers.iter().any(|it| self.is_running(&it.0, it.1))) {
                record(&mut thread.borrow_mut(), Fact::CancelCompleted);
            }
        }
        self.unwritten.set(failed.get());
    }

    fn is_running(&self, handle: &str, proc_num: u32) -> bool {
        self.threads.borrow().get(handle).is_some_and(|thread| {
            let process = &thread.borrow().state.process;
            process.proc_num == proc_num && process.ended.is_none()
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
                    thread.given_up.insert(*proc_num, None);
                }
                thread.show_anew();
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

fn projects(home: &Home) -> PathBuf {
    home.root.join("state").join("projects")
}

fn unread_thread(home: &Home, index: &Rc<Index>, project: &str, handle: String) -> Thread {
    Thread::new(
        &projects(home).join(project),
        project,
        handle,
        index.clone(),
    )
}

fn index_everything(home: &Home, index: &Rc<Index>) -> io::Result<()> {
    let projects = projects(home);
    for project in names_in(&projects)? {
        for handle in names_in(&projects.join(&project).join("threads"))? {
            if handle.starts_with('.') {
                continue;
            }
            if let Err(error) = unread_thread(home, index, &project, handle.clone()).load(None) {
                daemon_log!("{error}");
                // So that its handle stays taken, and whoever asks for it is told.
                index.add_unreadable(&handle, &project)?;
            }
        }
    }
    Ok(())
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
    let said = error.get_ref().and_then(|it| it.downcast_ref::<Refusal>());
    let code = match error.kind() {
        _ if said.is_some() => said.map_or("failed", |it| &it.code),
        io::ErrorKind::PermissionDenied => "refused",
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::InvalidInput => "invalid_request",
        io::ErrorKind::InvalidData => "invalid_data",
        _ => "failed",
    };
    ClientResponse::Error {
        message: error.to_string(),
        code: Some(code.to_owned()),
    }
}
