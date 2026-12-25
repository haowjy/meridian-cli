use crate::{HELPER, Lines, wait_until};
use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK,
    LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
    OpenProcess, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ResumeThread,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

/// Held by a probe that starts a process inheriting every inheritable handle, or that makes one
/// inheritable which such a process must not get by accident.
static INHERITS_EVERYTHING: Mutex<()> = Mutex::new(());

const FIVE_SECONDS: Duration = Duration::from_secs(5);

/// Turn a Win32 `BOOL` into a result. Call it before anything else can change the last error.
fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct Job(OwnedHandle);

impl Job {
    /// A new job whose processes end with its last handle, and may not leave it.
    fn new() -> Self {
        // SAFETY: a successful call returns a new handle that nothing else owns.
        let job = unsafe {
            let handle = CreateJobObjectW(null(), null());
            assert!(!handle.is_null(), "{}", io::Error::last_os_error());
            Self(OwnedHandle::from_raw_handle(handle))
        };
        job.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)
            .expect("set kill-on-close");
        job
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

    fn contains(&self, process: &Process) -> bool {
        in_job(process.0.as_raw_handle(), self.0.as_raw_handle())
    }
}

/// Whether the process is in `job`, or in any job when `job` is null.
fn in_job(process: HANDLE, job: HANDLE) -> bool {
    let mut result = 0;
    // SAFETY: both handles are open and `result` outlives the call.
    unsafe { check(IsProcessInJob(process, job, &mut result)) }.expect("IsProcessInJob");
    result != 0
}

/// An open process, whose number can't be reused while the handle is. Dropping it ends it.
struct Process(OwnedHandle);

impl Process {
    /// Open a process the probe started, while it is known to run.
    fn open(pid: u32) -> Self {
        let access = SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
        // SAFETY: a successful call returns a new handle that nothing else owns.
        unsafe {
            let handle = OpenProcess(access, 0, pid);
            assert!(
                !handle.is_null(),
                "open {pid}: {}",
                io::Error::last_os_error()
            );
            Self(OwnedHandle::from_raw_handle(handle))
        }
    }

    fn exited_within(&self, limit: Duration) -> bool {
        // SAFETY: the handle is open.
        let result =
            unsafe { WaitForSingleObject(self.0.as_raw_handle(), limit.as_millis() as u32) };
        result == WAIT_OBJECT_0
    }

    fn alive(&self) -> bool {
        !self.exited_within(Duration::ZERO)
    }

    fn kill(&self) {
        // SAFETY: the handle is open. It fails on a process that has already ended, which is fine.
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
        assert!(
            self.exited_within(FIVE_SECONDS),
            "TerminateProcess had no effect"
        );
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle is open.
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
    }
}

struct Launched {
    process: Process,
    thread: OwnedHandle,
    lines: Lines,
}

impl Launched {
    fn resume(&self) {
        // SAFETY: the thread handle is open.
        let suspended = unsafe { ResumeThread(self.thread.as_raw_handle()) };
        assert_eq!(
            suspended, 1,
            "the main thread wasn't suspended exactly once"
        );
    }
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn command_line(args: &[&str]) -> Vec<u16> {
    let mut line = format!("\"{HELPER}\"");
    for arg in args {
        line.push_str(&format!(" \"{arg}\""));
    }
    wide(line)
}

/// Create the helper suspended. It inherits its stdout pipe and nothing else, and is in `job`, if
/// there is one, from the moment it exists.
fn launch_suspended(job: Option<&Job>, args: &[&str]) -> Launched {
    let (reader, writer) = io::pipe().expect("a pipe");
    let stdout = writer.as_raw_handle();
    let job = job.map(|job| job.0.as_raw_handle());
    let mut line = command_line(args);
    // SAFETY: every pointer handed over (the attribute buffer, the two handle values, the command
    // line) outlives `CreateProcessW` and the attribute list. The returned handles are new.
    unsafe {
        check(SetHandleInformation(
            stdout,
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        ))
        .unwrap();
        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let attributes = buffer.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(
            attributes, 2, 0, &mut size,
        ))
        .unwrap();
        let set = |attribute: u32, value: *const HANDLE| {
            check(UpdateProcThreadAttribute(
                attributes,
                0,
                attribute as usize,
                value.cast::<c_void>(),
                size_of::<HANDLE>(),
                null_mut(),
                null(),
            ))
            .unwrap_or_else(|error| panic!("attribute {attribute:#x}: {error}"));
        };
        set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &stdout);
        if let Some(job) = &job {
            set(PROC_THREAD_ATTRIBUTE_JOB_LIST, job);
        }

        let mut startup: STARTUPINFOEXW = std::mem::zeroed();
        startup.StartupInfo.cb = size_of_val(&startup) as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdOutput = stdout;
        startup.StartupInfo.hStdError = stdout;
        startup.lpAttributeList = attributes;
        let mut created: PROCESS_INFORMATION = std::mem::zeroed();
        let result = check(CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            null(),
            null(),
            (&raw const startup).cast(),
            &mut created,
        ));
        DeleteProcThreadAttributeList(attributes);
        result.expect("CreateProcessW");
        Launched {
            process: Process(OwnedHandle::from_raw_handle(created.hProcess)),
            thread: OwnedHandle::from_raw_handle(created.hThread),
            lines: Lines::new(reader),
        }
    }
}

#[test]
fn probe_windows_atomic_job_at_creation() {
    let job = Job::new();
    let leader = launch_suspended(Some(&job), &["spawn-child", "30000"]);
    let contained = job.contains(&leader.process);
    probe!("created suspended: already in its job={contained}");
    assert!(contained);
    leader.resume();
    let pids = leader.lines.numbers("READY");
    let child = Process::open(pids[1]);
    let child_contained = job.contains(&child);
    probe!(
        "resumed: leader {} and child {} run, child in the job={child_contained}",
        pids[0],
        pids[1]
    );
    assert!(leader.process.alive() && child.alive() && child_contained);
    drop(job);
    let ended = wait_until(FIVE_SECONDS, || !leader.process.alive() && !child.alive());
    probe!("closed the job's last handle: both ended after {ended:?}");
    assert!(ended.is_some());

    // The same when the holder is killed instead of closing the handle.
    let owner = launch_suspended(None, &["hold-job-and-die"]);
    owner.resume();
    let pids = owner.lines.numbers("READY");
    let child = Process::open(pids[1]);
    assert!(child.alive());
    owner.process.kill();
    let ended = wait_until(FIVE_SECONDS, || !child.alive());
    probe!("killed the process holding the job: its child ended after {ended:?}");
    assert!(ended.is_some());
}

#[test]
fn probe_windows_primary_handoff_clear_kill_on_close() {
    let job = Job::new();
    let primary = launch_suspended(Some(&job), &["sleep", "30000"]);
    assert!(job.contains(&primary.process));
    primary.resume();
    primary.lines.numbers("READY");
    let cleared = job.set_limits(0);
    probe!("cleared kill-on-close on a job in use: {cleared:?}");
    drop(job);
    let survived = !primary.process.exited_within(Duration::from_millis(500));
    probe!("500 ms after the job's last handle closed: primary alive={survived}");
    cleared.expect("SetInformationJobObject refused to clear kill-on-close");
    assert!(survived, "the primary died with its job's handle");
}

#[test]
fn probe_windows_no_breakaway_from_spawn_job() {
    // SAFETY: the pseudo-handle of this process is always valid.
    let ambient = in_job(unsafe { GetCurrentProcess() }, null_mut());
    let outside = launch_suspended(None, &["try-breakaway", HELPER]);
    outside.resume();
    let code = outside.lines.numbers("BREAKAWAY")[0];
    probe!(
        "outside a spawn's job (the tests themselves in some job={ambient}): breakaway error {code}"
    );

    let job = Job::new();
    let inside = launch_suspended(Some(&job), &["try-breakaway", HELPER]);
    inside.resume();
    let code = inside.lines.numbers("BREAKAWAY")[0];
    probe!("inside a spawn's job: breakaway error {code}");
    assert_eq!(code, ERROR_ACCESS_DENIED);

    let worker = launch_suspended(None, &["spawn-child", "30000", "--detach"]);
    worker.resume();
    let daemon = Process::open(worker.lines.numbers("READY")[1]);
    worker.process.kill();
    let survived = !daemon.exited_within(Duration::from_millis(500));
    probe!("worker outside the job killed: the detached process it started alive={survived}");
    assert!(survived);

    // Detaching, unlike breaking away, is allowed inside the job but must not help.
    let inside = launch_suspended(Some(&job), &["spawn-child", "30000", "--detach"]);
    inside.resume();
    let detached = Process::open(inside.lines.numbers("READY")[1]);
    assert!(detached.alive());
    drop(job);
    let ended = wait_until(FIVE_SECONDS, || !detached.alive());
    probe!("detached process started inside the job: ended {ended:?} after the job closed");
    assert!(ended.is_some());
}

fn open_log(path: &Path) -> File {
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
        .expect("open the log")
}

/// Lock one byte near the end of the offset range, far past any log's content.
fn try_lock(log: &File) -> io::Result<()> {
    const OFFSET: u64 = u64::MAX - 2;
    let mut overlapped = OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: OFFSET as u32,
                OffsetHigh: (OFFSET >> 32) as u32,
            },
        },
        hEvent: null_mut(),
    };
    // SAFETY: the handle is open for synchronous I/O, so `overlapped` isn't used after the call.
    unsafe {
        check(LockFileEx(
            log.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        ))
    }
}

/// Start a sleeping helper, with every inheritable handle or with none.
fn launch_sleeper(inherit_handles: bool) -> Process {
    let mut line = command_line(&["sleep", "30000"]);
    // SAFETY: the command line and startup data outlive the call; the returned handles are new.
    unsafe {
        let mut startup: STARTUPINFOEXW = std::mem::zeroed();
        startup.StartupInfo.cb = size_of_val(&startup.StartupInfo) as u32;
        let mut created: PROCESS_INFORMATION = std::mem::zeroed();
        check(CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            inherit_handles.into(),
            CREATE_NO_WINDOW,
            null(),
            null(),
            &startup.StartupInfo,
            &mut created,
        ))
        .expect("CreateProcessW");
        drop(OwnedHandle::from_raw_handle(created.hThread));
        Process(OwnedHandle::from_raw_handle(created.hProcess))
    }
}

#[test]
fn probe_windows_lockfile_not_inherited() {
    let _alone = INHERITS_EVERYTHING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    enum Inherits {
        Nothing,
        OnlyStdout,
        Everything,
    }
    let directory = tempfile::tempdir().unwrap();
    for (inherits, name, must_be_free) in [
        (Inherits::Nothing, "bInheritHandles=FALSE", true),
        (Inherits::OnlyStdout, "HANDLE_LIST of stdout only", true),
        // What goes wrong, if anything does, when the child really gets the lock's handle.
        (
            Inherits::Everything,
            "control, the lock's handle too",
            false,
        ),
    ] {
        let path = directory.path().join("worker.log");
        let held = open_log(&path);
        try_lock(&held).expect("lock the log");
        let refused = try_lock(&open_log(&path)).expect_err("a second lock");
        assert_eq!(refused.raw_os_error(), Some(ERROR_LOCK_VIOLATION as i32));
        // Inheritable, so only the way the child is created can keep the handle from it.
        // SAFETY: the handle is open.
        unsafe {
            check(SetHandleInformation(
                held.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ))
            .unwrap();
        }
        let child = match inherits {
            Inherits::Nothing => launch_sleeper(false),
            Inherits::Everything => launch_sleeper(true),
            Inherits::OnlyStdout => {
                let child = launch_suspended(None, &["sleep", "30000"]);
                child.resume();
                child.lines.numbers("READY");
                child.process
            }
        };
        drop(held);
        let result = try_lock(&open_log(&path));
        let alive = child.alive();
        probe!(
            "child inherits {name}: owner closed the log, child alive={alive}, new lock: {result:?}"
        );
        assert!(alive);
        if must_be_free {
            result.expect("the child holds the lock");
        }
        child.kill();
    }
}

#[derive(Debug, PartialEq)]
enum ShimTarget {
    Native(PathBuf),
    /// A script for the `node.exe` beside the shim, or the one on `PATH`.
    Node {
        node: Option<PathBuf>,
        script: PathBuf,
    },
}

/// Find the program behind an npm `.cmd` shim, or say why it can't be known.
fn parse_shim(shim: &Path) -> Result<ShimTarget, String> {
    let text = std::fs::read_to_string(shim).map_err(|error| error.to_string())?;
    let directory = shim.parent().expect("a shim has a directory");
    // Each line that passes the arguments on ends in `"<program or script>" %*`.
    let mut targets: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let Some(before) = line.trim_end().strip_suffix("%*") else {
            continue;
        };
        let quoted = before
            .trim_end()
            .strip_suffix('"')
            .and_then(|rest| rest.rsplit_once('"'))
            .map(|(_, quoted)| quoted)
            .ok_or_else(|| format!("no quoted target in {line:?}"))?;
        let relative = quoted
            .strip_prefix("%~dp0")
            .or_else(|| quoted.strip_prefix("%dp0%"))
            .ok_or_else(|| format!("{quoted:?} isn't relative to the shim"))?
            .trim_start_matches(['\\', '/']);
        if relative.contains('%') {
            return Err(format!("{quoted:?} holds another variable"));
        }
        let target = directory.join(relative);
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    let [target] = targets.as_slice() else {
        return Err(format!("{} targets, expected one", targets.len()));
    };
    if !target.is_file() {
        return Err(format!("{} doesn't exist", target.display()));
    }
    match target.extension().and_then(OsStr::to_str) {
        Some("exe") => Ok(ShimTarget::Native(target.clone())),
        Some("js" | "cjs" | "mjs") => Ok(ShimTarget::Node {
            node: Some(directory.join("node.exe")).filter(|node| node.is_file()),
            script: target.clone(),
        }),
        _ => Err(format!("{} is neither node's nor native", target.display())),
    }
}

/// npm's shim since cmd-shim 4.
const CURRENT_SHIM: &str = r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0

IF EXIST "%dp0%\node.exe" (
  SET "_prog=%dp0%\node.exe"
) ELSE (
  SET "_prog=node"
  SET PATHEXT=%PATHEXT:;.JS;=;%
)

endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\node_modules\@openai\codex\bin\codex.js" %*
"#;

const OLD_SHIM: &str = r#"@IF EXIST "%~dp0\node.exe" (
  "%~dp0\node.exe"  "%~dp0\node_modules\@openai\codex\bin\codex.js" %*
) ELSE (
  @SETLOCAL
  @SET PATHEXT=%PATHEXT:;.JS;=;%
  node  "%~dp0\node_modules\@openai\codex\bin\codex.js" %*
)
"#;

const NATIVE_SHIM: &str = r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0
"%dp0%\node_modules\tool\bin\tool.exe"   %*
"#;

#[test]
fn probe_windows_cmd_shim_parse() {
    let _alone = INHERITS_EVERYTHING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let codex = root.join(r"node_modules\@openai\codex\bin\codex.js");
    let tool = root.join(r"node_modules\tool\bin\tool.exe");
    for file in [&codex, &tool] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "").unwrap();
    }
    let shim = root.join("cli.cmd");
    let parse = |text: &str| {
        std::fs::write(&shim, text).unwrap();
        parse_shim(&shim)
    };
    let script = |node: Option<PathBuf>| {
        Ok(ShimTarget::Node {
            node,
            script: codex.clone(),
        })
    };
    assert_eq!(parse(CURRENT_SHIM), script(None));
    assert_eq!(parse(OLD_SHIM), script(None));
    std::fs::write(root.join("node.exe"), "").unwrap();
    assert_eq!(parse(CURRENT_SHIM), script(Some(root.join("node.exe"))));
    assert_eq!(parse(NATIVE_SHIM), Ok(ShimTarget::Native(tool)));
    probe!("shim templates: current, old and native npm shims all resolve");
    for unknown in ["@echo off\r\nstart something\r\n", "@other.exe %*\r\n"] {
        let refused = parse(unknown).expect_err("an unknown shim");
        probe!("unknown shim {unknown:?} refused: {refused}");
    }

    // The shim this machine's npm really writes.
    let package = root.join("package");
    std::fs::create_dir(&package).unwrap();
    std::fs::write(
        package.join("package.json"),
        r#"{"name": "probe-cli", "version": "1.0.0", "bin": {"probe-cli": "probe.js"}}"#,
    )
    .unwrap();
    std::fs::write(
        package.join("probe.js"),
        "#!/usr/bin/env node\nconsole.log('PROBE', process.argv[2]);\n",
    )
    .unwrap();
    let prefix = root.join("prefix");
    let npm = Command::new("npm.cmd")
        .args([
            "install",
            "--global",
            "--offline",
            "--no-audit",
            "--no-fund",
        ])
        .arg("--prefix")
        .args([&prefix, &package])
        .output();
    let npm = match npm {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            probe!("npm's own shim: SKIPPED, npm isn't installed");
            return;
        }
        npm => npm.expect("run npm"),
    };
    assert!(npm.status.success(), "{npm:?}");
    let target = parse_shim(&prefix.join("probe-cli.cmd"));
    probe!("npm's own shim resolves to {target:?}");
    let Ok(ShimTarget::Node { node, script }) = target else {
        panic!("npm's own shim wasn't understood");
    };
    let ran = Command::new(node.unwrap_or_else(|| "node".into()))
        .arg(script)
        .arg("7")
        .output()
        .expect("run node");
    let printed = String::from_utf8_lossy(&ran.stdout);
    probe!(
        "running that script without the shim printed {:?}",
        printed.trim()
    );
    assert_eq!(printed.trim(), "PROBE 7");
}
