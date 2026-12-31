use super::{KILL_WAIT, Launched, Seat, at, poll, publish};
use crate::record::AttemptRecord;
use crate::windows_process::{Creation, check, null_stream, own};
use crate::{
    AttemptSpec, BlockReason, BlockedProcess, CleanupOutcome, EngineError, ExitOutcome, LaunchMode,
};
use std::fs::File;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, PROCESSINFOCLASS, ProcessBasicInformation,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, INVALID_HANDLE_VALUE,
    RtlNtStatusToDosError, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess, GetExitCodeProcess, GetProcessTimes,
    INFINITE, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_BASIC_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ResumeThread, TerminateProcess,
    WaitForSingleObject,
};

/// `ProcessConsoleHostProcess`, which windows-sys doesn't have.
const PROCESS_CONSOLE_HOST_PROCESS: PROCESSINFOCLASS = 49;

// --- Starting a CLI ---

#[derive(Debug)]
struct Job(OwnedHandle);

impl Job {
    /// Everything in it ends with its last handle, which only this program holds.
    fn new() -> io::Result<Self> {
        // SAFETY: null asks for default security and no name; the handle returned is new.
        let job = Self(unsafe { own(CreateJobObjectW(null(), null()))? });
        job.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        Ok(job)
    }

    fn set_limits(&self, flags: JOB_OBJECT_LIMIT) -> io::Result<()> {
        // SAFETY: `limits` is plain data of the type and size this class asks for.
        unsafe {
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = flags;
            check(SetInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ))
        }
    }

    fn running(&self) -> io::Result<usize> {
        // SAFETY: `counts` is plain data of the type and size this class fills in.
        unsafe {
            let mut counts: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
            check(QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut counts).cast(),
                size_of_val(&counts) as u32,
                null_mut(),
            ))?;
            Ok(counts.ActiveProcesses as usize)
        }
    }

    fn terminate(&self) -> io::Result<()> {
        // SAFETY: the handle is open.
        check(unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) })
    }
}

/// A copy of this program's own stream, or an empty one where it has none.
fn own_stream(stream: usize) -> io::Result<OwnedHandle> {
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let handle = [stdin.as_handle(), stdout.as_handle(), stderr.as_handle()][stream];
    let raw = handle.as_raw_handle();
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return null_stream();
    }
    handle.try_clone_to_owned()
}

pub fn launch(spec: &AttemptSpec) -> Result<Launched, EngineError> {
    let mut ours = [None, None, None];
    let piped = [spec.stdin_piped, spec.stdout_piped, spec.stderr_piped];
    let mut stream = |stream: usize| -> io::Result<OwnedHandle> {
        if piped[stream] {
            let (reader, writer) = io::pipe()?;
            let (reader, writer) = (OwnedHandle::from(reader), OwnedHandle::from(writer));
            let (our, their) = if stream == 0 {
                (writer, reader)
            } else {
                (reader, writer)
            };
            ours[stream] = Some(File::from(our));
            Ok(their)
        } else if spec.mode == LaunchMode::NativeTui {
            own_stream(stream)
        } else {
            null_stream()
        }
    };
    let stdio = [stream(0)?, stream(1)?, stream(2)?];
    // From here on, any failure drops the job, which ends the process before it ran anything.
    let job = Job::new().map_err(at("contain the CLI"))?;
    let no_window = match spec.mode {
        LaunchMode::Contained => CREATE_NO_WINDOW,
        LaunchMode::NativeTui => 0,
    };
    let created = Creation {
        program: &spec.program,
        args: &spec.args,
        env: &spec.env,
        cwd: spec.cwd.as_deref(),
        stdio,
        job: Some(job.0.as_handle()),
        flags: CREATE_SUSPENDED | no_window,
    }
    .create()
    .map_err(at("create the CLI's process"))?;

    let record = publish(spec, created.pid, birth(&created.process)?)?;
    // SAFETY: the thread's handle is open.
    if unsafe { ResumeThread(created.thread.as_raw_handle()) } == u32::MAX {
        return Err(at("run the CLI")(io::Error::last_os_error()));
    }
    let job = match spec.mode {
        LaunchMode::Contained => Some(job),
        LaunchMode::NativeTui => {
            // A daemon started from inside it can leave it too.
            job.set_limits(JOB_OBJECT_LIMIT_BREAKAWAY_OK)
                .map_err(at("let the CLI outlive this"))?;
            None
        }
    };
    let process = created.process;
    Ok(Launched {
        record,
        process: Process { process, job },
        streams: ours,
    })
}

// --- Ending a CLI ---

/// To read. No CLI is confined here, so it doesn't matter what a link does meanwhile.
pub fn open_file(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn own_birth() -> io::Result<String> {
    // SAFETY: a constant that names this process and is never closed.
    birth(&unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) })
}

/// Only Python Meridian's records need it, and that doesn't run here.
pub fn running_since(_pid: u32) -> io::Result<Option<Duration>> {
    Ok(None)
}

fn birth(process: &impl AsRawHandle) -> io::Result<String> {
    Ok(born(process)?.to_string())
}

/// In 100 ns since 1601.
fn born(process: &impl AsRawHandle) -> io::Result<u64> {
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the handle is open and all four outlive the call.
    unsafe {
        check(GetProcessTimes(
            process.as_raw_handle(),
            created,
            exited,
            kernel,
            user,
        ))?;
    }
    Ok(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

fn has_exited(process: &OwnedHandle) -> io::Result<bool> {
    exits_within(process, 0)
}

fn exits_within(process: &OwnedHandle, milliseconds: u32) -> io::Result<bool> {
    // SAFETY: the handle is open.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), milliseconds) } {
        WAIT_FAILED => Err(io::Error::last_os_error()),
        result => Ok(result == WAIT_OBJECT_0),
    }
}

fn terminate(process: &OwnedHandle) -> io::Result<()> {
    // SAFETY: the handle is open.
    let result = check(unsafe { TerminateProcess(process.as_raw_handle(), 1) });
    // It is refused for a process that is already ending.
    match result {
        Err(error) if is(&error, ERROR_ACCESS_DENIED) => Ok(()),
        result => result,
    }
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

#[derive(Debug)]
pub struct Process {
    process: OwnedHandle,
    /// Absent for a native TUI, whose job was let go.
    job: Option<Job>,
}

impl Process {
    pub fn exited(&self) -> io::Result<Option<ExitOutcome>> {
        if !has_exited(&self.process)? {
            return Ok(None);
        }
        let mut code = 0;
        // SAFETY: the handle is open and `code` outlives the call.
        check(unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) })?;
        Ok(Some(ExitOutcome {
            code: Some(code as i32),
            signal: None,
            killed: 0,
        }))
    }

    pub fn wait(&self) -> io::Result<ExitOutcome> {
        exits_within(&self.process, INFINITE)?;
        let exit = self.exited()?;
        Ok(exit.expect("it has just been seen to exit"))
    }

    pub fn interrupt(&self) -> Result<(), EngineError> {
        let job = self
            .job
            .as_ref()
            .ok_or(EngineError::NativeTuiNotInterruptible)?;
        Ok(job.terminate()?)
    }

    /// `None` when it still runs.
    pub fn end(&self, stdin: Option<File>, grace: Duration) -> io::Result<Option<ExitOutcome>> {
        drop(stdin);
        let exit = poll(grace, || self.exited())?;
        let Some(job) = &self.job else {
            return Ok(exit);
        };
        let killed = job.running()?;
        job.terminate()?;
        let exit = poll(KILL_WAIT, || {
            Ok(self.exited()?.filter(|_| matches!(job.running(), Ok(0))))
        })?;
        Ok(exit.map(|exit| ExitOutcome { killed, ..exit }))
    }
}

/// The recorded process, if it is still there.
fn open_recorded(record: &AttemptRecord) -> io::Result<Option<OwnedHandle>> {
    let mut access = PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE;
    if record.mode == LaunchMode::Contained {
        access |= PROCESS_TERMINATE;
    }
    // One of another user has been given the number since: a CLI this user started lets this user open it.
    let Some(process) = open(record.pid, access)? else {
        return Ok(None);
    };
    Ok((birth(&process)? == record.birth).then_some(process))
}

/// While it is open here, no other process is given its number. `None` when there is none, or another user's.
fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> io::Result<Option<OwnedHandle>> {
    // SAFETY: the handle returned is new.
    match unsafe { own(OpenProcess(access, 0, pid)) } {
        Err(error) if is(&error, ERROR_INVALID_PARAMETER) || is(&error, ERROR_ACCESS_DENIED) => {
            Ok(None)
        }
        process => process.map(Some),
    }
}

/// # Safety
/// `T` is plain data, and what the system gives for this class.
unsafe fn query<T>(process: &OwnedHandle, class: PROCESSINFOCLASS) -> io::Result<T> {
    // SAFETY: as this function's; the system writes no more than the size it is given.
    unsafe {
        let mut answer: T = std::mem::zeroed();
        let status = NtQueryInformationProcess(
            process.as_raw_handle(),
            class,
            (&raw mut answer).cast(),
            size_of::<T>() as u32,
            null_mut(),
        );
        match status {
            0.. => Ok(answer),
            _ => Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(status) as i32
            )),
        }
    }
}

/// While it is held here, its number is no other process's.
pub struct Known {
    pid: u32,
    process: OwnedHandle,
}

/// One that has ended is found too, as long as somebody holds on to it.
fn known(pid: u32) -> io::Result<Option<Known>> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE)?;
    Ok(process.map(|process| Known { pid, process }))
}

/// The one that made it. Windows goes on naming that when it has ended. Git Bash runs a program in the place of
/// another by ending that one, as in `env -i`, but holds on to it, so what is above is still found.
fn parent_of(child: &Known) -> io::Result<Option<Known>> {
    // SAFETY: it is what this class gives.
    let about: PROCESS_BASIC_INFORMATION =
        unsafe { query(&child.process, ProcessBasicInformation)? };
    let Some(parent) = known(about.InheritedFromUniqueProcessId as u32)? else {
        return Ok(None);
    };
    // Else a later process was given the number.
    let is_it = born(&parent.process)? <= born(&child.process)?;
    Ok(is_it.then_some(parent))
}

/// The process and those above it, nearest first, up to one that is gone or another user's. An error of the kind
/// `NotFound` when it has ended.
pub fn lineage(pid: u32) -> io::Result<Vec<Known>> {
    let mut lineage = Vec::from_iter(known(pid)?);
    if lineage.is_empty() || has_exited(&lineage[0].process)? {
        return Err(io::ErrorKind::NotFound.into());
    }
    while let Some(parent) = parent_of(&lineage[lineage.len() - 1])? {
        lineage.push(parent);
    }
    Ok(lineage)
}

pub fn is_recorded(it: &Known, record: &AttemptRecord) -> io::Result<bool> {
    Ok(it.pid == record.pid && birth(&it.process)? == record.birth)
}

/// The process that serves its console.
fn console(of: &Known) -> io::Result<Option<u32>> {
    // SAFETY: a number is what this class gives.
    let host: usize = unsafe { query(&of.process, PROCESS_CONSOLE_HOST_PROCESS)? };
    // The lowest two bits say something else.
    let pid = host as u32 & !3;
    Ok((pid != 0).then_some(pid))
}

/// Of the first of these, seen from the CLI, which is the last.
pub fn seat(lineage: &[Known]) -> io::Result<Seat> {
    let (caller, cli) = (&lineage[0], &lineage[lineage.len() - 1]);
    let Some(own) = console(caller)? else {
        return Ok(Seat::Nowhere);
    };
    let clis = console(cli)?;
    if clis == Some(own) {
        return Ok(Seat::AtTheCli);
    }
    // The host of an ordinary console, such as the hidden one that a tool gets, is a child of the first program
    // in it. That of a terminal program is a child of the terminal program, which is in another one or in none.
    let host = known(own)?;
    let Some(opener) = host.map(|it| parent_of(&it)).transpose()?.flatten() else {
        return Ok(Seat::Nowhere);
    };
    let its = console(&opener)?;
    Ok(match its == Some(own) {
        true => Seat::Nowhere,
        // A CLI can be several programs, as npm's Codex is.
        false => Seat::Own {
            opened_by_cli: opener.pid == cli.pid || its.is_some() && its == clis,
        },
    })
}

pub fn wait_for_exit(record: &AttemptRecord) -> io::Result<()> {
    match open_recorded(record)? {
        Some(process) => exits_within(&process, INFINITE).map(drop),
        None => Ok(()),
    }
}

/// The job has normally ended everything already, tools included, so there are no leftovers.
pub fn cleanup(record: &AttemptRecord, timeout: Duration) -> io::Result<CleanupOutcome> {
    let mut cli_was_alive = false;
    let contained = record.mode == LaunchMode::Contained;
    if let Some(process) = open_recorded(record)?
        && !has_exited(&process)?
    {
        cli_was_alive = true;
        if contained {
            terminate(&process)?;
        }
        let gone = poll(timeout, || Ok(has_exited(&process)?.then_some(())))?;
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
    }
    Ok(CleanupOutcome::Clean {
        cli_was_alive,
        killed: usize::from(cli_was_alive && contained),
        leftovers: Vec::new(),
        // Only a native TUI's tools can outlive it, and nothing here looks for them.
        leftovers_may_be_incomplete: !contained,
    })
}
