//! Which version of a CLI a launch would run, by what the program says itself.

use meridian_engine::{ResolvedCommand, resolve_executable};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, SystemTime};

/// The first run of a program can take that long where a virus scanner reads it.
const LIMIT: Duration = Duration::from_secs(30);

/// What each program said, for as long as it is the same file. One for the whole daemon.
#[derive(Debug, Default)]
pub struct Versions(Mutex<HashMap<PathBuf, (File, String)>>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct File {
    /// Where the links end: an update of Claude leads its link elsewhere.
    real_path: PathBuf,
    size: u64,
    changed: SystemTime,
}

impl Versions {
    /// `None` where the program doesn't say it, and then nothing counts as enforced. The environment is the CLI's own.
    pub(super) fn of(
        &self,
        program: &Path,
        environment: &[(OsString, OsString)],
    ) -> io::Result<Option<String>> {
        let is_path = |name: &OsString| match cfg!(windows) {
            true => name.eq_ignore_ascii_case("PATH"),
            false => name == "PATH",
        };
        let path = environment.iter().find(|(name, _)| is_path(name));
        let path = path.map(|(_, value)| value.as_os_str());
        // As `start_cli` finds it.
        let command = resolve_executable(program, path).map_err(io::Error::other)?;
        let file = File::of(&command)?;
        if let Some((known, version)) = self.0.lock().unwrap().get(&command.program)
            && Some(known) == file.as_ref()
        {
            return Ok(Some(version.clone()));
        }
        let version = ask(&command, environment)?;
        if let (Some(file), Some(version)) = (file, &version) {
            let mut known = self.0.lock().unwrap();
            known.insert(command.program, (file, version.clone()));
        }
        Ok(version)
    }
}

impl File {
    /// `None` for a script: it may run another program, which can be updated without it. Where it is an argument, as npm's
    /// are on Windows, the program is `node.exe`, which other CLIs have too.
    fn of(command: &ResolvedCommand) -> io::Result<Option<Self>> {
        if !command.args.is_empty() {
            return Ok(None);
        }
        let real_path = fs::canonicalize(&command.program)?;
        let found = fs::metadata(&real_path)?;
        let mut begins = Vec::new();
        fs::File::open(&real_path)?
            .take(2)
            .read_to_end(&mut begins)?;
        Ok((begins != b"#!").then_some(Self {
            real_path,
            size: found.len(),
            changed: found.modified()?,
        }))
    }
}

fn ask(
    command: &ResolvedCommand,
    environment: &[(OsString, OsString)],
) -> io::Result<Option<String>> {
    let mut asked = Command::new(&command.program);
    asked.args(&command.args).arg("--version");
    asked
        .env_clear()
        .envs(environment.iter().map(|(name, value)| (name, value)));
    // Not where an agent works: a runtime may read settings there.
    if let Some(directory) = command.program.parent() {
        asked.current_dir(directory);
    }
    asked
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = asked.spawn()?;
    let mut output = child.stdout.take().expect("it is piped");
    let (sender, receiver) = mpsc::channel();
    // On a thread of its own, since a program that hangs never closes it.
    std::thread::spawn(move || {
        let mut said = String::new();
        let read = output.read_to_string(&mut said);
        let _ = sender.send(read.is_ok().then_some(said));
    });
    let said = receiver.recv_timeout(LIMIT);
    if said.is_err() {
        let _ = child.kill();
    }
    let ended = child.wait()?;
    let said = said.ok().flatten().filter(|_| ended.success());
    Ok(said
        .map(|it| it.trim().to_owned())
        .filter(|it| !it.is_empty()))
}
