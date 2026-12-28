//! A task of the Task Scheduler that starts when its user logs in. The scheduler doesn't start a program again
//! that has ended, so the task runs [`run_as_service`], which does.

use super::{OwnAccess, check as check_call, open_shared, start_apart};
use meridian_engine::windows_process::null_stream;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Command, exit};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoDecrementMTAUsage, CoIncrementMTAUsage,
};
use windows::Win32::System::TaskScheduler::{
    ITaskService, TASK_STATE_QUEUED, TASK_STATE_RUNNING, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::BSTR;
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSQuerySessionInformationW, WTSUserName,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetExitCodeProcess, INFINITE, OpenEventW, SetEvent,
    TerminateProcess, WaitForSingleObject,
};

fn system(program: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32").join(program)
}

fn schtasks(args: &[&OsStr]) -> io::Result<()> {
    let output = Command::new(system("schtasks.exe")).args(args).output()?;
    if output.status.success() {
        return Ok(());
    }
    let problem = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(io::Error::other(problem))
}

/// Whether this user has a desktop, as a task that starts at a login needs. The scheduler says that it started one
/// even when it couldn't.
fn is_logged_in() -> io::Result<bool> {
    let own = super::login_name();
    let (mut sessions, mut count) = (null_mut::<WTS_SESSION_INFOW>(), 0);
    // SAFETY: what is filled in is as long as is said, and is freed once, after its last use. A name ends
    // with a NUL.
    unsafe {
        let server = WTS_CURRENT_SERVER_HANDLE;
        check_call(WTSEnumerateSessionsW(
            server,
            0,
            1,
            &mut sessions,
            &mut count,
        ))?;
        let ids = std::slice::from_raw_parts(sessions, count as usize).iter();
        let found = ids.map(|it| it.SessionId).any(|id| {
            let (mut name, mut size) = (null_mut::<u16>(), 0);
            if WTSQuerySessionInformationW(server, id, WTSUserName, &mut name, &mut size) == 0 {
                return false;
            }
            let length = (0..).take_while(|at| *name.add(*at) != 0).count();
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, length));
            WTSFreeMemory(name.cast());
            text.eq_ignore_ascii_case(&own)
        });
        WTSFreeMemory(sessions.cast());
        Ok(found)
    }
}

pub fn check() -> io::Result<()> {
    if is_logged_in()? {
        return Ok(());
    }
    let problem = "a service needs you to be logged in to this PC's desktop, not only over ssh";
    Err(io::Error::new(io::ErrorKind::Unsupported, problem))
}

fn escaped(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;").replace('"', "&quot;")
}

pub fn install(name: &str, files: &Path, program: &Path, args: &[&OsStr]) -> io::Result<()> {
    // `conhost --headless` gives it a console without a window.
    let mut words = "--headless".to_owned();
    for word in [program.as_os_str()].iter().chain(args) {
        // The scheduler puts a variable's value where a path has its name between two `%`.
        let is_plain = |it: &&str| !it.contains(|it: char| it.is_control() || it == '%');
        let plain = word.to_str().filter(is_plain);
        let plain = plain.ok_or_else(|| {
            let problem = format!("a task can't be given the path {}", word.display());
            io::Error::new(io::ErrorKind::InvalidInput, problem)
        })?;
        // No path has a quote in it, and none given here ends with a backslash.
        words += &format!(" \"{plain}\"");
    }
    let (user, words) = (super::own_sid()?, escaped(&words));
    let host = system("conhost.exe");
    // The trigger names the user: one for everybody takes an administrator. Priority 4 is the usual one;
    // without it the task and every CLI would come after all other programs.
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Meridian's daemon</Description></RegistrationInfo>
  <Triggers><LogonTrigger><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author">
    <UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel>
  </Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec>
    <Command>{}</Command><Arguments>{words}</Arguments>
  </Exec></Actions>
</Task>
"#,
        escaped(&host.to_string_lossy()),
    );
    let units = std::iter::once(0xfeff).chain(text.encode_utf16());
    let bytes: Vec<u8> = units.flat_map(u16::to_le_bytes).collect();
    let path = files.join(format!("{name}.xml"));
    fs::write(&path, bytes)?;
    let args = ["/create", "/f", "/tn", name, "/xml"].map(OsStr::new);
    let made = schtasks(&[&args[..], &[path.as_os_str()]].concat());
    let _ = fs::remove_file(&path);
    made
}

/// What [`run_as_service`] waits for in its pause, and only then is there. Every session sees it: whoever starts the
/// service may be in another one, as over ssh.
fn wake_up(name: &str) -> Vec<u16> {
    super::wide(format!(r"Global\{name}"))
}

/// While [`run_as_service`] is in its pause.
fn its_pause(name: &str) -> Option<OwnedHandle> {
    // SAFETY: the name ends with a NUL, and a handle that isn't null is new.
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, wake_up(name).as_ptr());
        (!event.is_null()).then(|| OwnedHandle::from_raw_handle(event))
    }
}

/// Cut the pause short, and say whether there was one. The scheduler doesn't start a task that runs.
fn wake(name: &str) -> bool {
    // SAFETY: the handle is open.
    its_pause(name).is_some_and(|event| unsafe { SetEvent(event.as_raw_handle()) } != 0)
}

fn pause(name: &str, length: Duration) -> io::Result<()> {
    let access = OwnAccess::new()?;
    // SAFETY: the name ends with a NUL, the attributes live through the call, and the handle is new.
    unsafe {
        let event = CreateEventW(&access.attributes(), 1, 0, wake_up(name).as_ptr());
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let event = OwnedHandle::from_raw_handle(event);
        WaitForSingleObject(event.as_raw_handle(), length.as_millis() as u32);
    }
    Ok(())
}

pub fn start(name: &str) -> io::Result<()> {
    check()?;
    if wake(name) {
        return Ok(());
    }
    schtasks(&["/run", "/tn", name].map(OsStr::new))
}

pub fn stop(name: &str) -> io::Result<()> {
    match is_known(name)? {
        true => schtasks(&["/end", "/tn", name].map(OsStr::new)),
        false => Ok(()),
    }
}

pub fn remove(name: &str, _files: &Path) -> io::Result<()> {
    stop(name)?;
    match is_known(name)? {
        true => schtasks(&["/delete", "/f", "/tn", name].map(OsStr::new)),
        false => Ok(()),
    }
}

pub fn is_known(name: &str) -> io::Result<bool> {
    let asked = Command::new(system("schtasks.exe"))
        .args(["/query", "/tn", name])
        .output()?;
    Ok(asked.status.success())
}

/// Whether the service's program runs now. Not in the pause before it is started again. What `schtasks` calls the last
/// result doesn't say it: asked to start a task that runs, the scheduler puts its refusal there.
pub fn has_process(name: &str) -> io::Result<bool> {
    // SAFETY: COM is there until the last call, and what was got from it is let go of before.
    let state = unsafe {
        let com = CoIncrementMTAUsage()?;
        let ask = || {
            let scheduler: ITaskService =
                CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
            let here = VARIANT::default();
            scheduler.Connect(&here, &here, &here, &here)?;
            let folder = scheduler.GetFolder(&BSTR::from("\\"))?;
            folder.GetTask(&BSTR::from(name))?.State()
        };
        let state = ask();
        CoDecrementMTAUsage(com)?;
        state?
    };
    let runs = [TASK_STATE_QUEUED, TASK_STATE_RUNNING].contains(&state);
    Ok(runs && its_pause(name).is_none())
}

pub fn starts() -> String {
    "It starts when you log in to this PC's desktop, not when the machine starts.".to_owned()
}

/// Keep the daemon running until it ends with success. It gets this environment and no other: the task has
/// all of the person's.
pub fn run_as_service(
    name: &str,
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: &Path,
) -> io::Result<()> {
    /// For one that ends sooner than that after its start.
    const LONGEST_PAUSE: Duration = Duration::from_secs(10);
    // The scheduler ends a task by ending its first process alone, here the console's host. This program then loses
    // its input, and ends its daemon, which would have ended by itself if it could be asked to.
    let daemon = Arc::new(Mutex::new(None::<OwnedHandle>));
    let ended = daemon.clone();
    std::thread::spawn(move || {
        let _ = io::stdin().read(&mut [0]);
        let daemon = ended.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(daemon) = &*daemon {
            // SAFETY: the handle is open.
            unsafe { TerminateProcess(daemon.as_raw_handle(), 1) };
        }
        // Still holding the lock, so that no other is started.
        exit(1);
    });
    loop {
        let begun = Instant::now();
        let mut log = open_shared(log, true)?;
        let stderr = log.try_clone()?.into();
        let mut running = daemon.lock().unwrap_or_else(PoisonError::into_inner);
        match start_apart(image, args, env, null_stream()?, stderr, true) {
            Ok(started) => {
                let process = started.try_clone()?;
                *running = Some(started);
                drop(running);
                let mut code = 1;
                // SAFETY: the handle is open, and `code` outlives the call.
                unsafe {
                    WaitForSingleObject(process.as_raw_handle(), INFINITE);
                    check_call(GetExitCodeProcess(process.as_raw_handle(), &mut code))?;
                }
                if code == 0 {
                    return Ok(());
                }
            }
            // An install may be halfway.
            Err(error) => {
                drop(running);
                writeln!(log, "can't start {}: {error}", image.display())?;
            }
        }
        let left = LONGEST_PAUSE.saturating_sub(begun.elapsed());
        if !left.is_zero() {
            pause(name, left)?;
        }
    }
}
