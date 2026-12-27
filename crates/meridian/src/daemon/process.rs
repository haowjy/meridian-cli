//! A process from its journaled start to its proven end: starting its shim, telling it what to do,
//! and cleaning up after it.

use super::state::{Fact, Message, ProcessEnd, Recipe, RequestRecord, first_message_id};
use super::thread::{LogReader, Thread};
use super::{Daemon, Shared};
use crate::ShimLock;
use crate::limits::{child_environment, refused};
use crate::platform::{ServerStream, ShimProcess, running_image};
use crate::transport::{Connection, error};
use crate::wire::{
    BUILD, CommandKind, DaemonHello, LeftoverProcess, LogEvent, LogLine, LogNotice, ShimHello,
    ShimLaunch, now_ms,
};
use meridian_engine::{
    AttemptFile, AttemptRecord, CleanupOutcome, LaunchMode, cleanup_attempt, cleanup_record,
    read_attempt, wait_for_exit,
};
use std::fs::OpenOptions;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::{Notify, oneshot};
use tokio::task::{spawn_blocking, spawn_local};
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

/// How long a shim has to show itself.
const CONNECT_LIMIT: Duration = Duration::from_secs(30);
/// How long it has to take an interrupt or a close, and then to have closed.
const TAKE_LIMIT: Duration = Duration::from_secs(10);
const CLOSE_LIMIT: Duration = Duration::from_secs(30);
/// A permission request nobody answers is declined while the conversation's cache is still warm.
const ANSWER_LIMIT_MS: u64 = 4 * 60 * 1000;

/// How long a client has to start its chat's CLI, and then to say how that exited. A killed one never
/// does.
const CHAT_START_LIMIT: Duration = Duration::from_secs(30);
const CHAT_EXIT_LIMIT: Duration = Duration::from_millis(250);

/// How long an ended process has to be gone.
const CLEANUP_WAIT: Duration = Duration::from_secs(5);

/// What a process is started with.
pub struct Start {
    /// Journaled in the same entry, before the start.
    pub facts: Vec<Fact>,
    pub recipe: Recipe,
    pub message: Message,
    pub request: Option<RequestRecord>,
    pub env: Vec<(String, String)>,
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
        let recipe = start.recipe;
        let launch = {
            let thread = thread.borrow();
            let token = self.key.token(&thread.handle, proc_num);
            ShimLaunch {
                attempt_id: attempt_id.clone(),
                thread_handle: thread.handle.clone(),
                proc_num,
                record_path: thread.process_file(proc_num, "pid"),
                log_path: thread.process_file(proc_num, "log"),
                harness: recipe.harness,
                program: recipe.program.clone(),
                args: recipe.args.clone(),
                model: recipe.model.clone(),
                cwd: recipe.cwd.clone(),
                resume: recipe.resume.clone(),
                system_prompt_file: recipe.system_prompt.as_ref().map(|it| self.input(it)),
                env: child_environment(start.env, &self.home.root, &self.home.launchers(), token)?,
                shim_key: self.key.shim_key(&thread.handle, proc_num),
                home: self.home.root.clone(),
                daemon_image: self.image.path.clone(),
            }
        };
        let mut facts = start.facts;
        facts.push(Fact::ProcessStarted {
            proc_num,
            attempt_id,
            recipe,
        });
        facts.push(Fact::Message(start.message));
        {
            let mut thread = thread.borrow_mut();
            thread.record_request(facts, start.request)?;
            thread.given_up = false;
        }
        self.starting.update(|count| count + 1);
        spawn_local(self.clone().supervise(thread, Some(launch)));
        Ok(())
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
            let is_over = thread.given_up || thread.state.process.ended.is_some();
            if is_over || thread.state.process.proc_num != proc_num {
                return Err(refused());
            }
            if !thread.state.process.authorized {
                let build = hello.build;
                thread.record(vec![Fact::CliAuthorized { build }])?;
            }
            if let Some(older) = thread.connection.replace(this.clone()) {
                older.notify_one();
            }
            thread.wake();
        }
        let served = self.serve_commands(&thread, &mut connection, &this).await;
        let mut thread = thread.borrow_mut();
        if thread.is_connected_by(&this) {
            thread.connection = None;
            thread.wake();
        }
        served
    }

    async fn serve_commands(
        &self,
        thread: &Shared,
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
                if !thread.is_connected_by(this) {
                    return Ok(());
                }
                let state = &thread.state;
                let next = state.next_command(sent);
                // The rest of the log may show the others as taken. A close waits for nothing.
                let next = next.filter(|_| !more || state.is_closing());
                let oldest = state.process.permissions.first();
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
    pub async fn supervise(self: Rc<Self>, thread: Shared, launch: Option<ShimLaunch>) {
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
            problem = self.watch(&thread, process.as_mut()).await;
        }
        let (attempt_id, record_path, log_path) = {
            let mut thread = thread.borrow_mut();
            thread.given_up = true;
            let (record, log) = (thread.record_path(), thread.log_path());
            (thread.state.process.attempt_id.clone(), record, log)
        };
        // By its handle, when this daemon started it; else as the engine ends what it finds recorded.
        if let Some(process) = process {
            process.end();
        }
        loop {
            let (attempt_id, record, log) =
                (attempt_id.clone(), record_path.clone(), log_path.clone());
            let cleanup = move || {
                end_shim(&attempt_id, &log)?;
                clean_up(&attempt_id, &record)
            };
            let ended = match spawn_blocking(cleanup).await {
                Ok(Ok(end)) => self.end(&thread, problem.clone(), end).await,
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.into()),
            };
            match ended {
                Ok(()) => break,
                Err(error) => eprintln!("can't clean up after {}: {error}", log_path.display()),
            }
            sleep(Duration::from_secs(1)).await;
        }
        drop(thread);
        self.forget_closed();
    }

    /// Returns once the shim is dead, or is to be ended. A problem is one that came before its CLI
    /// could start.
    async fn watch(
        &self,
        thread: &Shared,
        mut process: Option<&mut ShimProcess>,
    ) -> Option<String> {
        const SHORTEST: Duration = Duration::from_millis(10);
        let connect_by = Instant::now() + CONNECT_LIMIT;
        let mut pause = SHORTEST;
        let mut urgent: Option<(u64, Instant)> = None;
        let mut close_by = None;
        let changed = thread.borrow().changed.clone();
        loop {
            // Made before looking, so that no change in between is missed.
            let change = changed.notified();
            let now = Instant::now();
            let connected = thread.borrow().connection.is_some();
            let mut next = None;
            let mut taken_in = Ok(());
            if connected {
                pause = SHORTEST;
            } else {
                taken_in = self.take_in(thread).await;
                if let Err(error) = &taken_in {
                    eprintln!("can't take in {}: {error}", thread.borrow().handle);
                }
                if process.as_mut().is_some_and(|it| it.exited()) {
                    return None;
                }
                let thread = thread.borrow();
                // A log without a first line may be one its shim is only just locking.
                let begun = thread.state.process.read.line > 0;
                if begun && matches!(ShimLock::is_free(&thread.log_path()), Ok(true)) {
                    return None;
                }
                if !thread.state.process.authorized && now >= connect_by {
                    return Some("the shim didn't connect in 30 seconds".to_owned());
                }
                next = Some(now + pause);
                pause = (pause * 2).min(Duration::from_secs(1));
            }
            {
                let thread = thread.borrow();
                if thread.given_up {
                    return None;
                }
                // Its log may say that it has taken it.
                let wanted = thread.state.urgent().filter(|_| !thread.behind);
                if wanted != urgent.map(|(seq, _)| seq) {
                    urgent = wanted.map(|seq| (seq, now + TAKE_LIMIT));
                }
                if thread.state.is_closing() {
                    close_by.get_or_insert(now + CLOSE_LIMIT);
                }
            }
            for limit in urgent.map(|(_, limit)| limit).into_iter().chain(close_by) {
                if now >= limit {
                    eprintln!("{}'s shim doesn't react", thread.borrow().handle);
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
    /// to its end. Nothing here ends it: it is a person's.
    pub async fn supervise_chat(self: Rc<Self>, thread: Shared, proc_num: u32) {
        while let Err(error) = self.follow_chat(&thread, proc_num).await {
            eprintln!("can't follow {}: {error}", thread.borrow().handle);
            sleep(Duration::from_secs(1)).await;
        }
        drop(thread);
        self.forget_closed();
    }

    async fn follow_chat(&self, thread: &Shared, proc_num: u32) -> io::Result<()> {
        let error = match started_chat(thread, proc_num).await? {
            Ok(record) => {
                exited(record).await?;
                let changed = thread.borrow().changed.clone();
                let told = async {
                    loop {
                        let change = changed.notified();
                        let runs = |thread: &Thread| {
                            let process = thread.state.running_process(proc_num);
                            process.is_some_and(|it| it.exit.is_none())
                        };
                        if !runs(&thread.borrow()) {
                            break;
                        }
                        change.await;
                    }
                };
                let _ = timeout(CHAT_EXIT_LIMIT, told).await;
                None
            }
            Err(why) => Some(why.to_owned()),
        };
        let end = ProcessEnd {
            error,
            ..ProcessEnd::default()
        };
        let ended = vec![Fact::ProcessEnded(end)];
        thread.borrow_mut().record_of(proc_num, ended)
    }

    /// The CLI is gone, so what its log says by now is all there is.
    async fn end(&self, thread: &Shared, error: Option<String>, end: ProcessEnd) -> io::Result<()> {
        self.take_in(thread).await?;
        while thread.borrow().behind {
            self.take_in(thread).await?;
        }
        {
            let mut thread = thread.borrow_mut();
            let end = ProcessEnd {
                error,
                cancelled: thread.state.process.cancelling,
                ..end
            };
            thread.end_process(end)?;
        }
        self.follow_up();
        Ok(())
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
                thread.record_path(),
            )
        };
        spawn_blocking(move || clean_up(&attempt_id, &record)).await?
    }
}

/// The record of a chat's CLI, or why there will never be one.
async fn started_chat(
    thread: &Shared,
    proc_num: u32,
) -> io::Result<Result<AttemptRecord, &'static str>> {
    let (attempt_id, path, changed) = {
        let thread = thread.borrow();
        let process = thread.state.running_process(proc_num);
        let attempt_id = process.map(|it| it.attempt_id.clone()).unwrap_or_default();
        let path = thread.process_file(proc_num, "pid");
        (attempt_id, path, thread.changed.clone())
    };
    let start_by = Instant::now() + CHAT_START_LIMIT;
    let mut pause = Duration::from_millis(10);
    let mut why = "the TUI couldn't be started";
    loop {
        let change = changed.notified();
        match read_attempt(&path) {
            Ok(AttemptFile::Started(record)) => return Ok(Ok(record)),
            Ok(AttemptFile::Claimed(_)) => return Ok(Err(why)),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            Err(_) if Instant::now() >= start_by => {
                // Whichever is there first stands: this claim, or the record of a late start.
                why = "the TUI didn't start in 30 seconds";
                let (attempt_id, path) = (attempt_id.clone(), path.clone());
                let claim = move || cleanup_attempt(&attempt_id, &path, Duration::ZERO);
                let claimed = spawn_blocking(claim).await?;
                claimed.map_err(io::Error::other)?;
            }
            Err(_) => {
                // Its client says when, unless that was killed or found no daemon.
                let _ = timeout_at(start_by.min(Instant::now() + pause), change).await;
                pause = (pause * 2).min(Duration::from_secs(1));
            }
        }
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

async fn until(moment: Option<Instant>) {
    match moment {
        Some(moment) => sleep_until(moment).await,
        None => std::future::pending().await,
    }
}

fn decline_unanswered(thread: &Shared) -> io::Result<()> {
    let mut thread = thread.borrow_mut();
    let Some(oldest) = thread.state.process.permissions.first() else {
        return Ok(());
    };
    let command = CommandKind::Answer {
        request_id: oldest.id.clone(),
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
