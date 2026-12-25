//! Every process the gate starts, one mode each, so that the gate needs no shell and is the same on
//! every system. Each ends by itself within `LIFETIME`, so a failed gate leaves nothing behind.

use meridian_engine::{
    AttemptSpec, LaunchMode, WorkerLock, cleanup_attempt, detach_daemon, start_cli,
};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit, id};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(30);

fn main() {
    // Before anything else, so that even a CLI killed at once is seen to have run.
    let attempt = std::env::var("MERIDIAN_ATTEMPT_ID").unwrap_or_default();
    if let Some(log) = std::env::var_os("FAKE_CLI_STARTED_LOG") {
        append(Path::new(&log), &format!("{attempt} {}\n", id()));
    }
    let _conversation = open_conversation(&attempt);
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let text = |at: usize| args[at].to_str().expect("UTF-8").to_owned();
    let path = |at: usize| PathBuf::from(&args[at]);
    match text(0).as_str() {
        "print-args" => {
            for arg in &args[1..] {
                say(&format!("{arg:?}"));
            }
        }
        "normal" => {
            say(&format!("READY {}", id()));
            for line in io::stdin().lines() {
                say(&line.expect("read stdin"));
            }
        }
        // Until the scene of the test is over: its exit file is there, or its directory gone.
        "ignore-stdin" => {
            say(&format!("READY {}", id()));
            live_until(&path(1));
        }
        "spawn-child" => lead(&mut tool(&path(1)), &args),
        "spawn-cleared-child" => lead(tool(&path(1)).env_clear(), &args),
        "spawn-sip-child" => lead(Command::new("/bin/sleep").arg("3"), &args),
        // A tool started once stdin has closed, which is within the grace.
        "spawn-late-child" => {
            say(&format!("READY {}", id()));
            io::stdin().read_to_end(&mut Vec::new()).expect("stdin");
            std::thread::sleep(Duration::from_millis(200));
            let child = start_tool(&mut tool(&path(1)));
            say(&format!("LATE {child}"));
            if !args.iter().any(|arg| arg == "--exit-leader") {
                live_until(&path(1));
            }
        }
        "run-worker" => worker(&path(1), &path(2), &text(3), &text(4), &args[5..]),
        "run-cleanup" => {
            say("CLEANING");
            let timeout = Duration::from_millis(text(3).parse().expect("milliseconds"));
            let outcome = cleanup_attempt(&text(2), &path(1), timeout);
            say(&format!("CLEANED {outcome:?}"));
        }
        "daemon" => daemon(&path(1), &text(2)),
        "daemon-worker" => daemon_worker(&path(1)),
        mode => panic!("unknown mode {mode}"),
    }
}

/// Not `println!`, which panics once whoever read this is dead.
fn say(line: &str) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
}

fn append(path: &Path, line: &str) {
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .expect("open a log");
    file.write_all(line.as_bytes()).expect("write a log");
}

/// One CLI at a time may have a conversation open. The lock ends with the process however it dies.
fn open_conversation(attempt: &str) -> Option<File> {
    let path = std::env::var_os("FAKE_CLI_ACTIVE_FILE")?;
    let file = File::create(path).expect("open the conversation");
    if file.try_lock().is_err() {
        let violations = std::env::var_os("FAKE_CLI_CONCURRENT_FILE").expect("where to say so");
        append(Path::new(&violations), &format!("{attempt} {}\n", id()));
        exit(99);
    }
    Some(file)
}

fn live_until(file: &Path) {
    let start = Instant::now();
    let directory = file.parent().expect("a directory");
    while start.elapsed() < LIFETIME && !file.exists() && directory.exists() {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn tool(exit_file: &Path) -> Command {
    let mut command = this_program();
    command.arg("ignore-stdin").arg(exit_file);
    command.env_remove("FAKE_CLI_ACTIVE_FILE");
    command
}

fn this_program() -> Command {
    Command::new(std::env::current_exe().expect("this program"))
}

/// In a session of its own on Unix, as Claude and Codex start theirs.
fn start_tool(command: &mut Command) -> u32 {
    own_session(command);
    let quiet = command.stdin(Stdio::null()).stdout(Stdio::null());
    quiet.stderr(Stdio::null()).spawn().expect("a tool").id()
}

fn own_session(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
    #[cfg(not(unix))]
    let _ = command;
}

fn lead(command: &mut Command, args: &[OsString]) {
    let child = start_tool(command);
    say(&format!("READY {} {child}", id()));
    if !args.iter().any(|arg| arg == "--exit-leader") {
        live_until(Path::new(&args[1]));
    }
}

/// Holds the lock and starts this program as a CLI, whose environment is every variable of the
/// worker's named `CLI_<name>`. Passes on the CLI's first line, then waits to be killed.
fn worker(lock: &Path, record: &Path, attempt: &str, mode: &str, args: &[OsString]) {
    // The child reuses the lowest descriptors, so a lock on one of those would be let go by luck.
    let image = std::env::current_exe().expect("this program");
    let _low = [(); 8].map(|()| File::open(&image).expect("open a file"));
    let _lock = WorkerLock::try_acquire(lock)
        .expect("open the lock")
        .expect("the lock is taken");
    say("LOCKED");
    let contained = mode == "contained";
    let env = std::env::vars_os().filter_map(|(name, value)| {
        let name = name.to_str()?;
        let kept = ["PATH", "SystemRoot"].contains(&name).then_some(name);
        Some((kept.or(name.strip_prefix("CLI_"))?.into(), value))
    });
    let cli = start_cli(AttemptSpec {
        attempt_id: attempt.to_owned(),
        record_path: record.to_owned(),
        program: image,
        args: args.to_vec(),
        cwd: None,
        env: env.collect(),
        mode: if contained {
            LaunchMode::Contained
        } else {
            LaunchMode::Primary
        },
        stdin_piped: contained,
        stdout_piped: contained,
        stderr_piped: false,
    });
    let mut cli = cli.unwrap_or_else(|error| {
        say(&format!("FAILED {error:?}"));
        exit(3)
    });
    if let Some(stdout) = cli.take_stdout() {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        say(line.trim_end());
    }
    std::thread::sleep(LIFETIME);
}

/// Whole or not there, for a reader that waits for it.
fn announce(directory: &Path, name: &str) {
    let temporary = directory.join(format!("{name}.tmp"));
    let mut text = format!("{}\n", id());
    text += &fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    fs::write(&temporary, text).expect("write the announcement");
    fs::rename(&temporary, directory.join(name)).expect("publish the announcement");
}

fn daemon(directory: &Path, number: &str) {
    if number == "1" {
        let mut worker = this_program();
        worker.arg("daemon-worker").arg(directory);
        start_tool(&mut worker);
    }
    announce(directory, &format!("daemon{number}"));
    live_until(&directory.join(format!("end-daemon{number}")));
    // As if killed: no handler, no destructor.
    #[cfg(unix)]
    // SAFETY: the signal goes to this process alone.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGKILL);
    }
    exit(1);
}

fn daemon_worker(directory: &Path) {
    announce(directory, "worker");
    live_until(&directory.join("start-daemon2"));
    let image = std::env::current_exe().expect("this program");
    let args = ["daemon".into(), directory.into(), "2".into()];
    let log = directory.join("daemon2.log");
    let env: Vec<_> = std::env::vars_os().collect();
    if directory.exists() {
        detach_daemon(&image, &args, &env, Some(&log)).expect("start a daemon");
    }
    live_until(&directory.join("end-worker"));
}
