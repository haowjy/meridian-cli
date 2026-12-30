//! Which version of a CLI a launch would run, by what the program says itself. It is asked each time, which takes some 10 to
//! 30 ms: the file alone doesn't tell, since it may be a launcher that starts whichever version is set by now, or in that
//! directory.

use crate::platform::end_left_by;
use meridian_engine::{AttemptSpec, EngineError, LaunchMode, cleanup_attempt, start_cli};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The first run of a program can take that long where a virus scanner reads it.
const LIMIT: Duration = Duration::from_secs(30);
const PREFIX: &str = "version-";

/// `None` where the program doesn't say it. It runs as the CLI will: in its directory,
/// with its environment, and nothing it started outlives it. `records` is where that is written down meanwhile.
pub fn ask(
    program: &Path,
    cwd: &Path,
    environment: Vec<(OsString, OsString)>,
    records: &Path,
) -> io::Result<Option<String>> {
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(0, |it| it.as_nanos());
    let count = ASKED.fetch_add(1, Ordering::Relaxed);
    let attempt_id = format!("{PREFIX}{}-{now}-{count}", std::process::id());
    let record_path = records.join(&attempt_id);
    let started = start_cli(AttemptSpec {
        attempt_id,
        record_path: record_path.clone(),
        program: program.to_owned(),
        args: vec!["--version".into()],
        cwd: Some(cwd.to_owned()),
        env: environment,
        mode: LaunchMode::Contained,
        mount_points: None,
        own_files: None,
        stdin_piped: false,
        stdout_piped: true,
        stderr_piped: false,
    });
    let said = started.and_then(|(mut cli, streams)| {
        let mut output = streams.stdout.expect("it is piped");
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut said = String::new();
            let read = output.read_to_string(&mut said);
            let _ = sender.send(read.is_ok().then_some(said));
        });
        let until = Instant::now() + LIMIT;
        while cli.try_wait()?.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        // Whatever it left may hold the output open, and the engine finds only what has a parent that lives.
        end_left_by(cli.record().pid);
        let outcome = cli.end(None, Duration::ZERO)?;
        let said = receiver.recv_timeout(Duration::from_secs(1)).ok().flatten();
        Ok(said.filter(|_| outcome.code == Some(0)))
    });
    let _ = fs::remove_file(record_path);
    let said = said.map_err(|error| match error {
        EngineError::Io(error) => error,
        error => io::Error::other(error),
    })?;
    Ok(said
        .map(|it| it.trim().to_owned())
        .filter(|it| !it.is_empty()))
}

/// End what a program that was killed while it asked has left, and delete its records. Whoever wrote one of the last minute may
/// still be asking.
pub fn clean_up(records: &Path) -> io::Result<()> {
    for entry in fs::read_dir(records)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(attempt_id) = name.to_str().filter(|it| it.starts_with(PREFIX)) else {
            continue;
        };
        let age = entry.metadata()?.modified()?.elapsed();
        if age.is_ok_and(|it| it > 2 * LIMIT) {
            cleanup_attempt(attempt_id, &entry.path(), LIMIT).map_err(io::Error::other)?;
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
