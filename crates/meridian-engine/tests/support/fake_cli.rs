//! Every process the gate starts, one mode each, so that the gate needs no shell and is the same on
//! every system. Each ends by itself within `LIFETIME`, so a failed gate leaves nothing behind.

use meridian_engine::{AttemptSpec, EngineError, LaunchMode, cleanup_attempt, start_cli};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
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
        // The first thread ends and another goes on writing, so the CLI looks like a zombie.
        #[cfg(target_os = "linux")]
        "exit-first-thread" => {
            let (exit_file, log) = (path(1), path(2));
            std::thread::spawn(move || {
                let start = Instant::now();
                while start.elapsed() < LIFETIME && !exit_file.exists() {
                    append(&log, "still writing\n");
                    std::thread::sleep(Duration::from_millis(5));
                }
                exit(0);
            });
            say(&format!("READY {}", id()));
            // SAFETY: ends this thread alone. `pthread_exit` would unwind through Rust's `main`,
            // which aborts.
            unsafe { libc::syscall(libc::SYS_exit, 0) };
        }
        "run-two-launches" => two_launches(&args),
        "run-owner" => {
            let mut spec = spec(&path(1), &text(2), path(3), &args[4..]);
            let owner_stdin = std::env::var_os("FAKE_CLI_OWNER_STDIN");
            spec.env.retain(|(name, _)| name != "FAKE_CLI_OWNER_STDIN");
            if let Some(input) = owner_stdin {
                spec.stdin_piped = true;
                spec.stdout_piped = true;
                spec.stderr_piped = true;
                let (cli, mut stdio) = start_cli(spec).expect("start the CLI");
                if let Some(mut stdin) = stdio.stdin.take() {
                    let _ = stdin.write_all(input.as_encoded_bytes());
                }
                if let Some(stdout) = stdio.stdout.take() {
                    std::thread::spawn(move || {
                        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                            say(&line);
                        }
                    });
                }
                if let Some(stderr) = stdio.stderr.take() {
                    std::thread::spawn(move || {
                        let _ = io::copy(&mut BufReader::new(stderr), &mut io::sink());
                    });
                }
                let _cli = cli;
                std::thread::sleep(4 * LIFETIME);
            } else {
                let _cli = start_cli(spec).expect("start the CLI");
                std::thread::sleep(4 * LIFETIME);
            }
        }
        "run-shim" => shim(&path(1), &path(2), &text(3), &text(4), &args[5..]),
        // A program that ends its CLI as it should.
        "run-to-the-end" => {
            let image = std::env::current_exe().expect("this program");
            let mut spec = spec(&path(1), &text(2), image, &args[3..]);
            spec.stdin_piped = true;
            let (mut cli, stdio) = start_cli(spec).expect("start the CLI");
            cli.end(stdio.stdin, LIFETIME).expect("end the CLI");
        }
        "run-cleanup" => {
            say("CLEANING");
            let timeout = Duration::from_millis(text(3).parse().expect("milliseconds"));
            let outcome = cleanup_attempt(&text(2), &path(1), timeout);
            say(&format!("CLEANED {outcome:?}"));
        }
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

/// The CLI's environment is this program's own, where a variable named `CLI_<name>` is `<name>`.
fn spec(record: &Path, attempt: &str, program: PathBuf, args: &[OsString]) -> AttemptSpec {
    let env = std::env::vars_os().map(|(name, value)| {
        let passed_on = name.to_str().and_then(|it| it.strip_prefix("CLI_"));
        (passed_on.map_or(name.clone(), OsString::from), value)
    });
    AttemptSpec {
        attempt_id: attempt.to_owned(),
        record_path: record.to_owned(),
        program,
        args: args.to_vec(),
        cwd: None,
        env: env.collect(),
        mode: LaunchMode::Contained,
        mount_points: std::env::var("FAKE_CLI_MOUNT_POINTS").map_or_else(
            |_| Default::default(),
            |it| serde_json::from_str(&it).expect("mount points"),
        ),
        stdin_piped: false,
        stdout_piped: false,
        stderr_piped: false,
    }
}

/// Holds the lock and starts this program as a CLI. Passes on the CLI's first line, then waits to be
/// killed.
fn shim(lock: &Path, record: &Path, attempt: &str, mode: &str, args: &[OsString]) {
    // The child reuses the lowest descriptors, so a lock on one of those would be let go by luck.
    let image = std::env::current_exe().expect("this program");
    let _low = [(); 8].map(|()| File::open(&image).expect("open a file"));
    let lock = File::create(lock).expect("open the lock");
    lock.try_lock().expect("take the lock");
    say("LOCKED");
    let mut spec = spec(record, attempt, image, args);
    let contained = mode == "contained";
    if !contained {
        spec.mode = LaunchMode::NativeTui;
    }
    (spec.stdin_piped, spec.stdout_piped) = (contained, contained);
    #[cfg(unix)]
    if mode == "native-tui-without-streams" {
        // SAFETY: nothing here uses either again before this program is killed.
        unsafe {
            libc::close(0);
            libc::close(1);
        }
    }
    launch(spec);
    std::thread::sleep(LIFETIME);
}

/// Start the CLI and pass on its first line. It runs on until this program ends.
fn launch(spec: AttemptSpec) {
    match start_cli(spec) {
        Ok((cli, mut stdio)) => {
            if let Some(stdout) = stdio.stdout.take() {
                let mut line = String::new();
                let _ = BufReader::new(stdout).read_line(&mut line);
                say(line.trim_end());
            }
            std::mem::forget((cli, stdio.stdin));
        }
        Err(EngineError::AttemptClaimed) => say("CLAIMED"),
        Err(error) => panic!("couldn't start the CLI: {error:?}"),
    }
}

/// Two threads each start a CLI at the same time. The first is held before its record is published
/// while `<pause file 1>` exists, and then the second is started, held by `<pause file 2>` likewise.
/// Arguments: both pause files, both records, both attempts, and the CLI's own.
fn two_launches(args: &[OsString]) {
    let image = std::env::current_exe().expect("this program");
    let mut launches = Vec::new();
    for launch_number in [1, 2] {
        let pause = Path::new(&args[launch_number]);
        let attempt = args[launch_number + 4].to_str().expect("UTF-8");
        let record = Path::new(&args[launch_number + 2]);
        let mut spec = spec(record, attempt, image.clone(), &args[7..]);
        (spec.stdin_piped, spec.stdout_piped) = (true, true);
        // SAFETY: only Rust's own `std::env`, which locks, is used beside this.
        unsafe { std::env::set_var("MERIDIAN_ENGINE_PAUSE_BEFORE_PUBLISH", pause) };
        launches.push(std::thread::spawn(|| launch(spec)));
        let reached = pause.with_added_extension("reached");
        while pause.exists() && !reached.exists() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    for launch in launches {
        launch.join().expect("a launch");
    }
    std::thread::sleep(LIFETIME);
}
