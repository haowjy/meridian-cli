use super::{KILL_WAIT, at, poll, publish};
use crate::record::AttemptRecord;
use crate::{
    AttemptSpec, BlockReason, BlockedProcess, CleanupOutcome, EngineError, ExitOutcome, LaunchMode,
};
use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_FAILED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
    GetProcessTimes, InitializeProcThreadAttributeList, OpenProcess,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

/// Turn a Win32 `BOOL` into a result. Call it before anything else can change the last error.
fn check(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// # Safety
/// The handle, when it isn't null, is new and nothing else owns it.
unsafe fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as this function's.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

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

fn wide(text: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.as_ref().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in text"));
    }
    wide.push(0);
    Ok(wide)
}

/// Quoted the way the C runtime takes a command line apart again.
fn command_line(program: &Path, args: &[OsString]) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let mut line = OsString::from("\"");
    line.push(program);
    line.push("\"");
    let mut line: Vec<u16> = line.encode_wide().collect();
    for arg in args {
        line.extend([b' ' as u16, QUOTE]);
        let mut backslashes = 0;
        for unit in arg.encode_wide() {
            if unit == QUOTE {
                // Those before a quote count double, and one more keeps the quote itself.
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = if unit == BACKSLASH {
                backslashes + 1
            } else {
                0
            };
            line.push(unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
    if line.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in an argument",
        ));
    }
    line.push(0);
    Ok(line)
}

fn environment_block(env: &[(OsString, OsString)]) -> io::Result<Vec<u16>> {
    // Windows wants it sorted by name, ignoring case.
    let mut sorted: Vec<_> = env.iter().collect();
    sorted.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in sorted {
        let mut entry = name.clone();
        entry.push("=");
        entry.push(value);
        block.extend(wide(entry)?);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

struct Created {
    process: OwnedHandle,
    thread: OwnedHandle,
    pid: u32,
}

struct Creation<'a> {
    program: &'a Path,
    args: &'a [OsString],
    env: &'a [(OsString, OsString)],
    cwd: Option<&'a Path>,
    /// The only handles the process inherits. All different: Windows refuses one listed twice.
    stdio: [OwnedHandle; 3],
    /// The job the process is in from the moment it exists.
    job: &'a Job,
    flags: PROCESS_CREATION_FLAGS,
}

impl Creation<'_> {
    fn create(self) -> io::Result<Created> {
        let program = wide(self.program)?;
        let mut line = command_line(self.program, self.args)?;
        let env = environment_block(self.env)?;
        let cwd = self.cwd.map(wide).transpose()?;
        let stdio = self.stdio.each_ref().map(|it| it.as_raw_handle());
        let job = self.job.0.as_raw_handle();
        // SAFETY: every pointer handed over (the attribute buffer, the handle values, the strings)
        // outlives `CreateProcessW` and the attribute list. The returned handles are new.
        unsafe {
            for handle in stdio {
                let inherit = HANDLE_FLAG_INHERIT;
                check(SetHandleInformation(handle, inherit, inherit))?;
            }
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
            let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
            let attributes = buffer.as_mut_ptr().cast();
            check(InitializeProcThreadAttributeList(
                attributes, 2, 0, &mut size,
            ))?;
            let set = |attribute: u32, value: *const c_void, size: usize| {
                let attribute = attribute as usize;
                let (previous, returned) = (null_mut(), null());
                check(UpdateProcThreadAttribute(
                    attributes, 0, attribute, value, size, previous, returned,
                ))
            };
            let mut created: PROCESS_INFORMATION = std::mem::zeroed();
            let result = (|| {
                let handles = PROC_THREAD_ATTRIBUTE_HANDLE_LIST;
                set(handles, stdio.as_ptr().cast(), size_of_val(&stdio))?;
                let jobs = PROC_THREAD_ATTRIBUTE_JOB_LIST;
                set(jobs, (&raw const job).cast(), size_of_val(&job))?;
                let mut startup: STARTUPINFOEXW = std::mem::zeroed();
                startup.StartupInfo.cb = size_of_val(&startup) as u32;
                startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                startup.StartupInfo.hStdInput = stdio[0];
                startup.StartupInfo.hStdOutput = stdio[1];
                startup.StartupInfo.hStdError = stdio[2];
                startup.lpAttributeList = attributes;
                check(CreateProcessW(
                    program.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    self.flags | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    env.as_ptr().cast(),
                    cwd.as_ref().map_or(null(), |cwd| cwd.as_ptr()),
                    (&raw const startup).cast(),
                    &mut created,
                ))
            })();
            DeleteProcThreadAttributeList(attributes);
            result?;
            Ok(Created {
                process: own(created.hProcess)?,
                thread: own(created.hThread)?,
                pid: created.dwProcessId,
            })
        }
    }
}

fn no_stream() -> io::Result<OwnedHandle> {
    let null = OpenOptions::new().read(true).write(true).open("NUL")?;
    Ok(null.into())
}

/// A copy of this program's own stream, or an empty one where it has none.
fn own_stream(stream: usize) -> io::Result<OwnedHandle> {
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    let handle = [stdin.as_handle(), stdout.as_handle(), stderr.as_handle()][stream];
    let raw = handle.as_raw_handle();
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return no_stream();
    }
    handle.try_clone_to_owned()
}

pub fn launch(
    spec: &AttemptSpec,
) -> Result<(AttemptRecord, Process, [Option<File>; 3]), EngineError> {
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
        } else if spec.mode == LaunchMode::Primary {
            own_stream(stream)
        } else {
            no_stream()
        }
    };
    let stdio = [stream(0)?, stream(1)?, stream(2)?];
    // From here on, any failure drops the job, which ends the process before it ran anything.
    let job = Job::new().map_err(at("contain the CLI"))?;
    let no_window = match spec.mode {
        LaunchMode::Contained => CREATE_NO_WINDOW,
        LaunchMode::Primary => 0,
    };
    let created = Creation {
        program: &spec.program,
        args: &spec.args,
        env: &spec.env,
        cwd: spec.cwd.as_deref(),
        stdio,
        job: &job,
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
        LaunchMode::Primary => {
            job.set_limits(0).map_err(at("let the CLI outlive this"))?;
            None
        }
    };
    let process = created.process;
    Ok((record, Process { process, job }, ours))
}

// --- Ending a CLI ---

/// In 100 ns since 1601.
fn birth(process: &OwnedHandle) -> io::Result<String> {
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
    let time = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    Ok(time.to_string())
}

fn has_exited(process: &OwnedHandle) -> io::Result<bool> {
    // SAFETY: the handle is open.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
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
    /// Absent for a primary, whose job was let go.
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

    pub fn stop(&self) -> Result<(), EngineError> {
        let job = self.job.as_ref().ok_or(EngineError::PrimaryNotStoppable)?;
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
    // SAFETY: the handle returned is new.
    let process = match unsafe { own(OpenProcess(access, 0, record.pid)) } {
        // No such process; or one of another user, who has been given the number since. A CLI this
        // user started lets this user open it.
        Err(error) if is(&error, ERROR_INVALID_PARAMETER) || is(&error, ERROR_ACCESS_DENIED) => {
            return Ok(None);
        }
        process => process?,
    };
    Ok((birth(&process)? == record.birth).then_some(process))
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
                    BlockReason::PrimaryStillRunning
                },
            }));
        }
    }
    Ok(CleanupOutcome::Clean {
        cli_was_alive,
        killed: usize::from(cli_was_alive && contained),
        leftovers: Vec::new(),
        // Only a primary's tools can outlive it, and nothing here looks for them.
        leftovers_may_be_incomplete: !contained,
    })
}
