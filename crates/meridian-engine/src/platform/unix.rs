#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod os;

use super::{KILL_WAIT, PAUSE_AFTER_PUBLISH, PAUSE_BEFORE_PUBLISH, pause_file, poll};
use crate::record::{self, AttemptFile, AttemptRecord, temporary_beside};
use crate::{
    ATTEMPT_VARIABLE, AttemptSpec, BlockReason, BlockedProcess, CleanupOutcome, EngineError,
    ExitOutcome, LaunchMode, Leftover,
};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::null;
use std::time::Duration;

/// A process's number means it only together with when it started.
#[derive(Debug, Clone, Copy)]
struct RunningProcess {
    pid: u32,
    ppid: u32,
    started: u64,
}

fn check(result: i32) -> io::Result<i32> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        result => Ok(result),
    }
}

// --- Starting a CLI ---

/// Everything the forked child needs, built before the fork: after it, it may not allocate.
struct Child {
    program: CString,
    argv: Vec<CString>,
    envp: Vec<CString>,
    cwd: Option<CString>,
    record: CString,
    temporary: CString,
    /// The record up to the PID, with room for the rest.
    json: Vec<u8>,
    contained: bool,
    /// Each file to wait on, and the one that says the child waits.
    pause_before: Option<[CString; 2]>,
    pause_after: Option<[CString; 2]>,
}

fn c_string(text: impl AsRef<OsStr>) -> io::Result<CString> {
    Ok(CString::new(text.as_ref().as_bytes())?)
}

fn pause(variable: &str) -> io::Result<Option<[CString; 2]>> {
    pause_file(variable)
        .map(|file| {
            let mut reached = file.clone();
            reached.push(".reached");
            Ok([c_string(file)?, c_string(reached)?])
        })
        .transpose()
}

impl Child {
    fn new(spec: &AttemptSpec) -> io::Result<Self> {
        let record = std::path::absolute(&spec.record_path)?;
        let mut json = format!(
            r#"{{"started":{{"attempt_id":{},"mode":{},"birth":"{}"#,
            serde_json::to_string(&spec.attempt_id)?,
            serde_json::to_string(&spec.mode)?,
            os::birth_prefix()?,
        )
        .into_bytes();
        json.reserve(64);
        let mut argv = vec![c_string(&spec.program)?];
        for arg in &spec.args {
            argv.push(c_string(arg)?);
        }
        let entries = spec.env.iter().map(|(name, value)| {
            let mut entry = name.clone();
            entry.push("=");
            entry.push(value);
            c_string(entry)
        });
        Ok(Self {
            program: c_string(&spec.program)?,
            argv,
            envp: entries.collect::<io::Result<_>>()?,
            cwd: spec.cwd.as_ref().map(c_string).transpose()?,
            temporary: c_string(temporary_beside(&record))?,
            record: c_string(record)?,
            json,
            contained: spec.mode == LaunchMode::Contained,
            pause_before: pause(PAUSE_BEFORE_PUBLISH)?,
            pause_after: pause(PAUSE_AFTER_PUBLISH)?,
        })
    }
}

/// What the child was doing when it failed, by its place in this list.
const STEPS: [&str; 4] = [
    "prepare the CLI's process",
    "publish the CLI's record",
    CLAIMED,
    "execute the CLI",
];
const CLAIMED: &str = "claimed";

pub fn launch(
    spec: &AttemptSpec,
) -> Result<(AttemptRecord, Process, [Option<File>; 3]), EngineError> {
    let at = |step| move |source| EngineError::Start { step, source };
    let mut child = Child::new(spec).map_err(at(STEPS[0]))?;
    let pointers = |strings: &[CString]| -> Vec<*const libc::c_char> {
        strings
            .iter()
            .map(|it| it.as_ptr())
            .chain([null()])
            .collect()
    };
    let (argv, envp) = (pointers(&child.argv), pointers(&child.envp));

    let mut ours = [None, None, None];
    let mut theirs: [Option<OwnedFd>; 3] = [None, None, None];
    let piped = [spec.stdin_piped, spec.stdout_piped, spec.stderr_piped];
    for (stream, piped) in piped.into_iter().enumerate() {
        if piped {
            let (reader, writer) = io::pipe()?;
            let (reader, writer) = (OwnedFd::from(reader), OwnedFd::from(writer));
            let (our, their) = if stream == 0 {
                (writer, reader)
            } else {
                (reader, writer)
            };
            ours[stream] = Some(File::from(our));
            theirs[stream] = Some(their);
        } else if child.contained {
            let null = OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/null")?;
            theirs[stream] = Some(null.into());
        }
    }
    let descriptors = theirs
        .each_ref()
        .map(|it| it.as_ref().map(|fd| fd.as_raw_fd()));
    // Closed by the CLI's exec; whatever the child writes before says why there won't be one.
    let (mut status, status_writer) = io::pipe()?;

    // SAFETY: the child only runs `become_cli`, which keeps to async-signal-safe calls and never
    // returns. Everything it points into was built above and lives in its copy of the memory.
    let pid = unsafe {
        let pid = check(libc::fork())?;
        if pid == 0 {
            become_cli(
                &mut child,
                &argv,
                &envp,
                descriptors,
                status_writer.as_raw_fd(),
            );
        }
        pid
    };
    drop((status_writer, theirs));
    let mut failure = Vec::new();
    let started = status
        .read_to_end(&mut failure)
        .map_err(EngineError::from)
        .and_then(|_| match failure.as_slice() {
            // It may also have been killed before it got as far as its record.
            [] => match record::read(&spec.record_path) {
                Ok(AttemptFile::Started(record)) if record.pid == pid as u32 => Ok(record),
                Ok(_) => Err(EngineError::AttemptClaimed),
                Err(error) => Err(at(STEPS[1])(error)),
            },
            [step, errno @ ..] => match STEPS[usize::from(*step)] {
                CLAIMED => Err(EngineError::AttemptClaimed),
                step => {
                    let errno = errno.try_into().map_or(0, i32::from_ne_bytes);
                    Err(at(step)(io::Error::from_raw_os_error(errno)))
                }
            },
        });
    let process = started.and_then(|record| {
        let started = started_this_boot(&record.birth)?;
        let process = Process {
            pid: record.pid,
            started: started.ok_or(io::Error::from(io::ErrorKind::InvalidData))?,
            contained: child.contained,
        };
        Ok((record, process, ours))
    });
    if process.is_err() {
        // SAFETY: it is this process's own child and wasn't collected, so the number is still its.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        collect(pid as u32);
    }
    process
}

/// The child's whole life before the CLI's.
///
/// # Safety
/// Only for the child of a fork, where nothing here may allocate, lock or panic.
unsafe fn become_cli(
    child: &mut Child,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    stdio: [Option<RawFd>; 3],
    status: RawFd,
) -> ! {
    // SAFETY: as this function's.
    unsafe {
        let mut status = status;
        let mut step = 0;
        let Err(error) = try_become_cli(child, argv, envp, stdio, &mut status, &mut step);
        let mut message = [step; 5];
        message[1..].copy_from_slice(&error.raw_os_error().unwrap_or(0).to_ne_bytes());
        libc::write(status, message.as_ptr().cast(), message.len());
        libc::_exit(126)
    }
}

/// # Safety
/// As [`become_cli`].
unsafe fn try_become_cli(
    child: &mut Child,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    stdio: [Option<RawFd>; 3],
    status: &mut RawFd,
    step: &mut u8,
) -> io::Result<Infallible> {
    const STATUS: RawFd = 3;
    // SAFETY: as this function's; every pointer is to a NUL-terminated string or array in `child`.
    unsafe {
        // An ignored signal stays ignored across exec, and the caller may ignore some of them.
        for signal in 1..32 {
            libc::signal(signal, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());

        // First out of the way of 0 to 3, where the caller's own may be.
        let mut moved = [None; 3];
        for (to, from) in moved.iter_mut().zip(stdio) {
            if let Some(from) = from {
                *to = Some(check(libc::fcntl(from, libc::F_DUPFD_CLOEXEC, 10))?);
            }
        }
        *status = check(libc::fcntl(*status, libc::F_DUPFD_CLOEXEC, 10))?;
        for (stream, from) in (0..).zip(moved) {
            if let Some(from) = from {
                check(libc::dup2(from, stream))?;
            }
        }
        check(libc::dup2(*status, STATUS))?;
        *status = STATUS;
        check(libc::fcntl(STATUS, libc::F_SETFD, libc::FD_CLOEXEC))?;
        // Now, not at exec: a child that never gets there would hold its dead parent's lock.
        os::close_from(STATUS + 1);

        if child.contained {
            check(libc::setsid())?;
        }
        if let Some(cwd) = &child.cwd {
            check(libc::chdir(cwd.as_ptr()))?;
        }

        *step = 1;
        wait_while_paused(&child.pause_before);
        let (started, pid) = (os::own_start()?, libc::getpid());
        write!(child.json, r#"{started}","pid":{pid}}}}}"#)?;
        let linked = write_new(&child.temporary, &child.json)
            .and_then(|()| check(libc::link(child.temporary.as_ptr(), child.record.as_ptr())));
        libc::unlink(child.temporary.as_ptr());
        if let Err(error) = linked {
            if error.raw_os_error() == Some(libc::EEXIST) {
                *step = 2;
            }
            return Err(error);
        }

        *step = 3;
        wait_while_paused(&child.pause_after);
        libc::execve(child.program.as_ptr(), argv.as_ptr(), envp.as_ptr());
        Err(io::Error::last_os_error())
    }
}

/// Async-signal-safe.
fn write_new(path: &CStr, bytes: &[u8]) -> io::Result<()> {
    let flags = libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_CLOEXEC;
    // SAFETY: `path` is NUL-terminated, and the kernel reads only the bytes it is given.
    unsafe {
        let fd = check(libc::open(path.as_ptr(), flags, 0o666))?;
        let written = libc::write(fd, bytes.as_ptr().cast(), bytes.len());
        let result = if written < 0 {
            Err(io::Error::last_os_error())
        } else if written as usize != bytes.len() {
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        } else {
            check(libc::fsync(fd)).map(drop)
        };
        let closed = check(libc::close(fd)).map(drop);
        result.and(closed)
    }
}

/// Async-signal-safe.
fn wait_while_paused(pause: &Option<[CString; 2]>) {
    let Some([file, reached]) = pause else { return };
    let mut text = [0u8; 16];
    let mut rest = &mut text[..];
    // SAFETY: `getpid` can't fail; `access` and `nanosleep` only read what they are given.
    unsafe {
        let _ = writeln!(rest, "{}", libc::getpid());
        let unused = rest.len();
        let _ = write_new(reached, &text[..text.len() - unused]);
        let interval = libc::timespec {
            tv_sec: 0,
            tv_nsec: 5_000_000,
        };
        while libc::access(file.as_ptr(), libc::F_OK) == 0 {
            libc::nanosleep(&interval, std::ptr::null_mut());
        }
    }
}

/// Async-signal-safe.
fn close_each_from(first: RawFd) {
    // SAFETY: closing a number that isn't open does nothing.
    unsafe {
        for fd in first..libc::getdtablesize() {
            libc::close(fd);
        }
    }
}

// --- Ending a CLI ---

#[derive(Debug)]
pub struct Process {
    pid: u32,
    started: u64,
    contained: bool,
}

impl Process {
    /// Doesn't collect the exit, so the number stays taken.
    pub fn exited(&self) -> io::Result<Option<ExitOutcome>> {
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        // SAFETY: `info` is plain data the kernel fills in; zero is its "nothing exited" answer.
        let (pid, reason, status) = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            check(libc::waitid(libc::P_PID, self.pid, &mut info, flags))?;
            (info.si_pid(), info.si_code, info.si_status())
        };
        let by_exit = reason == libc::CLD_EXITED;
        Ok((pid != 0).then_some(ExitOutcome {
            code: by_exit.then_some(status),
            signal: (!by_exit).then_some(status),
            killed: 0,
        }))
    }

    pub fn stop(&self) -> io::Result<()> {
        os::signal(self.pid, self.started, libc::SIGINT).map(drop)
    }

    /// `None` when it still runs.
    pub fn end(&self, stdin: Option<File>, grace: Duration) -> io::Result<Option<ExitOutcome>> {
        let mut tree = Tree::new(self.pid, self.started);
        if self.contained {
            tree.grow()?;
        }
        drop(stdin);
        let mut exit = poll(grace, || {
            let exit = self.exited()?;
            // Every time: once the CLI has exited, nothing leads to a tool it started meanwhile.
            if self.contained {
                tree.grow()?;
            }
            Ok(exit)
        })?;
        if self.contained {
            tree.kill()?;
            exit = poll(KILL_WAIT, || self.exited())?;
        }
        if let Some(exit) = &mut exit {
            exit.killed = tree.killed.len();
            collect(self.pid);
        }
        Ok(exit)
    }
}

fn collect(pid: u32) {
    // SAFETY: waits for this process's own child, and a null status is allowed.
    while unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), 0) } == -1
        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
    {}
}

/// A CLI and every descendant seen so far, parents first, by number and start. A tool has a session
/// of its own, so only its parent says whose it is, and only while that parent lives.
struct Tree {
    known: Vec<(u32, u64)>,
    killed: HashSet<u32>,
}

impl Tree {
    fn new(pid: u32, started: u64) -> Self {
        Self {
            known: vec![(pid, started)],
            killed: HashSet::new(),
        }
    }

    fn grow(&mut self) -> io::Result<()> {
        let mut children: HashMap<u32, Vec<(u32, u64)>> = HashMap::new();
        let mut parents = Vec::new();
        for process in all_running()? {
            let identity = (process.pid, process.started);
            children.entry(process.ppid).or_default().push(identity);
            if self.known.contains(&identity) {
                parents.push(process.pid);
            }
        }
        while let Some(parent) = parents.pop() {
            for child in children.remove(&parent).unwrap_or_default() {
                if !self.known.contains(&child) {
                    self.known.push(child);
                    parents.push(child.0);
                }
            }
        }
        Ok(())
    }

    /// Freeze the whole tree, then kill it from the leaves up. Frozen, it can't start more, and no
    /// shell runs its next command because this one was killed. The CLI goes last, so that a
    /// cleanup killed halfway leaves it to be found, and through it the rest.
    fn kill(&mut self) -> io::Result<()> {
        let mut frozen = 0;
        while frozen < self.known.len() {
            for &(pid, started) in &self.known[frozen..] {
                signal_if_allowed(pid, started, libc::SIGSTOP)?;
            }
            frozen = self.known.len();
            self.grow()?;
        }
        for &(pid, started) in self.known.iter().rev() {
            if signal_if_allowed(pid, started, libc::SIGKILL)? {
                self.killed.insert(pid);
            }
        }
        Ok(())
    }
}

/// A tool may have become another user's; the rest of its tree still has to go.
fn signal_if_allowed(pid: u32, started: u64, signal: i32) -> io::Result<bool> {
    match os::signal(pid, started, signal) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(false),
        sent => sent,
    }
}

fn all_running() -> io::Result<Vec<RunningProcess>> {
    let pids = os::all_pids()?;
    // One that can't be read isn't this user's, or has just gone.
    Ok(pids
        .into_iter()
        .filter_map(|pid| os::running(pid).ok()?)
        .collect())
}

/// The start time in a recorded birth. `None` if that was before this boot, which it can't outlive.
fn started_this_boot(birth: &str) -> io::Result<Option<u64>> {
    match birth.strip_prefix(&os::birth_prefix()?) {
        Some(started) => Ok(Some(
            started.parse().map_err(|_| io::ErrorKind::InvalidData)?,
        )),
        None => Ok(None),
    }
}

pub fn cleanup(record: &AttemptRecord, timeout: Duration) -> io::Result<CleanupOutcome> {
    let Some(started) = started_this_boot(&record.birth)? else {
        return Ok(CleanupOutcome::Clean {
            cli_was_alive: false,
            killed: 0,
            leftovers: Vec::new(),
            leftovers_may_be_incomplete: false,
        });
    };
    let contained = record.mode == LaunchMode::Contained;
    let mut tree = Tree::new(record.pid, started);
    let mut cli_was_alive = false;
    let gone = poll(timeout, || {
        if os::running(record.pid)?.is_none_or(|it| it.started != started) {
            return Ok(Some(()));
        }
        cli_was_alive = true;
        if contained {
            tree.kill()?;
        }
        Ok(None)
    })?;
    if gone.is_none() {
        return Ok(CleanupOutcome::Blocked(BlockedProcess {
            pid: record.pid,
            attempt_id: record.attempt_id.clone(),
            reason: if contained {
                BlockReason::CliWontExit
            } else {
                BlockReason::PrimaryStillRunning
            },
        }));
    }
    let marker = format!("{ATTEMPT_VARIABLE}={}", record.attempt_id);
    let mut leftovers = Vec::new();
    let mut leftovers_may_be_incomplete = cfg!(target_os = "macos");
    for process in all_running()? {
        // Just killed, so perhaps not gone yet; and nothing older than the CLI is its tool.
        if tree.killed.contains(&process.pid) || process.started < started {
            continue;
        }
        match os::environment_has(process.pid, marker.as_bytes()) {
            Some(true) => leftovers.push(Leftover {
                pid: process.pid,
                birth: format!("{}{}", os::birth_prefix()?, process.started),
                name: os::name(process.pid),
            }),
            Some(false) => {}
            None => leftovers_may_be_incomplete = true,
        }
    }
    Ok(CleanupOutcome::Clean {
        cli_was_alive,
        killed: tree.killed.len(),
        leftovers,
        leftovers_may_be_incomplete,
    })
}

// --- Locks and daemons ---

pub fn open_shared(path: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new().append(true).create(create).open(path)
}

pub fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub fn detach(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> io::Result<()> {
    if os::start_service(image, args, env, log) {
        return Ok(());
    }
    let mut command = Command::new(image);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(match log {
            Some(log) => Stdio::from(open_shared(log, true)?),
            None => Stdio::null(),
        });
    // SAFETY: only async-signal-safe calls. The first child leaves at once, and the second goes on
    // to exec; its failure still reaches `spawn` through the pipe both inherited.
    unsafe {
        command.pre_exec(|| {
            check(libc::setsid())?;
            if check(libc::fork())? > 0 {
                libc::_exit(0);
            }
            Ok(())
        });
    }
    command.spawn()?.wait().map(drop)
}
