//! Lays the [`MountPoints`] of a launch and takes them away again. Only Linux needs any.
//!
//! What is Meridian's and who needs it is on the disk alone, in extended attributes, so a kill at any point leaves
//! nothing that a later launch or cleanup can't judge. A stand-in has [`STAND_IN`], and is never there without it. A
//! directory with stand-ins, or with what a CLI may leave, has [`USED_BY`]. Each lists the CLIs that need it, and one
//! that is dead counts for nothing. The list of a stand-in is on itself, since an agent may write the attributes of a
//! directory that it may write in, but not those of what its sandbox protects.
//!
//! This runs outside of every sandbox, in directories that agents write in. So it never writes through a link: one
//! may have been put there to lead it elsewhere.

use super::unix::os;
use super::{is_running, poll};
use crate::record::AttemptRecord;
use crate::sandbox::{Exclusion, MountPoints, StandIn};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File, Permissions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const STAND_IN: &str = "user.meridian.stand-in";
const USED_BY: &str = "user.meridian.used-by";

/// A stand-in on its way to its name, which it gets once it is marked. The directory's lock keeps it to one at a time.
const UNFINISHED: &str = ".meridian-stand-in";

/// The lock is only held to change lists, so whoever keeps it longer isn't Meridian.
const LOCK_WAIT: Duration = Duration::from_secs(3);

const BLOCK_BEGINS: &str =
    "# Meridian holds the place of these while an agent runs, and removes this again.";
const FILE_WAS_MISSING: &str = "# Meridian also made this file.";
const BLOCK_ENDS: &str = "# End of Meridian's lines.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct User {
    pid: u32,
    birth: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Mark {
    /// What a file was laid with. If it says anything else, it is somebody's.
    text: String,
    needed_by: Vec<User>,
}

impl User {
    fn of(record: &AttemptRecord) -> Self {
        Self {
            pid: record.pid,
            birth: record.birth.clone(),
        }
    }
}

/// Of `users`, the others that live.
fn others(mut users: Vec<User>, me: &User) -> Vec<User> {
    // One that can't be looked at may live.
    users.retain(|it| it != me && is_running(it.pid, &it.birth).unwrap_or(true));
    users
}

fn with(users: Vec<User>, me: &User) -> Vec<User> {
    let mut users = others(users, me);
    users.push(me.clone());
    users
}

fn read<T: for<'a> Deserialize<'a>>(path: &Path, name: &str) -> io::Result<Option<T>> {
    let value = os::attribute(path, name)?;
    // What isn't readable isn't Meridian's.
    Ok(value.and_then(|it| serde_json::from_slice(&it).ok()))
}

fn write(path: &Path, name: &str, value: &impl Serialize) -> io::Result<()> {
    os::set_attribute(path, name, &serde_json::to_vec(value)?)?;
    at_step();
    Ok(())
}

fn erase(path: &Path, name: &str) {
    let _ = os::remove_attribute(path, name);
    at_step();
}

fn is_missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

fn git_directories(mount_points: &MountPoints) -> BTreeSet<&Path> {
    let all = mount_points.exclusions.iter();
    all.map(|it| it.git_directory.as_path()).collect()
}

/// All in which something is laid, may be left or is changed, each before what is in it.
fn directories(mount_points: &MountPoints) -> BTreeSet<&Path> {
    let stand_ins = mount_points.stand_ins.iter().map(|it| &it.path);
    let all = stand_ins.chain(&mount_points.litter);
    let mut all: BTreeSet<_> = all.filter_map(|path| path.parent()).collect();
    all.extend(git_directories(mount_points));
    all
}

// --- Before the CLI runs ---

/// What there is to lay and to remove as things stand now, for the record: only what is missing before a launch may be
/// removed after it. Also why something can't be laid.
pub fn look(planned: &MountPoints) -> (MountPoints, Vec<String>) {
    let mut found = MountPoints::default();
    let mut problems = Vec::new();
    for stand_in in &planned.stand_ins {
        let Some(directory) = stand_in.path.parent().filter(|it| it.is_dir()) else {
            // Its directory may be a stand-in itself, and nothing gets into that one.
            continue;
        };
        if !is_missing(&stand_in.path)
            && !matches!(read::<Mark>(&stand_in.path, STAND_IN), Ok(Some(_)))
        {
            continue;
        }
        if stand_in.is_excluded {
            match exclusion(directory, &stand_in.path) {
                Ok(Tracking::Tracked) => continue,
                Ok(Tracking::Untracked(exclusion)) => found.exclusions.push(exclusion),
                Ok(Tracking::NoRepository) => {}
                Err(why) => {
                    problems.push(format!("{}: {why}", stand_in.path.display()));
                    continue;
                }
            }
        }
        found.stand_ins.push(stand_in.clone());
    }
    let litter = planned.litter.iter().filter(|it| is_missing(it));
    found.litter = litter.cloned().collect();
    (found, problems)
}

/// Lay what the record says, before its CLI runs. What can't be is no reason not to run it, since the CLI then holds
/// the place by itself. Returns why.
pub fn lay(record: &AttemptRecord) -> Vec<String> {
    let me = User::of(record);
    let mount_points = &record.mount_points;
    let mut problems = Vec::new();
    for git in git_directories(mount_points) {
        let lines = mount_points.exclusions.iter();
        let lines = lines.filter(|it| it.git_directory == git);
        let lines: Vec<_> = lines.map(|it| it.line.as_str()).collect();
        if let Err(error) = lay_in(git, &me, || exclude(git, &lines)) {
            problems.push(format!("{}: {error}", git.display()));
        }
    }
    let are_excluded = problems.is_empty();
    for directory in directories(mount_points) {
        let here = mount_points.stand_ins.iter();
        let here = here.filter(|it| it.path.parent() == Some(directory));
        let here: Vec<_> = here.filter(|it| are_excluded || !it.is_excluded).collect();
        let laid = lay_in(directory, &me, || {
            here.iter().try_for_each(|it| hold(it, &me))
        });
        if let Err(error) = laid
            && !here.is_empty()
        {
            problems.push(format!("{}: {error}", directory.display()));
        }
    }
    problems
}

/// `lay` runs once the directory lists the CLI. One that isn't there is made by the CLI, if at all.
fn lay_in(directory: &Path, me: &User, lay: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let laid = locked(directory, || {
        let users = read(directory, USED_BY)?.unwrap_or_default();
        write(directory, USED_BY, &with(users, me))?;
        lay()
    });
    laid.or_else(|error| match error.kind() {
        ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    })
}

fn hold(stand_in: &StandIn, me: &User) -> io::Result<()> {
    let path = &stand_in.path;
    if !is_missing(path) {
        return match read::<Mark>(path, STAND_IN)? {
            Some(mut mark) => {
                mark.needed_by = with(mark.needed_by, me);
                write(path, STAND_IN, &mark)
            }
            None => Ok(()),
        };
    }
    let unfinished = path.with_file_name(UNFINISHED);
    remove(&unfinished);
    let made = (|| {
        match &stand_in.text {
            Some(text) => write_new(&unfinished, text.as_bytes())?,
            None => fs::create_dir(&unfinished)?,
        }
        at_step();
        let mark = Mark {
            text: stand_in.text.clone().unwrap_or_default(),
            needed_by: vec![me.clone()],
        };
        write(&unfinished, STAND_IN, &mark)?;
        os::rename_to_new(&unfinished, path)
    })();
    at_step();
    if made.is_err() {
        remove(&unfinished);
    }
    // Somebody was faster.
    made.or_else(|error| match error.kind() {
        ErrorKind::AlreadyExists => Ok(()),
        _ => Err(error),
    })
}

/// A file, or a directory with nothing in it.
fn remove(path: &Path) -> bool {
    let is_removed = fs::remove_file(path).is_ok() || fs::remove_dir(path).is_ok();
    at_step();
    is_removed
}

fn locked<T>(directory: &Path, change: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let lock = File::open(directory)?;
    let is_locked = poll(LOCK_WAIT, || match lock.try_lock() {
        Ok(()) => Ok(Some(())),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    })?;
    is_locked.ok_or_else(|| io::Error::other("another program holds its lock"))?;
    change()
}

// --- After the CLI ---

/// Take the recorded CLI, which has ended, off all lists, and take away what then nobody needs. What fails is left for
/// whoever sweeps there next.
pub fn sweep(record: &AttemptRecord) {
    let me = User::of(record);
    let mount_points = &record.mount_points;
    // What is in a stand-in goes before it, and a file before the line that hides it from git.
    let all = directories(mount_points).into_iter().rev();
    let (git, others): (Vec<_>, Vec<_>) = all.partition(|it| it.join("info/exclude").exists());
    for directory in others.into_iter().chain(git) {
        let _ = locked(directory, || sweep_in(directory, &mount_points.litter, &me));
    }
}

fn sweep_in(directory: &Path, litter: &[PathBuf], me: &User) -> io::Result<()> {
    let users = others(read(directory, USED_BY)?.unwrap_or_default(), me);
    for path in litter {
        if path.parent() == Some(directory) && is_placeholder(path) {
            hand_on(path, &users)?;
        }
    }
    remove(&directory.join(UNFINISHED));
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let Some(mark) = read::<Mark>(&path, STAND_IN).ok().flatten() else {
            continue;
        };
        let needed_by = others(mark.needed_by.clone(), me);
        if needed_by.is_empty() {
            take_away(&path, &mark);
        } else if needed_by != mark.needed_by {
            write(&path, STAND_IN, &Mark { needed_by, ..mark })?;
        }
    }
    if users.is_empty() {
        // One that can't be read has no block of ours.
        let _ = include(directory);
        erase(directory, USED_BY);
        return Ok(());
    }
    write(directory, USED_BY, &users)
}

/// As the CLIs lay them. They may be in use by another CLI of the directory, whose protection their removal would end.
fn is_placeholder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| {
        let mode = found.permissions().mode() & 0o777;
        (found.is_dir() && mode == 0o700)
            || (found.is_file() && found.len() == 0 && [0o444, 0o600].contains(&mode))
    }) && matches!(os::attribute(path, STAND_IN), Ok(None))
}

/// From now on it is a stand-in of whoever is left. The sweep removes it at once if that is nobody.
fn hand_on(path: &Path, users: &[User]) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_file() {
        // The attributes of a file that can only be read can't be written.
        let mut options = File::options();
        let file = options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        file.set_permissions(Permissions::from_mode(0o600))?;
        at_step();
    }
    let mark = Mark {
        text: String::new(),
        needed_by: users.to_vec(),
    };
    write(path, STAND_IN, &mark)
}

fn take_away(path: &Path, mark: &Mark) {
    let is_as_laid = path.is_dir() || fs::read(path).is_ok_and(|text| text == mark.text.as_bytes());
    if !is_as_laid || !remove(path) {
        // Somebody put something into it, so it is theirs.
        erase(path, STAND_IN);
    }
}

// --- What git sees ---

enum Tracking {
    Tracked,
    Untracked(Exclusion),
    NoRepository,
}

/// Without git nobody commits a stand-in either.
fn exclusion(directory: &Path, path: &Path) -> Result<Tracking, String> {
    let asked = [
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
        "--show-prefix",
    ];
    let Some(answer) = git(directory, &asked)? else {
        return Ok(Tracking::NoRepository);
    };
    let mut lines = answer.lines();
    let git_directory = lines.next().map(PathBuf::from).unwrap_or_default();
    let prefix = lines.next().unwrap_or_default();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tracked = git(directory, &["ls-files", "--", &name])?;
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
fn git(directory: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    // The settings of the repository may run a program.
    command.args(["-c", "core.fsmonitor=false", "-C"]);
    command.arg(directory).args(args).env("LC_ALL", "C");
    let output = match command.output() {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        output => output.map_err(|error| format!("can't run git: {error}"))?,
    };
    if output.status.success() {
        return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
    }
    let why = String::from_utf8_lossy(&output.stderr);
    match why.contains("not a git repository") {
        true => Ok(None),
        false => Err(format!("git says: {}", why.trim())),
    }
}

/// Add lines to Meridian's block. It comes first, so that whatever follows stays as it is to the last byte.
fn exclude(git_directory: &Path, lines: &[&str]) -> io::Result<()> {
    let info = git_directory.join("info");
    let path = info.join("exclude");
    let text = read_exclusions(&info)?;
    let (block, rest) = split(text.as_deref().unwrap_or_default());
    let mut all: BTreeSet<&str> = lines.iter().copied().collect();
    let is_ours = |it: &&str| !it.starts_with('#');
    all.extend(block.lines().filter(is_ours));
    let was_missing = text.is_none() || block.lines().any(|it| it == FILE_WAS_MISSING);
    let mut head = vec![BLOCK_BEGINS];
    head.extend(was_missing.then_some(FILE_WAS_MISSING));
    let new = head.into_iter().chain(all).chain([BLOCK_ENDS]);
    let new: String = new.map(|line| format!("{line}\n")).collect();
    if new == block {
        return Ok(());
    }
    fs::create_dir_all(&info)?;
    replace(&path, &[new.as_bytes(), rest].concat())
}

/// Remove the block.
fn include(git_directory: &Path) -> io::Result<()> {
    let info = git_directory.join("info");
    let path = info.join("exclude");
    remove(&half_written(&path));
    let text = read_exclusions(&info)?.unwrap_or_default();
    let (block, rest) = split(&text);
    if block.is_empty() {
        return Ok(());
    }
    if rest.is_empty() && block.lines().any(|it| it == FILE_WAS_MISSING) {
        remove(&path);
        return Ok(());
    }
    replace(&path, rest)
}

/// `None` where there are none.
fn read_exclusions(info: &Path) -> io::Result<Option<Vec<u8>>> {
    let path = info.join("exclude");
    if is_missing(&path) {
        return Ok(None);
    }
    let is_plain = fs::symlink_metadata(info)?.is_dir() && fs::symlink_metadata(&path)?.is_file();
    if !is_plain {
        return Err(io::Error::other("info/exclude is a link, or no file"));
    }
    fs::read(path).map(Some)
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

fn half_written(path: &Path) -> PathBuf {
    path.with_added_extension("meridian")
}

/// At once.
fn replace(path: &Path, text: &[u8]) -> io::Result<()> {
    let new = half_written(path);
    remove(&new);
    write_new(&new, text)?;
    at_step();
    if let Ok(found) = fs::metadata(path) {
        fs::set_permissions(&new, found.permissions())?;
    }
    fs::rename(&new, path)?;
    at_step();
    Ok(())
}

fn write_new(path: &Path, text: &[u8]) -> io::Result<()> {
    File::create_new(path)?.write_all(text)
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
