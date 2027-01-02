#[cfg(target_os = "linux")]
#[path = "linux.rs"]
pub(super) mod os;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod os;
pub use os::open_file;

use super::{KILL_WAIT, Launched, Seat, at, poll, publish};
use crate::record::AttemptRecord;
use crate::{
    ATTEMPT_VARIABLE, AttemptSpec, BlockReason, BlockedProcess, CleanupOutcome, EngineError,
    ExitOutcome, LaunchMode, Leftover,
};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::ptr::null;
use std::time::{Duration, Instant};

/// How often ending a CLI looks for new tools, which reads every process on the machine.
const LOOK_INTERVAL: Duration = Duration::from_millis(300);

/// A process's number means it only together with when it started.
#[derive(Debug, Clone, Copy)]
pub struct RunningProcess {
    pid: u32,
    ppid: u32,
    session: u32,
    /// The one that controls it, by its device.
    terminal: Option<u32>,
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
    cwd: Option<File>,
    contained: bool,
}

fn c_string(text: impl AsRef<OsStr>) -> io::Result<CString> {
    Ok(CString::new(text.as_ref().as_bytes())?)
}

impl Child {
    fn new(spec: &AttemptSpec, cwd: Option<File>) -> io::Result<Self> {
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
            cwd,
            contained: spec.mode == LaunchMode::Contained,
        })
    }
}

/// The reading and the writing end, never as 0 to 2, even where this program has closed its own
/// streams: what it then prints would go into the pipe.
fn pipe() -> io::Result<(File, File)> {
    let above_streams = |end: OwnedFd| -> io::Result<File> {
        // SAFETY: the descriptor returned is new and nothing else owns it.
        unsafe {
            let end = check(libc::fcntl(end.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3))?;
            Ok(File::from_raw_fd(end))
        }
    };
    let (reader, writer) = io::pipe()?;
    Ok((above_streams(reader.into())?, above_streams(writer.into())?))
}

/// What the child was doing when it failed, by its place in this list.
const STEPS: [&str; 2] = ["prepare the CLI's process", "execute the CLI"];

/// The byte that lets the child become the CLI. Without it, it never does.
const GO: u8 = b'G';

pub fn launch(spec: &AttemptSpec) -> Result<Launched, EngineError> {
    let cwd = spec.cwd.as_deref().map(os::open_directory).transpose();
    let cwd = cwd.map_err(at(
        "open the directory to start in, without following a link",
    ))?;
    let child = Child::new(spec, cwd).map_err(at(STEPS[0]))?;
    let pointers = |strings: &[CString]| -> Vec<*const libc::c_char> {
        strings
            .iter()
            .map(|it| it.as_ptr())
            .chain([null()])
            .collect()
    };
    let (argv, envp) = (pointers(&child.argv), pointers(&child.envp));

    let mut ours = [None, None, None];
    let mut theirs: [Option<File>; 3] = [None, None, None];
    let piped = [spec.stdin_piped, spec.stdout_piped, spec.stderr_piped];
    for (stream, piped) in piped.into_iter().enumerate() {
        if piped {
            let (reader, writer) = pipe()?;
            let (our, their) = if stream == 0 {
                (writer, reader)
            } else {
                (reader, writer)
            };
            ours[stream] = Some(our);
            theirs[stream] = Some(their);
        } else if child.contained {
            let null = OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/null")?;
            theirs[stream] = Some(null);
        }
    }
    // Closed without the byte, by this program or by its death, it ends the child.
    let (go_reader, mut go) = pipe()?;
    // Closed by the CLI's exec; whatever the child writes before says why there won't be one.
    let (mut status, status_writer) = pipe()?;
    let [stdin, stdout, stderr] = theirs
        .each_ref()
        .map(|it| it.as_ref().map(|fd| fd.as_raw_fd()));
    let (go_fd, status_fd) = (go_reader.as_raw_fd(), status_writer.as_raw_fd());
    let descriptors = [stdin, stdout, stderr, Some(go_fd), Some(status_fd)];

    // SAFETY: the child only runs `become_cli`, which keeps to async-signal-safe calls and never
    // returns. Everything it points into was built above and lives in its copy of the memory.
    let pid = unsafe {
        let pid = check(libc::fork())?;
        if pid == 0 {
            become_cli(&child, &argv, &envp, descriptors, status_fd);
        }
        pid as u32
    };
    drop((go_reader, status_writer, theirs));
    let started = (|| {
        let Some(process) = os::running(pid)? else {
            read_failure(&mut status)?;
            return Err(at(STEPS[0])(io::ErrorKind::BrokenPipe.into()));
        };
        let birth = format!("{}{}", os::birth_prefix()?, process.started);
        let record = publish(spec, pid, birth)?;
        let sent = go.write_all(&[GO]);
        let runs = read_failure(&mut status).and_then(|()| sent.map_err(at(STEPS[1])));
        runs?;
        let process = Process {
            pid,
            started: process.started,
            contained: child.contained,
        };
        Ok(Launched {
            record,
            process,
            streams: ours,
        })
    })();
    if started.is_err() {
        // SAFETY: it is this process's own child and wasn't collected, so the number is still its.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        collect(pid);
    }
    started
}

/// Wait until the child is the CLI or has ended, and report the failure it wrote, if any.
fn read_failure(status: &mut File) -> Result<(), EngineError> {
    let mut failure = Vec::new();
    status.read_to_end(&mut failure)?;
    let [step, errno @ ..] = failure.as_slice() else {
        return Ok(());
    };
    let errno = errno.try_into().map_or(0, i32::from_ne_bytes);
    let error = io::Error::from_raw_os_error(errno);
    Err(at(STEPS[usize::from(*step)])(error))
}

/// The child's whole life before the CLI's.
///
/// # Safety
/// Only for the child of a fork, where nothing here may allocate, lock or panic.
unsafe fn become_cli(
    child: &Child,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    descriptors: [Option<RawFd>; 5],
    mut status: RawFd,
) -> ! {
    // SAFETY: as this function's.
    unsafe {
        let mut step = 0;
        let Err(error) = try_become_cli(child, argv, envp, descriptors, &mut status, &mut step);
        let mut message = [step; 5];
        message[1..].copy_from_slice(&error.raw_os_error().unwrap_or(0).to_ne_bytes());
        libc::write(status, message.as_ptr().cast(), message.len());
        libc::_exit(126)
    }
}

/// `descriptors` become 0 to 4: the CLI's three streams, the go pipe and the status pipe.
///
/// # Safety
/// As [`become_cli`].
unsafe fn try_become_cli(
    child: &Child,
    argv: &[*const libc::c_char],
    envp: &[*const libc::c_char],
    descriptors: [Option<RawFd>; 5],
    status: &mut RawFd,
    step: &mut u8,
) -> io::Result<Infallible> {
    const GO_PIPE: RawFd = 3;
    const STATUS: RawFd = 4;
    // SAFETY: as this function's; every pointer is to a NUL-terminated string or array in `child`.
    unsafe {
        // An ignored signal stays ignored across exec, and the caller may ignore some of them.
        for signal in 1..32 {
            libc::signal(signal, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());

        if let Some(cwd) = &child.cwd {
            check(libc::fchdir(cwd.as_raw_fd()))?;
        }

        // First out of the way of 0 to 4, where the caller's own may be.
        let mut moved = [None; 5];
        for (to, from) in moved.iter_mut().zip(descriptors) {
            if let Some(from) = from {
                *to = Some(check(libc::fcntl(from, libc::F_DUPFD_CLOEXEC, 10))?);
            }
        }
        *status = moved[STATUS as usize].unwrap_or(*status);
        for (to, from) in (0..).zip(moved) {
            if let Some(from) = from {
                loop {
                    let result = libc::dup2(from, to);
                    if result == -1
                        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
                    {
                        continue;
                    }
                    check(result)?;
                    break;
                }
            }
        }
        *status = STATUS;
        for fd in [GO_PIPE, STATUS] {
            check(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        }
        // Now, not at exec. While this child is held it would keep its dead parent's lock, and the
        // writing end of a go pipe, its own or another launch's, which then never reads as closed.
        os::close_from(STATUS + 1);
        // So too for a stream the caller doesn't have, where something else of its may be: a lock,
        // or a pipe another launch has just made. Only what isn't a stream is marked like this.
        for stream in 0..GO_PIPE {
            let flags = libc::fcntl(stream, libc::F_GETFD);
            if flags != -1 && flags & libc::FD_CLOEXEC != 0 {
                libc::close(stream);
            }
        }

        if child.contained {
            check(libc::setsid())?;
        }

        *step = 1;
        let mut byte = 0u8;
        let length = loop {
            let n = libc::read(GO_PIPE, (&raw mut byte).cast(), 1);
            if n == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break n;
        };
        if check(length as i32)? != 1 || byte != GO {
            libc::_exit(126);
        }
        libc::execve(child.program.as_ptr(), argv.as_ptr(), envp.as_ptr());
        Err(io::Error::last_os_error())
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
        let (reason, status) = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            check(libc::waitid(libc::P_PID, self.pid, &mut info, flags))?;
            (info.si_code, info.si_status())
        };
        let (code, signal) = match reason {
            libc::CLD_EXITED => (Some(status), None),
            libc::CLD_KILLED | libc::CLD_DUMPED => (None, Some(status)),
            // macOS also answers for a child that was suspended and goes on, though not asked to.
            _ => return Ok(None),
        };
        Ok(Some(ExitOutcome {
            code,
            signal,
            killed: 0,
        }))
    }

    /// Collects the exit. Not with `waitid`, which macOS ends when a suspended child goes on.
    pub fn wait(&self) -> io::Result<ExitOutcome> {
        let mut status = 0;
        // SAFETY: `status` outlives the call.
        while let Err(error) = check(unsafe { libc::waitpid(self.pid as i32, &mut status, 0) }) {
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        Ok(ExitOutcome {
            code: libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status)),
            signal: libc::WIFSIGNALED(status).then(|| libc::WTERMSIG(status)),
            killed: 0,
        })
    }

    pub fn interrupt(&self) -> Result<(), EngineError> {
        os::signal(self.pid, self.started, libc::SIGINT)?;
        Ok(())
    }

    /// `None` when it still runs.
    pub fn end(&self, stdin: Option<File>, grace: Duration) -> io::Result<Option<ExitOutcome>> {
        let mut tree = Tree::new(self.pid, self.started);
        if self.contained {
            tree.grow()?;
        }
        drop(stdin);
        let mut looked = Instant::now();
        let mut exit = poll(grace, || {
            let exit = self.exited()?;
            // Once the CLI has exited, nothing leads to a tool it started meanwhile.
            if self.contained && looked.elapsed() >= LOOK_INTERVAL {
                tree.grow()?;
                looked = Instant::now();
            }
            Ok(exit)
        })?;
        if self.contained {
            // This looks once more before it kills anything.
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

pub fn own_birth() -> io::Result<String> {
    let own = os::running(std::process::id())?.ok_or(io::ErrorKind::NotFound)?;
    Ok(format!("{}{}", os::birth_prefix()?, own.started))
}

pub fn running_since(pid: u32) -> io::Result<Option<Duration>> {
    let running = os::running(pid)?;
    running.map(|it| os::since(it.started)).transpose()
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

/// Whether the process born then still runs.
pub fn is_running(pid: u32, birth: &str) -> io::Result<bool> {
    let started = started_this_boot(birth)?;
    Ok(started.is_some() && os::running(pid)?.map(|it| it.started) == started)
}

/// The process and those above it, nearest first, up to one that the system doesn't show: macOS shows no
/// other user's. An error of the kind `NotFound` when it has ended.
pub fn lineage(pid: u32) -> io::Result<Vec<RunningProcess>> {
    let mut child = os::running(pid)?.ok_or(io::ErrorKind::NotFound)?;
    let mut lineage = vec![child];
    while child.ppid != 0 {
        let parent = os::running(child.ppid)?;
        // A process that ends leaves its children to another, and its number to anyone. So this was the
        // parent only if the child still says so. Otherwise it is asked anew who is above.
        let still = os::running(child.pid)?;
        if still.is_none_or(|it| (it.started, it.ppid) != (child.started, child.ppid)) {
            return self::lineage(pid);
        }
        let Some(parent) = parent else { break };
        lineage.push(parent);
        child = parent;
    }
    Ok(lineage)
}

pub fn is_recorded(process: &RunningProcess, record: &AttemptRecord) -> io::Result<bool> {
    let is_it = process.pid == record.pid;
    Ok(is_it && started_this_boot(&record.birth)? == Some(process.started))
}

/// Of the first of these, seen from the CLI, which is the last.
pub fn seat(lineage: &[RunningProcess]) -> io::Result<Seat> {
    let (caller, cli) = (lineage[0], lineage[lineage.len() - 1]);
    if caller.terminal.is_none() {
        return Ok(Seat::Nowhere);
    }
    if caller.terminal == cli.terminal {
        return Ok(Seat::AtTheCli);
    }
    // Whoever gets a terminal of its own has a session of its own, and what began that is no part of it.
    let opener = lineage.iter().find(|it| it.session != caller.session);
    // A CLI can be several programs, as npm's Codex is.
    let is_cli = |it: &RunningProcess| {
        it.pid == cli.pid || it.terminal.is_none() && it.session == cli.session
    };
    Ok(Seat::Own {
        opened_by_cli: opener.is_some_and(is_cli),
    })
}

pub fn wait_for_exit(record: &AttemptRecord) -> io::Result<()> {
    match started_this_boot(&record.birth)? {
        Some(started) => os::wait_for_exit(record.pid, started),
        None => Ok(()),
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
    let cli_runs = || is_running(record.pid, &record.birth);
    let cli_was_alive = cli_runs()?;
    if cli_was_alive && contained {
        tree.kill()?;
    }
    let gone = poll(timeout, || Ok((!cli_runs()?).then_some(())))?;
    if gone.is_none() {
        return Ok(CleanupOutcome::Blocked(BlockedProcess {
            pid: record.pid,
            attempt_id: record.attempt_id.clone(),
            reason: if contained {
                BlockReason::CliWontExit
            } else {
                BlockReason::NativeTuiStillRunning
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
