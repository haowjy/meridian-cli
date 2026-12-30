//! A process from its journaled start to its proven end: starting its shim, telling it what to do,
//! and cleaning up after it.
//!
//! **A shim is started from the daemon's own running file** (`platform::running_image`), never from the installed
//! path, which may hold another build by then. macOS can't run a file that was replaced, so there it can still
//! happen. The shim is told the installed path only to start a daemon from.
//!
//! **The daemon waits for the process that a chat's record names** (`follow_tui`) and never ends it. How it exited
//! only `meridian-next` can say, being its parent, so without that the code stays unknown, and the chat's end counts
//! as `ok`. It may say so after the process has ended (`chat_exited`). The wait has a thread of its own: chats last
//! for days, and would use up the runtime's few blocking ones.

use super::clearance::Launch;
use super::courier::until;
use super::state::{
    Fact, Message, ProcessEnd, ProcessState, Recipe, RequestRecord, Server, first_message_id,
    server_ended,
};
use super::thread::{LogReader, Thread};
use super::{Daemon, Shared};
use crate::ShimLock;
use crate::limits::{child_environment, refused};
use crate::platform::{ServerStream, ShimProcess, running_image};
use crate::sandbox::temporary;
use crate::shim::fork_attempt;
use crate::transport::{Connection, error};
use crate::wire::{
    BUILD, CONFINES, CommandKind, DaemonHello, LeftoverProcess, LogEvent, LogLine, LogNotice,
    ShimHello, ShimLaunch, now_ms,
};
use meridian_engine::adapter::cache_lifetime;
use meridian_engine::events::HarnessEvent;
use meridian_engine::{
    AttemptFile, AttemptRecord, CleanupOutcome, LaunchMode, cleanup_attempt, cleanup_record,
    read_attempt, wait_for_exit,
};
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::{Notify, oneshot};
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::{Instant, sleep, timeout, timeout_at};

/// How long a shim has to show itself.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// How long it has to take an interrupt or a close, and then to have closed.
const TAKE_LIMIT: Duration = Duration::from_secs(10);
const CLOSE_LIMIT: Duration = Duration::from_secs(30);
/// A permission request nobody answers is declined while the conversation's cache is still warm.
pub const ANSWER_LIMIT_MS: u64 = 4 * 60 * 1000;

/// How long a client has to start its chat's CLI, and then to say how that exited. A killed one never
/// does.
const CHAT_START_LIMIT: Duration = Duration::from_secs(30);
const CHAT_EXIT_LIMIT: Duration = Duration::from_millis(250);

pub const SERVER_ENDED: &str = "the server behind the TUI ended";

/// How long an ended process has to be gone.
const CLEANUP_WAIT: Duration = Duration::from_secs(5);

/// Says a problem that is met again and again only when it is another than before.
#[derive(Default)]
struct Complaint(Option<String>);

impl Complaint {
    fn say(&mut self, problem: String) {
        if self.0.as_ref() != Some(&problem) {
            super::daemon_log!("{problem}");
            self.0 = Some(problem);
        }
    }
}

/// Between tries at what may never work: less and less often.
struct Retry {
    pause: Duration,
    complaint: Complaint,
}

impl Retry {
    const LONGEST: Duration = Duration::from_secs(30);

    fn new() -> Self {
        Self {
            pause: Duration::from_secs(1),
            complaint: Complaint::default(),
        }
    }

    async fn after(&mut self, problem: String) {
        self.complaint.say(problem);
        sleep(self.pause).await;
        self.pause = (self.pause * 2).min(Self::LONGEST);
    }
}

/// What a process is started with.
pub struct Start {
    /// Journaled in the same entry, before the start.
    pub facts: Vec<Fact>,
    pub launch: Launch,
    pub message: Message,
    pub request: Option<RequestRecord>,
}

impl Daemon {
    /// The next process of this thread: its number, attempt and first message.
    pub fn next_attempt(&self, thread: &Shared) -> (u32, String, String) {
        let thread = thread.borrow();
        let proc_num = thread.next_process();
        let attempt_id = format!("{}-{}-{proc_num}", self.home.id, thread.handle);
        let message_id = first_message_id(&attempt_id);
        (proc_num, attempt_id, message_id)
    }

    /// Returns once it is on disk. The shim is started after.
    pub fn start_process(
        self: &Rc<Self>,
        thread: Shared,
        (proc_num, attempt_id, _): (u32, String, String),
        start: Start,
    ) -> io::Result<()> {
        let instructions_changed = start.launch.instructions_changed;
        let (launch, mut recipe) =
            self.shim_launch(&thread.borrow(), proc_num, &attempt_id, start.launch)?;
        recipe.cache_ttl_seconds = cache_lifetime(recipe.harness, &launch.env);
        let launch = ShimLaunch {
            instructions_changed,
            ..launch
        };
        let mut facts = start.facts;
        facts.push(Fact::ProcessStarted {
            proc_num,
            attempt_id,
            recipe: Box::new(recipe),
            instructions_changed,
            confinement: launch.confinement.clone(),
        });
        facts.push(Fact::Message(start.message));
        thread.borrow_mut().record_request(facts, start.request)?;
        self.starting.update(|count| count + 1);
        spawn_local(self.clone().supervise(thread, proc_num, Some(launch)));
        Ok(())
    }

    /// Of a chat it is the launch of the server behind the TUI.
    pub fn shim_launch(
        &self,
        thread: &Thread,
        proc_num: u32,
        attempt_id: &str,
        launch: Launch,
    ) -> io::Result<(ShimLaunch, Recipe)> {
        let root = launch.root.clone();
        let (recipe, env, confinement) = launch.into_parts(thread)?;
        let token = self.key.token(&thread.handle, proc_num);
        let tui_server = recipe.mode == LaunchMode::NativeTui;
        let prompt = recipe.system_prompt_hash.as_ref();
        let launch = ShimLaunch {
            attempt_id: attempt_id.to_owned(),
            thread_handle: thread.handle.clone(),
            proc_num,
            record_path: thread.process_file(proc_num, "pid"),
            log_path: thread.process_file(proc_num, "log"),
            harness: recipe.harness,
            program: recipe.program.clone(),
            // A person's are for the TUI.
            args: match tui_server {
                true => Vec::new(),
                false => recipe.args.clone(),
            },
            model: recipe.model_there().map(str::to_owned),
            cwd: recipe.places.cwd.clone(),
            task_dir: Some(&recipe.places.task_dir)
                .filter(|it| **it != recipe.places.cwd)
                .cloned(),
            resume: recipe.resume.clone(),
            fork: recipe.fork.clone(),
            system_prompt_file: prompt.map(|hash| thread.input_path(hash)),
            instructions_name: recipe.instructions().to_owned(),
            instructions_changed: false,
            env: child_environment(
                env,
                &self.home.root,
                &self.home.launchers(),
                root.as_deref(),
                token,
            )?,
            shim_key: self.key.shim_key(&thread.handle, proc_num),
            home: self.home.root.clone(),
            daemon_image: self.image.path.clone(),
            tui_server,
            proxy_secret: tui_server.then(|| self.key.proxy_secret(&thread.handle, proc_num)),
            confinement: confinement.map(Box::new),
        };
        Ok((launch, recipe))
    }

    pub async fn serve_shim(
        &self,
        mut connection: Connection<ServerStream>,
        hello: ShimHello,
    ) -> io::Result<()> {
        let refused = || refused("not a shim of ours");
        let (handle, proc_num) = (&hello.thread_handle, hello.proc_num);
        if !self.key.is_shim_key(&hello.shim_key, handle, proc_num) {
            return Err(refused());
        }
        let thread = self.thread(handle)?;
        let this = Rc::new(Notify::new());
        {
            let mut thread = thread.borrow_mut();
            // Decided here, with no `await` between: once given up, an attempt never starts.
            let process = thread.state.running_process(proc_num);
            let process = process.filter(|_| !thread.given_up.contains_key(&proc_num));
            let process = process.ok_or_else(refused)?;
            if !process.authorized {
                let confines = hello.commands.iter().any(|it| it == CONFINES);
                if process.confinement.is_some() && !confines {
                    let why = "another build of Meridian than the one that started it has answered, and doesn't hold an agent \
                               to its limits. Ask again";
                    thread.given_up.insert(proc_num, Some(why.to_owned()));
                    thread.wake();
                    return Err(crate::limits::refused(why));
                }
                // The owner here may have shut the machine out that it is for while its shim was starting.
                if let (Some(started_for), Some(limits)) =
                    (thread.state.runs_for(proc_num), process.limits())
                    && let Err(why) = self.may_run_for(started_for, &limits)
                {
                    thread.given_up.insert(proc_num, Some(why.to_string()));
                    thread.wake();
                    return Err(why);
                }
                let build = hello.build;
                thread.record_of(proc_num, vec![Fact::CliAuthorized { build }])?;
            }
            if let Some(older) = thread.connections.insert(proc_num, this.clone()) {
                older.notify_one();
            }
            thread.wake();
        }
        let served = self.serve_commands(&thread, proc_num, &mut connection, &this);
        let served = served.await;
        let mut thread = thread.borrow_mut();
        if thread.is_connected_by(proc_num, &this) {
            thread.connections.remove(&proc_num);
            thread.wake();
        }
        served
    }

    async fn serve_commands(
        &self,
        thread: &Shared,
        proc_num: u32,
        connection: &mut Connection<ServerStream>,
        this: &Rc<Notify>,
    ) -> io::Result<()> {
        let hello = DaemonHello {
            build: BUILD.to_owned(),
        };
        connection.send(&hello).await?;
        let mut sent = 0;
        let mut more = true;
        loop {
            if more {
                self.take_in(thread).await?;
                more = thread.borrow().behind;
            }
            let (next, unanswered) = {
                let thread = thread.borrow();
                let state = &thread.state;
                let process = state.running_process(proc_num);
                let process = process.filter(|_| thread.is_connected_by(proc_num, this));
                let Some(process) = process else {
                    return Ok(());
                };
                let next = state.next_command(process, sent);
                // The rest of the log may show the others as taken. A close waits for nothing.
                let next = next.filter(|_| !more || state.is_closing(process));
                let oldest = process.permissions.first();
                (next, oldest.map(|it| it.opened_ms))
            };
            if let Some(command) = next {
                connection.send(&command).await?;
                sent = command.seq;
                continue;
            }
            if more {
                continue;
            }
            let expires = unanswered.map(|opened| {
                let left = (opened + ANSWER_LIMIT_MS).saturating_sub(now_ms());
                Instant::now() + Duration::from_millis(left)
            });
            tokio::select! {
                notice = connection.receive::<LogNotice>() => {
                    if notice?.is_none() {
                        return Ok(());
                    }
                    more = true;
                }
                () = this.notified() => {}
                () = until(expires) => decline_unanswered(thread)?,
            }
        }
    }

    /// Follows one process from its start, or from this daemon's, until it is cleaned up after.
    pub async fn supervise(
        self: Rc<Self>,
        thread: Shared,
        proc_num: u32,
        launch: Option<ShimLaunch>,
    ) {
        let end = self.follow_shim(&thread, proc_num, launch).await;
        self.end(thread, proc_num, end).await;
    }

    /// Returns once the shim and its CLI are gone.
    async fn follow_shim(
        &self,
        thread: &Shared,
        proc_num: u32,
        launch: Option<ShimLaunch>,
    ) -> ProcessEnd {
        let mut problem = None;
        let mut process = None;
        if let Some(launch) = launch {
            let started = self.start_shim(launch).await;
            self.starting.update(|count| count - 1);
            match started {
                Ok(started) => process = Some(started),
                Err(error) => problem = Some(format!("the shim didn't start: {error}")),
            }
        }
        if problem.is_none() {
            problem = self.watch(thread, proc_num, process.as_mut()).await;
        }
        let (attempt_id, record_path, log_path, temp_dir) = {
            let mut thread = thread.borrow_mut();
            thread.given_up.entry(proc_num).or_default();
            let process = thread.state.running_process(proc_num);
            let attempt_id = process.map(|it| it.attempt_id.clone()).unwrap_or_default();
            let file = |extension| thread.process_file(proc_num, extension);
            let temp_dir = process.and_then(|it| self.temp_dir(&thread, it));
            (attempt_id, file("pid"), file("log"), temp_dir)
        };
        // By its handle, when this daemon started it; else as the engine ends what it finds recorded.
        if let Some(process) = process {
            process.end();
        }
        let mut retry = Retry::new();
        loop {
            let (attempt_id, record, log) =
                (attempt_id.clone(), record_path.clone(), log_path.clone());
            let temp_dir = temp_dir.clone();
            let cleanup = move || {
                end_shim(&attempt_id, &log)?;
                // The shim is dead, so none comes any more where there is none.
                let (fork_id, fork_record) = fork_attempt(&attempt_id, &record);
                if fork_record.exists() {
                    clean_up(&fork_id, &fork_record)?;
                }
                let end = clean_up(&attempt_id, &record)?;
                if let Some(directory) = temp_dir
                    && let Err(error) = temporary::remove(&directory)
                {
                    // The next daemon tries again.
                    super::daemon_log!("can't delete {}: {error}", directory.display());
                }
                Ok::<_, io::Error>(end)
            };
            let cleaned = spawn_blocking(cleanup).await;
            match cleaned.unwrap_or_else(|error| Err(error.into())) {
                Ok(end) => {
                    return ProcessEnd {
                        error: problem,
                        ..end
                    };
                }
                Err(error) => {
                    let log = log_path.display();
                    retry
                        .after(format!("can't clean up after {log}: {error}"))
                        .await;
                }
            }
        }
    }

    /// Where a limited agent's process keeps its temporary files.
    pub fn temp_dir(&self, thread: &Thread, process: &ProcessState) -> Option<PathBuf> {
        process.confinement.as_ref()?;
        let key = self.key.shim_key(&thread.handle, process.proc_num);
        temporary::of_launch(&self.home, &key).ok()
    }

    /// Returns once the shim is dead, or is to be ended. A problem is one that came before its CLI
    /// could start.
    async fn watch(
        &self,
        thread: &Shared,
        proc_num: u32,
        mut process: Option<&mut ShimProcess>,
    ) -> Option<String> {
        const SHORTEST: Duration = Duration::from_millis(10);
        let connect_by = Instant::now() + CONNECT_LIMIT;
        let mut pause = SHORTEST;
        let mut urgent: Option<(u64, Instant)> = None;
        let mut close_by = None;
        let mut complaint = Complaint::default();
        let changed = thread.borrow().changed.clone();
        loop {
            // Made before looking, so that no change in between is missed.
            let change = changed.notified();
            let now = Instant::now();
            let connected = thread.borrow().connections.contains_key(&proc_num);
            let mut next = None;
            let mut taken_in = Ok(());
            if !connected {
                taken_in = self.take_in(thread).await;
            }
            // Whoever is given up ends at once, and its end isn't the reason.
            if let Some(why) = thread.borrow().given_up.get(&proc_num) {
                return why.clone();
            }
            if connected {
                pause = SHORTEST;
            } else {
                match &taken_in {
                    Ok(()) => complaint = Complaint::default(),
                    Err(error) => {
                        let handle = &thread.borrow().handle;
                        complaint.say(format!("can't take in {handle}: {error}"));
                    }
                }
                if process.as_mut().is_some_and(|it| it.exited()) {
                    return None;
                }
                let thread = thread.borrow();
                // A log without a first line may be one its shim is only just locking.
                let running = thread.state.running_process(proc_num)?;
                let begun = running.read.line > 0;
                let log = thread.process_file(proc_num, "log");
                if begun && matches!(ShimLock::is_free(&log), Ok(true)) {
                    return None;
                }
                if !running.authorized && now >= connect_by {
                    return Some("the shim didn't connect in 30 seconds".to_owned());
                }
                next = Some(now + pause);
                pause = (pause * 2).min(Duration::from_secs(1));
            }
            {
                let thread = thread.borrow();
                let running = thread.state.running_process(proc_num)?;
                // Its log may say that it has taken it.
                let wanted = thread.state.urgent(running).filter(|_| !thread.behind);
                if wanted != urgent.map(|(seq, _)| seq) {
                    urgent = wanted.map(|seq| (seq, now + TAKE_LIMIT));
                }
                if thread.state.is_closing(running) {
                    close_by.get_or_insert(now + CLOSE_LIMIT);
                }
            }
            for limit in urgent.map(|(_, limit)| limit).into_iter().chain(close_by) {
                if now >= limit {
                    super::daemon_log!("{}'s shim doesn't react", thread.borrow().handle);
                    return None;
                }
                next = Some(next.map_or(limit, |next| next.min(limit)));
            }
            if !connected && taken_in.is_ok() && thread.borrow().behind {
                pause = SHORTEST;
                continue;
            }
            tokio::select! {
                () = change => {}
                () = until(next) => {}
            }
        }
    }

    /// Follows a chat's process, which its client starts, from its journaled start or from this daemon's
    /// to its end, and the server behind it, which goes once the TUI has. Nothing here ends the TUI: it is
    /// a person's.
    pub async fn supervise_chat(
        self: Rc<Self>,
        thread: Shared,
        proc_num: u32,
        launch: Option<ShimLaunch>,
    ) {
        let has_server = {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num);
            process.is_some_and(ProcessState::has_server)
        };
        let server = async {
            if !has_server {
                return ProcessEnd::default();
            }
            let end = self.follow_shim(&thread, proc_num, launch).await;
            self.end_server(&thread, proc_num, &end).await;
            end
        };
        let tui = async {
            let mut retry = Retry::new();
            loop {
                match self.follow_tui(&thread, proc_num).await {
                    Ok(error) => return error,
                    Err(error) => {
                        let handle = thread.borrow().handle.clone();
                        retry.after(format!("can't follow {handle}: {error}")).await;
                    }
                }
            }
        };
        let (end, error) = tokio::join!(server, tui);
        self.end(thread, proc_num, ProcessEnd { error, ..end })
            .await;
    }

    /// Returns once the TUI has ended and that is on disk, with why it never ran if it didn't.
    async fn follow_tui(&self, thread: &Shared, proc_num: u32) -> io::Result<Option<String>> {
        let runs = || {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num);
            process.is_some_and(|it| it.exit.is_none())
        };
        let error = match started_chat(thread, proc_num).await? {
            Ok(record) => {
                exited(record).await?;
                let changed = thread.borrow().changed.clone();
                let told = async {
                    loop {
                        let change = changed.notified();
                        if !runs() {
                            break;
                        }
                        change.await;
                    }
                };
                let _ = timeout(CHAT_EXIT_LIMIT, told).await;
                None
            }
            Err(why) => Some(why),
        };
        if runs() {
            // What the server behind it goes by.
            let event = HarnessEvent::HarnessExited {
                code: None,
                signal: None,
                killed: 0,
                error: error.clone(),
            };
            let exited = vec![Fact::Log { event, at_ms: None }];
            thread.borrow_mut().record_of(proc_num, exited)?;
        }
        Ok(error)
    }

    /// Its shim is gone. That may have died without a word, and whoever waits for the server is told so.
    async fn end_server(&self, thread: &Shared, proc_num: u32, end: &ProcessEnd) {
        let mut retry = Retry::new();
        loop {
            let ended: io::Result<()> = async {
                self.read_out(thread).await?;
                let mut thread = thread.borrow_mut();
                let process = thread.state.running_process(proc_num);
                let server = process.and_then(|it| it.server.as_ref());
                if matches!(server, Some(Server::Ended(_))) {
                    return Ok(());
                }
                let error = end.error.clone();
                let error = error.unwrap_or_else(|| "its shim died".to_owned());
                let error = Some(error);
                thread.record_of(proc_num, vec![Fact::ServerEnded { error }])
            }
            .await;
            let Err(error) = ended else {
                return;
            };
            let handle = thread.borrow().handle.clone();
            retry.after(format!("can't follow {handle}: {error}")).await;
        }
    }

    pub async fn read_out(&self, thread: &Shared) -> io::Result<()> {
        self.take_in(thread).await?;
        while thread.borrow().behind {
            self.take_in(thread).await?;
        }
        Ok(())
    }

    /// The process is gone, so what its log says by now is all there is.
    async fn end(&self, thread: Shared, proc_num: u32, end: ProcessEnd) {
        let mut retry = Retry::new();
        loop {
            let ended: io::Result<()> = async {
                self.read_out(&thread).await?;
                let mut thread = thread.borrow_mut();
                let process = thread.state.running_process(proc_num);
                let end = ProcessEnd {
                    cancelled: process.is_some_and(|it| it.cancelling),
                    ..end.clone()
                };
                thread.end_process(proc_num, end)
            }
            .await;
            let Err(error) = ended else {
                break;
            };
            let handle = thread.borrow().handle.clone();
            let problem = format!("can't write that {handle} ended: {error}");
            retry.after(problem).await;
        }
        self.follow_up();
        drop(thread);
        self.forget_closed();
    }

    async fn start_shim(&self, launch: ShimLaunch) -> io::Result<ShimProcess> {
        let env = self.home.environment();
        let stderr = self.home.run("daemon.log");
        let start = move || {
            let input = serde_json::to_vec(&launch)?;
            let stderr = OpenOptions::new().create(true).append(true).open(stderr)?;
            // This daemon's own build, though an install may just have put another in its place.
            ShimProcess::start(&running_image()?, &env, stderr, &input)
        };
        spawn_blocking(start).await?
    }

    /// What its last process left running, as of now.
    pub async fn leftovers(&self, thread: &Shared) -> io::Result<ProcessEnd> {
        let (attempt_id, record) = {
            let thread = thread.borrow();
            (
                thread.state.process.attempt_id.clone(),
                thread.process_file(thread.state.process.proc_num, "pid"),
            )
        };
        spawn_blocking(move || clean_up(&attempt_id, &record)).await?
    }
}

/// The TUI's own attempt and record. One with a server has two of each: the other is its server's.
pub fn tui_attempt(thread: &Thread, process: &ProcessState) -> (String, PathBuf) {
    let (attempt_id, proc_num) = (process.attempt_id.clone(), process.proc_num);
    match process.has_server() {
        true => {
            let attempt_id = format!("{attempt_id}-tui");
            (attempt_id, thread.process_file(proc_num, "tui.pid"))
        }
        false => (attempt_id, thread.process_file(proc_num, "pid")),
    }
}

/// The record of a chat's TUI, or why there will never be one.
async fn started_chat(thread: &Shared, proc_num: u32) -> io::Result<Result<AttemptRecord, String>> {
    let gone = || error(io::ErrorKind::NotFound, "its process has ended");
    let (attempt_id, path, changed) = {
        let thread = thread.borrow();
        let process = thread.state.running_process(proc_num);
        let (attempt_id, path) = tui_attempt(&thread, process.ok_or_else(gone)?);
        (attempt_id, path, thread.changed.clone())
    };
    let mut start_by = Instant::now() + CHAT_START_LIMIT;
    let mut pause = Duration::from_millis(10);
    let mut is_ready = false;
    let mut why = "the TUI couldn't be started".to_owned();
    loop {
        let change = changed.notified();
        match read_attempt(&path) {
            Ok(AttemptFile::Started(record)) => return Ok(Ok(record)),
            Ok(AttemptFile::Claimed(_)) => return Ok(Err(why)),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            Err(_) => {}
        }
        let (has_server, server) = {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num).ok_or_else(gone)?;
            (process.has_server(), process.server.clone())
        };
        // Its client gets the TUI's command only then.
        if !is_ready && matches!(server, Some(Server::Ready(_))) {
            is_ready = true;
            start_by = Instant::now() + CHAT_START_LIMIT;
        }
        let problem = match server {
            Some(Server::Ended(error)) => Some(server_ended(SERVER_ENDED, error.as_deref())),
            None if has_server && Instant::now() >= start_by => {
                Some("the server behind the TUI didn't start in 30 seconds".to_owned())
            }
            _ if Instant::now() >= start_by => {
                Some("the TUI didn't start in 30 seconds".to_owned())
            }
            _ => None,
        };
        if let Some(problem) = problem {
            // Whichever is there first stands: this claim, or the record of a late start.
            why = problem;
            let (attempt_id, path) = (attempt_id.clone(), path.clone());
            let claim = move || cleanup_attempt(&attempt_id, &path, Duration::ZERO);
            let claimed = spawn_blocking(claim).await?;
            claimed.map_err(io::Error::other)?;
            continue;
        }
        // Its client says when, unless that was killed or found no daemon.
        let _ = timeout_at(start_by.min(Instant::now() + pause), change).await;
        pause = (pause * 2).min(Duration::from_secs(1));
    }
}

/// Waits on a thread of its own: a chat may last for days, and the runtime has few to lend.
async fn exited(record: AttemptRecord) -> io::Result<()> {
    const STACK: usize = 64 << 10;
    let (sender, receiver) = oneshot::channel();
    let wait = move || sender.send(wait_for_exit(&record));
    std::thread::Builder::new().stack_size(STACK).spawn(wait)?;
    receiver.await.map_err(io::Error::other)?
}

fn decline_unanswered(thread: &Shared) -> io::Result<()> {
    let mut thread = thread.borrow_mut();
    let Some(oldest) = thread.state.process.permissions.first() else {
        return Ok(());
    };
    let command = CommandKind::Answer {
        request_id: oldest.harness_id.clone(),
        allow: false,
        message: Some("nobody answered in 4 minutes".to_owned()),
    };
    thread.record(vec![Fact::Command { command }])
}

/// End a shim that doesn't react, and the CLI with it, only after checking that the process is still
/// the one its log names.
fn end_shim(attempt_id: &str, log: &Path) -> io::Result<()> {
    if ShimLock::is_free(log)? {
        return Ok(());
    }
    let first = LogReader::open(log, 0)?.next()?.map(serde_json::from_slice);
    let Some(LogLine {
        event: LogEvent::ShimStarted { pid, birth, .. },
        ..
    }) = first.transpose()?
    else {
        // It hasn't got as far as asking what to do, and won't be told.
        return Ok(());
    };
    let record = AttemptRecord {
        attempt_id: format!("{attempt_id}-shim"),
        mode: LaunchMode::Contained,
        pid,
        birth,
        ledger: None,
    };
    let ended = cleanup_record(&record, CLEANUP_WAIT).map_err(io::Error::other)?;
    process_end(ended).map(drop)
}

fn clean_up(attempt_id: &str, record: &Path) -> io::Result<ProcessEnd> {
    let cleaned = cleanup_attempt(attempt_id, record, CLEANUP_WAIT);
    process_end(cleaned.map_err(io::Error::other)?)
}

fn process_end(cleaned: CleanupOutcome) -> io::Result<ProcessEnd> {
    match cleaned {
        CleanupOutcome::ClaimedNeverRan => Ok(ProcessEnd::default()),
        CleanupOutcome::Clean {
            leftovers,
            leftovers_may_be_incomplete,
            ..
        } => Ok(ProcessEnd {
            leftovers: leftovers
                .into_iter()
                .map(|it| LeftoverProcess {
                    pid: it.pid,
                    name: it.name,
                })
                .collect(),
            leftovers_may_be_incomplete,
            ..ProcessEnd::default()
        }),
        CleanupOutcome::Blocked(process) => Err(error(
            io::ErrorKind::ResourceBusy,
            format!("process {} won't end ({:?})", process.pid, process.reason),
        )),
    }
}
