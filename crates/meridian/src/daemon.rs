//! The one daemon of a home. It alone writes threads' journals, and learns what CLIs do only from
//! their workers' logs. All of it runs on one thread, so what has no `await` in it can't interleave.

mod thread;

use crate::WorkerLock;
use crate::platform::{ServerStream, WorkerProcess, private_directory};
use crate::transport::{Connection, DaemonKey, HOME_VARIABLE, Home, Listener, error};
use crate::wire::{
    BUILD, ClientRequest, ClientResponse, DaemonHello, EVENTS, LogNotice, Opening, SpawnRequest,
    Status, WorkerHello, WorkerLaunch,
};
use meridian_engine::{CleanupOutcome, cleanup_attempt};
use serde::de::IgnoredAny;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use thread::{Fact, Thread};
use tokio::sync::Notify;
use tokio::task::{LocalSet, spawn_blocking, spawn_local};
use tokio::time::{Instant, sleep};

/// How long a worker has to show itself.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);

type Shared = Rc<RefCell<Thread>>;

struct Daemon {
    home: Home,
    key: DaemonKey,
    /// The program workers are started from, and start a daemon from in turn.
    image: PathBuf,
    threads_directory: PathBuf,
    threads: RefCell<HashMap<String, Shared>>,
    last_number: Cell<u64>,
    stop: Notify,
}

/// Runs until it is told to stop. Its workers run on.
pub fn run(home: Home) -> io::Result<()> {
    let Some(_lock) = WorkerLock::try_acquire(&home.run("daemon.lock"))? else {
        return Ok(());
    };
    let state = home.root.join("state");
    private_directory(&state)?;
    // Every thread is in one project until projects are resolved.
    let threads_directory = state.join("projects").join("default").join("threads");
    fs::create_dir_all(&threads_directory)?;
    let daemon = Rc::new(Daemon {
        key: DaemonKey::load(&home)?,
        image: std::env::current_exe()?,
        threads_directory,
        threads: RefCell::default(),
        last_number: Cell::new(0),
        stop: Notify::new(),
        home,
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        // Workers being started, and dead ones cleaned up after.
        .max_blocking_threads(4)
        .build()?;
    let result = LocalSet::new().block_on(&runtime, daemon.clone().serve());
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

impl Daemon {
    async fn serve(self: Rc<Self>) -> io::Result<()> {
        self.recover()?;
        let mut listener = Listener::bind(&self.home.root, &self.home.id)?;
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok(stream) => {
                        let daemon = self.clone();
                        spawn_local(async move {
                            // It fails when the other side breaks off, or is a worker that isn't let in.
                            let _ = daemon.answer(Connection::new(stream)).await;
                        });
                    }
                    Err(error) => {
                        eprintln!("can't accept a connection: {error}");
                        sleep(Duration::from_millis(100)).await;
                    }
                },
                () = self.stop.notified() => return Ok(()),
            }
        }
    }

    fn recover(self: &Rc<Self>) -> io::Result<()> {
        for entry in fs::read_dir(&self.threads_directory)? {
            let directory = entry?.path();
            let name = directory.file_name().and_then(|name| name.to_str());
            let Some(number) = name.and_then(|name| name.strip_prefix('p')?.parse().ok()) else {
                continue;
            };
            // One whose spawn was never answered keeps its number too.
            self.last_number.set(self.last_number.get().max(number));
            match Thread::load(directory.clone(), format!("p{number}")) {
                Ok(Some(thread)) => {
                    let open = !thread.ended;
                    let thread = self.add(thread);
                    if open {
                        spawn_local(self.clone().supervise(thread, None));
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("can't read {}: {error}", directory.display()),
            }
        }
        Ok(())
    }

    fn add(&self, thread: Thread) -> Shared {
        let handle = thread.handle.clone();
        let thread = Rc::new(RefCell::new(thread));
        self.threads.borrow_mut().insert(handle, thread.clone());
        thread
    }

    fn thread(&self, handle: &str) -> io::Result<Shared> {
        let found = self.threads.borrow().get(handle).cloned();
        found.ok_or_else(|| error(io::ErrorKind::NotFound, format!("no thread {handle}")))
    }

    async fn answer(self: Rc<Self>, mut connection: Connection<ServerStream>) -> io::Result<()> {
        let request = match connection.receive().await {
            Ok(Some(Opening::Client(request))) => request,
            Ok(Some(Opening::Worker(hello))) => return self.serve_worker(connection, hello).await,
            Ok(None) => return Ok(()),
            // Perhaps an operation from a newer build.
            Err(error) => return connection.send(&refusal(&error)).await,
        };
        let response = match request {
            ClientRequest::Ping => ClientResponse::Pong {
                build: BUILD.to_owned(),
                pid: std::process::id(),
            },
            ClientRequest::Spawn(request) => match self.spawn(request) {
                Ok(handle) => ClientResponse::Spawned { handle },
                Err(error) => refusal(&error),
            },
            ClientRequest::SpawnShow { handle, wait } => match self.thread(&handle) {
                Ok(thread) if wait => {
                    tokio::select! {
                        () = settled(&thread) => {}
                        // The caller left.
                        _ = connection.receive::<IgnoredAny>() => return Ok(()),
                    }
                    ClientResponse::Thread(thread.borrow().state())
                }
                Ok(thread) => ClientResponse::Thread(thread.borrow().state()),
                Err(error) => refusal(&error),
            },
            ClientRequest::DaemonStop => {
                connection.send(&ClientResponse::Stopping).await?;
                self.stop.notify_one();
                // The caller sees the connection close when this daemon has stopped.
                return std::future::pending().await;
            }
        };
        connection.send(&response).await
    }

    /// Answered once it is on disk. The worker is started after.
    fn spawn(self: &Rc<Self>, request: SpawnRequest) -> io::Result<String> {
        let number = self.last_number.get() + 1;
        self.last_number.set(number);
        let handle = format!("p{number}");
        let mut env = request.env;
        // Neither Meridian's secrets nor its own variables, Python Meridian's included.
        env.retain(|(name, _)| {
            let name = name.trim_start_matches('_').to_ascii_uppercase();
            !name.starts_with("MERIDIAN_")
        });
        let root = self.home.root.to_str();
        let root = root.ok_or_else(|| error(io::ErrorKind::InvalidData, "home isn't UTF-8"))?;
        env.push((HOME_VARIABLE.to_owned(), root.to_owned()));
        let attempt = Fact::AttemptStarted {
            proc_num: 1,
            attempt_id: format!("{}-{handle}-1", self.home.id),
            prompt: request.prompt,
            program: request.program.clone(),
            args: request.args.clone(),
            cwd: request.cwd.clone(),
        };
        let directory = self.threads_directory.join(&handle);
        let thread = Thread::create(directory, handle.clone(), attempt)?;
        let launch = WorkerLaunch {
            attempt_id: thread.attempt_id.clone(),
            thread_handle: handle.clone(),
            proc_num: thread.proc_num,
            record_path: thread.record_path(),
            log_path: thread.log_path(),
            program: request.program,
            args: request.args,
            cwd: request.cwd,
            env,
            worker_key: self.key.worker_key(&handle, thread.proc_num),
            home: self.home.root.clone(),
            daemon_image: self.image.clone(),
        };
        let thread = self.add(thread);
        spawn_local(self.clone().supervise(thread, Some(launch)));
        Ok(handle)
    }

    async fn serve_worker(
        &self,
        mut connection: Connection<ServerStream>,
        hello: WorkerHello,
    ) -> io::Result<()> {
        let refused = || error(io::ErrorKind::PermissionDenied, "not a worker of ours");
        let WorkerHello {
            thread_handle,
            proc_num,
            worker_key,
            ..
        } = hello;
        if !self
            .key
            .is_worker_key(&worker_key, &thread_handle, proc_num)
        {
            return Err(refused());
        }
        let thread = self.thread(&thread_handle)?;
        let this = Rc::new(Notify::new());
        {
            let mut thread = thread.borrow_mut();
            // Decided here, with no `await` between: once given up, an attempt never starts.
            if thread.given_up || thread.proc_num != proc_num {
                return Err(refused());
            }
            thread.read_log()?;
            if !thread.authorized {
                thread.record(Fact::CliAuthorized)?;
            }
            if let Some(older) = thread.connection.replace(this.clone()) {
                older.notify_one();
            }
        }
        let served = serve_commands(&thread, &mut connection, &this).await;
        let mut thread = thread.borrow_mut();
        if thread.is_connected_by(&this) {
            thread.connection = None;
            thread.disconnected.notify_one();
        }
        served
    }

    /// Follows one process from its start, or from this daemon's, until it is cleaned up after.
    async fn supervise(self: Rc<Self>, thread: Shared, launch: Option<WorkerLaunch>) {
        let (attempt_id, log_path, record_path, disconnected) = {
            let thread = thread.borrow();
            let disconnected = thread.disconnected.clone();
            let (log, record) = (thread.log_path(), thread.record_path());
            (thread.attempt_id.clone(), log, record, disconnected)
        };
        let mut problem = None;
        let mut process = None;
        if let Some(launch) = launch {
            match self.start_worker(launch).await {
                Ok(started) => process = Some(started),
                Err(error) => problem = Some(format!("the worker didn't start: {error}")),
            }
        }
        let deadline = Instant::now() + CONNECT_LIMIT;
        let mut pause = Duration::from_millis(10);
        while problem.is_none() {
            if thread.borrow().connection.is_some() {
                disconnected.notified().await;
                pause = Duration::from_millis(10);
                continue;
            }
            let read = thread.borrow_mut().read_log();
            if process.as_mut().is_some_and(WorkerProcess::exited) {
                break;
            }
            // A log without a first line may be one its worker is only just locking.
            if thread.borrow().log.begun {
                if matches!(WorkerLock::is_free(&log_path), Ok(true)) {
                    break;
                }
            } else if Instant::now() >= deadline {
                problem = Some("the worker didn't connect in 30 seconds".to_owned());
                break;
            }
            if let Err(error) = read {
                eprintln!("can't take in {}: {error}", log_path.display());
            }
            sleep(pause).await;
            pause = (pause * 2).min(Duration::from_secs(1));
        }
        thread.borrow_mut().given_up = true;
        if let Some(process) = process {
            process.end();
        }
        loop {
            let (attempt_id, record_path) = (attempt_id.clone(), record_path.clone());
            let cleanup =
                move || cleanup_attempt(&attempt_id, &record_path, Duration::from_secs(5));
            let failure = match spawn_blocking(cleanup).await {
                Ok(Ok(CleanupOutcome::Blocked(process))) => format!("{process:?}"),
                Ok(Ok(_)) => {
                    let mut thread = thread.borrow_mut();
                    // The worker's last lines may be newer than what was read of them.
                    let ended = thread.read_log().and_then(|()| {
                        let unread = thread.log.unreadable;
                        let error = problem.clone();
                        thread.record(Fact::AttemptEnded { error, unread })
                    });
                    match ended {
                        Ok(()) => return,
                        Err(error) => error.to_string(),
                    }
                }
                Ok(Err(error)) => error.to_string(),
                Err(error) => error.to_string(),
            };
            eprintln!("can't clean up after {}: {failure}", log_path.display());
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn start_worker(&self, launch: WorkerLaunch) -> io::Result<WorkerProcess> {
        let (image, env) = (self.image.clone(), self.home.environment());
        let stderr = self.home.run("daemon.log");
        let start = move || {
            let input = serde_json::to_vec(&launch)?;
            let stderr = OpenOptions::new().create(true).append(true).open(stderr)?;
            WorkerProcess::start(&image, &env, stderr, &input)
        };
        spawn_blocking(start).await?
    }
}

async fn serve_commands(
    thread: &Shared,
    connection: &mut Connection<ServerStream>,
    this: &Rc<Notify>,
) -> io::Result<()> {
    let hello = DaemonHello {
        build: BUILD.to_owned(),
        events: EVENTS.map(str::to_owned).into(),
    };
    connection.send(&hello).await?;
    let mut sent = 0;
    loop {
        let next = {
            let thread = thread.borrow();
            if !thread.is_connected_by(this) {
                return Ok(());
            }
            thread.next_command(sent)
        };
        if let Some(command) = next {
            connection.send(&command).await?;
            sent = command.seq;
            continue;
        }
        tokio::select! {
            notice = connection.receive::<LogNotice>() => {
                if notice?.is_none() {
                    return Ok(());
                }
                thread.borrow_mut().read_log()?;
            }
            () = this.notified() => {}
        }
    }
}

async fn settled(thread: &Shared) {
    let changed = thread.borrow().changed.clone();
    loop {
        // Made before looking, so that no change in between is missed.
        let change = changed.notified();
        if !matches!(
            thread.borrow().state().status,
            Status::Starting | Status::Running
        ) {
            return;
        }
        change.await;
    }
}

fn refusal(error: &io::Error) -> ClientResponse {
    ClientResponse::Error {
        message: error.to_string(),
    }
}
