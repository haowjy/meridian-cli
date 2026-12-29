//! Lays the [`MountPoints`] of a launch and takes them away again. Only Linux needs any.
//!
//! The ledger says what is laid, and which CLIs need it. It is outside of every repository, in a directory that no CLI with
//! a policy may read, since whatever lies beside the agents' work they can change, lock or fake. It has each path before
//! anything is laid there, and until that is gone. So a program that is killed leaves nothing that the attempt's cleanup,
//! or the next launch in that directory, doesn't know of, and one of its CLIs that is dead counts for nothing.
//!
//! This runs outside of every sandbox, in directories that agents write in. So it follows no link on its way: each
//! directory is opened as the policy spells it, and used by its descriptor.

use super::is_running;
use super::unix::os;
use crate::record::AttemptRecord;
use crate::sandbox::MountPoints;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// No person's `info/exclude` is that long.
const LONGEST_EXCLUSIONS: u64 = 1 << 20;

const BLOCK_BEGINS: &str =
    "# Meridian holds the place of these while an agent runs, and removes this again.";
const FILE_WAS_MISSING: &str = "# Meridian also made this file.";
const BLOCK_ENDS: &str = "# End of Meridian's lines.";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct User {
    pid: u32,
    birth: String,
}

impl User {
    fn of(record: &AttemptRecord) -> Self {
        Self {
            pid: record.pid,
            birth: record.birth.clone(),
        }
    }
}

/// A path that was missing when the first of these CLIs was started. What is there is Meridian's stand-in, or the empty
/// one that a CLI makes itself, or somebody's.
///
/// A field that a later build adds needs no value in an older one's ledger: one that can't be read stops every launch.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Entry {
    /// What a file was laid with.
    text: String,
    hidden_by: Option<Exclusion>,
    needed_by: Vec<User>,
}

/// A line of the `info/exclude` that a repository's worktrees share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Exclusion {
    git_directory: PathBuf,
    line: String,
}

/// Locked for as long as it lives.
struct Ledger {
    path: PathBuf,
    entries: BTreeMap<PathBuf, Entry>,
    _lock: File,
}

impl Ledger {
    fn open(directory: &Path) -> io::Result<Self> {
        let mut options = File::options();
        let lock = options.create(true).truncate(false).write(true);
        let lock = lock.open(directory.join("lock"))?;
        lock.lock()?;
        let path = directory.join("stand-ins.json");
        let entries = match fs::read(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            text => serde_json::from_slice(&text?)?,
        };
        Ok(Self {
            path,
            entries,
            _lock: lock,
        })
    }

    fn save(&self) -> io::Result<()> {
        let new = self.path.with_extension("new");
        let mut file = File::create(&new)?;
        file.write_all(&serde_json::to_vec(&self.entries)?)?;
        file.sync_all()?;
        fs::rename(&new, &self.path)?;
        at_step();
        Ok(())
    }

    /// Strike off `ended` and whichever CLI is dead from these entries, and take away what then nobody needs. To save after.
    /// No launch settles all: one directory may be on a disk that doesn't answer.
    fn settle(&mut self, ended: Option<&User>, is_due: impl Fn(&Path, &Entry) -> bool) {
        let mut lives = BTreeMap::new();
        let mut is_needed_by = |user: &User| {
            // One that can't be looked at may live.
            let look = || is_running(user.pid, &user.birth).unwrap_or(true);
            Some(user) != ended && *lives.entry(user.clone()).or_insert_with(look)
        };
        let mut gone = Vec::new();
        // What is in a directory goes before it, and a file before the line that hides it from git.
        for (path, entry) in self.entries.iter_mut().rev() {
            if is_due(path, entry) {
                entry.needed_by.retain(&mut is_needed_by);
                if entry.needed_by.is_empty() && take_away(path, &entry.text) {
                    gone.push(path.clone());
                }
            }
        }
        let gone = gone.iter().filter_map(|path| self.entries.remove(path));
        let hidden = gone.filter_map(|entry| entry.hidden_by);
        let hidden: BTreeSet<_> = hidden.map(|it| it.git_directory).collect();
        for git_directory in hidden {
            // One that can't be read has no block of ours.
            let _ = self.hide(&git_directory);
        }
    }

    fn settle_in(&mut self, directories: &BTreeSet<&Path>) {
        self.settle(None, |path, _| {
            path.parent().is_some_and(|it| directories.contains(it))
        });
    }

    /// Bring the block in a repository's `info/exclude` up to what the ledger says.
    fn hide(&self, git_directory: &Path) -> io::Result<()> {
        let all = self.entries.values().filter_map(|it| it.hidden_by.as_ref());
        let here = all.filter(|it| it.git_directory == git_directory);
        exclude(git_directory, here.map(|it| it.line.as_str()).collect())
    }
}

// --- Before and after the CLI ---

/// Lay what the recorded CLI needs, before it may run. An error where that can't be written down: then it may not. Else
/// why something can't be laid, which is no reason, since the CLI then holds the place by itself.
pub fn lay(planned: &MountPoints, record: &AttemptRecord) -> io::Result<Vec<String>> {
    let me = User::of(record);
    let mut problems = Vec::new();
    let mut complain =
        |path: &Path, why: String| problems.push(format!("{}: {why}", path.display()));
    // What git says comes first: it may be slow, and all launches wait for the ledger.
    let ask = || {
        let asked = planned.stand_ins.iter().map(|it| match it.text {
            Some(_) => tracking(&it.path),
            None => Ok(Tracking::NoRepository),
        });
        asked.collect::<Vec<_>>()
    };
    let mut answers = ask();
    if answers.iter().any(Result::is_err) {
        // Git stops at a `commondir` that says nothing, and a program that was killed as it laid one leaves that.
        let directories = planned.stand_ins.iter().filter_map(|it| it.path.parent());
        let mut ledger = Ledger::open(&planned.ledger)?;
        ledger.settle_in(&directories.collect());
        ledger.save()?;
        drop(ledger);
        answers = ask();
    }
    let mut wanted = Vec::new();
    for (stand_in, tracking) in planned.stand_ins.iter().zip(answers) {
        let path = &stand_in.path;
        match tracking {
            Ok(Tracking::Tracked) => {}
            Ok(Tracking::NoRepository) => wanted.push((path, Some(stand_in), None)),
            Ok(Tracking::Untracked(line)) => wanted.push((path, Some(stand_in), Some(line))),
            Err(why) => complain(path, why.to_string()),
        }
    }
    let litter = planned.litter.iter().filter(|it| it.to_str().is_some());
    wanted.extend(litter.map(|path| (path, None, None)));

    let mut ledger = Ledger::open(&planned.ledger)?;
    let directories = wanted.iter().filter_map(|it| it.0.parent());
    ledger.settle_in(&directories.collect());
    wanted.retain(|(path, stand_in, hidden_by)| {
        let is_known = ledger.entries.contains_key(*path);
        let is_free = is_known
            || is_missing(path).unwrap_or_else(|error| {
                if stand_in.is_some() {
                    complain(path, error.to_string());
                }
                false
            });
        if is_free {
            let entry = ledger.entries.entry((*path).clone()).or_default();
            // It may have been only the litter of another CLI so far.
            if let Some(text) = stand_in.and_then(|it| it.text.clone()) {
                entry.text = text;
            }
            if hidden_by.is_some() {
                entry.hidden_by = hidden_by.clone();
            }
            if !entry.needed_by.contains(&me) {
                entry.needed_by.push(me.clone());
            }
        }
        is_free
    });
    ledger.save()?;
    for (path, stand_in, hidden_by) in wanted {
        let Some(stand_in) = stand_in else { continue };
        let hidden = hidden_by.map_or(Ok(()), |it| ledger.hide(&it.git_directory));
        let hidden =
            hidden.map_err(|it| io::Error::new(it.kind(), format!(".git/info/exclude: {it}")));
        match hidden.and_then(|()| create(path, stand_in.text.as_deref())) {
            // It is there. Or its directory isn't, and the CLI makes that, if at all.
            Err(error)
                if ![ErrorKind::AlreadyExists, ErrorKind::NotFound].contains(&error.kind()) =>
            {
                complain(path, error.to_string());
            }
            _ => {}
        }
    }
    Ok(problems)
}

/// The recorded CLI has ended. What fails is left for the next launch there.
pub fn sweep(record: &AttemptRecord) {
    let me = User::of(record);
    if let Some(directory) = &record.ledger
        && let Ok(mut ledger) = Ledger::open(directory)
    {
        ledger.settle(Some(&me), |_, entry| entry.needed_by.contains(&me));
        let _ = ledger.save();
    }
}

// --- In directories that agents write in ---

/// A name in a directory that is held open.
struct Place {
    path: PathBuf,
    directory: File,
}

impl Place {
    fn of(path: &Path) -> io::Result<Self> {
        let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let directory = os::open_directory(directory)?;
        let held = format!("/proc/self/fd/{}", directory.as_raw_fd());
        Ok(Self {
            path: Path::new(&held).join(name),
            directory,
        })
    }

    /// Only a plain file, of at most `limit` bytes.
    fn read(&self, limit: u64) -> io::Result<(Vec<u8>, Permissions)> {
        let mut options = File::options();
        // Without the second, a pipe would make it wait.
        let options = options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = options.read(true).open(&self.path)?;
        let found = file.metadata()?;
        if !found.is_file() || found.len() > limit {
            return Err(io::Error::other("it is no file, or too long"));
        }
        let mut text = Vec::new();
        file.take(limit).read_to_end(&mut text)?;
        Ok((text, found.permissions()))
    }
}

fn is_missing(path: &Path) -> io::Result<bool> {
    let found = Place::of(path).and_then(|it| fs::symlink_metadata(&it.path));
    match found {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) if error.kind() != ErrorKind::NotADirectory => Err(error),
        _ => Ok(false),
    }
}

/// With modes that a person's own seldom have.
fn create(path: &Path, text: Option<&str>) -> io::Result<()> {
    let place = Place::of(path)?;
    match text {
        None => DirBuilder::new().mode(0o700).create(&place.path)?,
        Some(text) => write_new(&place.path, text.as_bytes(), Permissions::from_mode(0o600))?,
    }
    at_step();
    Ok(())
}

/// If it is still as Meridian or a CLI made it, and not somebody's by now. Whether there is nothing left to do: where the
/// path leads through a link by now, it is no longer the one that anything was laid at.
fn take_away(path: &Path, text: &str) -> bool {
    let removed = Place::of(path).and_then(|place| {
        let found = fs::symlink_metadata(&place.path)?;
        match found.permissions().mode() & 0o777 {
            0o700 if found.is_dir() => fs::remove_dir(&place.path),
            0o600 | 0o444 if found.is_file() => {
                let now = place.read(text.len() as u64);
                // A kill may have come before the text.
                match now.is_ok_and(|(now, _)| now.is_empty() || now == text.as_bytes()) {
                    true => fs::remove_file(&place.path),
                    false => Ok(()),
                }
            }
            _ => Ok(()),
        }
    });
    at_step();
    use ErrorKind::{DirectoryNotEmpty, NotADirectory, NotFound};
    let is_nothing = |error: &io::Error| {
        matches!(error.kind(), DirectoryNotEmpty | NotADirectory | NotFound)
            || error.raw_os_error() == Some(libc::ELOOP)
    };
    removed.as_ref().err().is_none_or(is_nothing)
}

fn write_new(path: &Path, text: &[u8], permissions: Permissions) -> io::Result<()> {
    // With its mode from the first moment on: one with another is somebody's.
    let mut options = File::options();
    let options = options.write(true).create_new(true);
    let mut file = options.mode(permissions.mode()).open(path)?;
    at_step();
    // That was less whatever the umask takes.
    file.set_permissions(permissions)?;
    file.write_all(text)
}

// --- What git sees ---

enum Tracking {
    Tracked,
    Untracked(Exclusion),
    /// Or in one's own directory, which git shows nothing of.
    NoRepository,
}

/// Without git nobody commits a stand-in either.
fn tracking(path: &Path) -> io::Result<Tracking> {
    let place = match Place::of(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Tracking::NoRepository),
        place => place?,
    };
    let asked = [
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
        "--is-inside-git-dir",
        "--show-prefix",
    ];
    let Some(answer) = git(&place, &asked)? else {
        return Ok(Tracking::NoRepository);
    };
    let mut lines = answer.lines();
    let git_directory = lines.next().map(PathBuf::from).unwrap_or_default();
    if lines.next() == Some("true") {
        return Ok(Tracking::NoRepository);
    }
    let prefix = lines.next().unwrap_or_default();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tracked = git(&place, &["ls-files", "--", &name])?;
    if tracked.is_some_and(|it| !it.is_empty()) {
        return Ok(Tracking::Tracked);
    }
    Ok(Tracking::Untracked(Exclusion {
        git_directory,
        // Nothing in it is a pattern: the policy refuses such paths.
        line: format!("/{prefix}{name}"),
    }))
}

/// Outside of a repository, or without a git, it has no answer.
fn git(place: &Place, args: &[&str]) -> io::Result<Option<String>> {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command.current_dir(format!("/proc/self/fd/{}", place.directory.as_raw_fd()));
    // The settings of the repository may run a program.
    command.args(["-c", "core.fsmonitor=false"]).args(args);
    let output = match command.env("LC_ALL", "C").output() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        output => output?,
    };
    if output.status.success() {
        return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    let why = String::from_utf8_lossy(&output.stderr);
    match why.contains("not a git repository") {
        true => Ok(None),
        false => Err(io::Error::other(format!("git says: {}", why.trim()))),
    }
}

/// Make these the lines of Meridian's block, or remove it if there are none. It comes first, so that whatever follows
/// stays as it is to the last byte.
fn exclude(git_directory: &Path, lines: BTreeSet<&str>) -> io::Result<()> {
    let info = git_directory.join("info");
    if !lines.is_empty() && is_missing(&info)? {
        create(&info, None)?;
    }
    let place = Place::of(&info.join("exclude"))?;
    let new = place.path.with_added_extension("meridian");
    // A kill may have left it.
    let _ = fs::remove_file(&new);
    let found = match place.read(LONGEST_EXCLUSIONS) {
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        found => Some(found?),
    };
    let (text, permissions) = match &found {
        Some((text, permissions)) => (text.as_slice(), permissions.clone()),
        None => (&[][..], Permissions::from_mode(0o644)),
    };
    let (old, rest) = split(text);
    let was_missing = found.is_none() || old.lines().any(|it| it == FILE_WAS_MISSING);
    let mut block = String::new();
    if !lines.is_empty() {
        let note = was_missing.then_some(FILE_WAS_MISSING);
        let all = [BLOCK_BEGINS].into_iter().chain(note).chain(lines);
        block = all
            .chain([BLOCK_ENDS])
            .map(|it| format!("{it}\n"))
            .collect();
    }
    if block == old {
        return Ok(());
    }
    if block.is_empty() && rest.is_empty() && was_missing {
        fs::remove_file(&place.path)?;
    } else {
        write_new(&new, &[block.as_bytes(), rest].concat(), permissions)?;
        at_step();
        fs::rename(&new, &place.path)?;
    }
    at_step();
    Ok(())
}

/// Meridian's block, and all else.
fn split(text: &[u8]) -> (&str, &[u8]) {
    let whole = |text: &[u8]| {
        let end = format!("\n{BLOCK_ENDS}\n");
        let begin = format!("{BLOCK_BEGINS}\n");
        let at = text
            .windows(end.len())
            .position(|it| it == end.as_bytes())?;
        text.starts_with(begin.as_bytes()).then_some(at + end.len())
    };
    let length = whole(text).unwrap_or(0);
    match std::str::from_utf8(&text[..length]) {
        Ok(block) => (block, &text[length..]),
        Err(_) => ("", text),
    }
}

/// After each change on the disk: the gate kills a program there, to see that whoever comes next puts it right. Debug
/// builds only.
fn at_step() {
    static STEPS: AtomicUsize = AtomicUsize::new(0);
    if !cfg!(debug_assertions) {
        return;
    }
    let last = std::env::var("MERIDIAN_ENGINE_KILL_AT_STEP").ok();
    let last = last.and_then(|it| it.parse().ok());
    if last == Some(STEPS.fetch_add(1, Ordering::Relaxed)) {
        // SAFETY: it only ends this process.
        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    }
}
