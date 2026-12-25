//! The processes `tests/platform_probes.rs` starts, one mode each, so the probes need no shell.
//!
//! A mode that reports prints `READY <pid>...` on stdout. Every process ends by itself, so a probe
//! that dies leaves nothing running for long.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

/// The longest any mode without an explicit duration stays alive.
const LIFETIME: Duration = Duration::from_secs(30);

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().expect("a mode").as_str();
    let operand = args.get(1).map(String::as_str);
    match mode {
        "sleep" => {
            if flag(&args, "--exit-on-eof") {
                std::thread::spawn(|| {
                    let _ = io::stdin().read_to_end(&mut Vec::new());
                    std::process::exit(0);
                });
            }
            ready(&[std::process::id()]);
            sleep(millis(operand));
        }
        "spawn-child" => {
            let mut command = sleeper(operand.expect("milliseconds"))?;
            if flag(&args, "--clear-env") {
                command.env_clear();
            }
            #[cfg(windows)]
            if flag(&args, "--detach") {
                use std::os::windows::process::CommandExt;
                use windows_sys::Win32::System::Threading::{
                    CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
                };
                command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
            }
            lead(command.spawn()?, &args, operand);
        }
        #[cfg(unix)]
        "spawn-sys" => {
            let binary = args
                .iter()
                .position(|arg| arg == "--bin")
                .map_or("/bin/sleep", |at| args[at + 1].as_str());
            let seconds = millis(operand).as_secs().to_string();
            let mut command = Command::new(binary);
            lead(quiet(command.arg(seconds)).spawn()?, &args, operand);
        }
        #[cfg(unix)]
        "run-daemon" => unix::run_daemon(operand.expect("a directory"))?,
        #[cfg(unix)]
        "run-worker" => unix::run_worker(operand.expect("a directory").as_ref())?,
        #[cfg(unix)]
        "double-fork-daemon" => unix::double_fork_daemon(operand.expect("a pid file").as_ref())?,
        #[cfg(target_os = "linux")]
        "lock-worker" => {
            unix::lock_worker(operand.expect("a log file"), flag(&args, "--close-fds"))?
        }
        #[cfg(windows)]
        "hold-job-and-die" => windows::hold_job()?,
        #[cfg(windows)]
        "try-breakaway" => windows::try_breakaway(operand.expect("the helper's path")),
        other => panic!("unknown mode {other}"),
    }
    Ok(())
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

fn millis(operand: Option<&str>) -> Duration {
    Duration::from_millis(operand.expect("milliseconds").parse().expect("a number"))
}

fn ready(pids: &[u32]) {
    let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
    println!("READY {}", pids.join(" "));
    io::stdout().flush().expect("flush stdout");
}

fn quiet(command: &mut Command) -> &mut Command {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
}

fn sleeper(ms: &str) -> io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    quiet(command.args(["sleep", ms]));
    Ok(command)
}

/// Report a started child, then stay as its leader or leave it behind.
fn lead(child: Child, args: &[String], operand: Option<&str>) {
    ready(&[std::process::id(), child.id()]);
    if !flag(args, "--exit-leader") {
        sleep(millis(operand));
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::time::Instant;

    fn check(result: libc::c_int) -> io::Result<libc::c_int> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result)
        }
    }

    /// Publish a PID whole, so a reader never sees half a number.
    fn write_pid(path: &Path) -> io::Result<()> {
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, std::process::id().to_string())?;
        std::fs::rename(temporary, path)
    }

    /// Start a worker in a session of its own, then wait to be killed.
    pub fn run_daemon(directory: &str) -> io::Result<()> {
        let mut command = Command::new(std::env::current_exe()?);
        quiet(command.args(["run-worker", directory]));
        // SAFETY: `setsid` is async-signal-safe and touches no memory.
        unsafe { command.pre_exec(|| check(libc::setsid()).map(drop)) };
        let worker = command.spawn()?;
        ready(&[std::process::id(), worker.id()]);
        sleep(LIFETIME);
        Ok(())
    }

    /// Once the probe writes `start-daemon`, start a new daemon.
    pub fn run_worker(directory: &Path) -> io::Result<()> {
        let started = Instant::now();
        write_pid(&directory.join("worker.pid"))?;
        while !directory.join("start-daemon").exists() {
            if started.elapsed() > LIFETIME {
                return Ok(());
            }
            sleep(Duration::from_millis(10));
        }
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("double-fork-daemon")
            .arg(directory.join("daemon.pid"));
        quiet(&mut command).status()?;
        sleep(LIFETIME);
        Ok(())
    }

    /// Leave a detached grandchild that records its PID and lives for 5 s.
    pub fn double_fork_daemon(pid_file: &Path) -> io::Result<()> {
        // SAFETY: this process has one thread, so each fork's child may run any code.
        unsafe {
            let child = check(libc::fork())?;
            if child != 0 {
                check(libc::waitpid(child, std::ptr::null_mut(), 0))?;
                return Ok(());
            }
            check(libc::setsid())?;
            if check(libc::fork())? != 0 {
                libc::_exit(0);
            }
        }
        write_pid(pid_file)?;
        sleep(Duration::from_secs(5));
        Ok(())
    }

    /// Hold the log's lock while a forked child waits, before its exec, for a byte on stdin.
    #[cfg(target_os = "linux")]
    pub fn lock_worker(log: &str, close_fds: bool) -> io::Result<()> {
        let log = std::fs::File::options().append(true).open(log)?;
        log.try_lock().expect("the worker's own lock");
        let worker = std::process::id();
        // SAFETY: this process has one thread, so the child may run any code.
        if unsafe { check(libc::fork())? } != 0 {
            sleep(LIFETIME);
            return Ok(());
        }
        if close_fds {
            // The descriptor is closed below, so its owner must never close that number again.
            std::mem::forget(log);
            // SAFETY: nothing in this child uses a descriptor above stderr after this.
            check(unsafe { libc::close_range(3, libc::c_uint::MAX, 0) })?;
        }
        ready(&[worker, std::process::id()]);
        let mut byte = 0u8;
        // SAFETY: reads one byte into `byte`. An unbuffered read, on a pipe only this child reads.
        check(unsafe { libc::read(0, (&raw mut byte).cast(), 1) } as libc::c_int)?;
        Err(Command::new(std::env::current_exe()?)
            .args(["sleep", "30000"])
            .exec())
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;

    /// Hold the only handle to a kill-on-close job with a child in it, then wait to be killed.
    pub fn hold_job() -> io::Result<()> {
        // SAFETY: a new, unnamed job owned by `job`; `limits` is the type the class asks for.
        let job = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            assert!(!job.is_null(), "{}", io::Error::last_os_error());
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            );
            assert!(set != 0, "{}", io::Error::last_os_error());
            OwnedHandle::from_raw_handle(job)
        };
        let child = sleeper("30000")?.spawn()?;
        // SAFETY: both handles are open.
        let assigned =
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
        assert!(assigned != 0, "{}", io::Error::last_os_error());
        ready(&[std::process::id(), child.id()]);
        sleep(LIFETIME);
        Ok(())
    }

    /// Print `BREAKAWAY <Win32 error>`, 0 when the child did leave the job.
    pub fn try_breakaway(helper: &str) {
        let mut command = Command::new(helper);
        quiet(command.args(["sleep", "30000"])).creation_flags(CREATE_BREAKAWAY_FROM_JOB);
        let code = match command.spawn() {
            Ok(mut child) => {
                child.kill().expect("kill the escaped child");
                child.wait().expect("wait for the escaped child");
                0
            }
            Err(error) => error.raw_os_error().expect("a Win32 error"),
        };
        println!("BREAKAWAY {code}");
    }
}
