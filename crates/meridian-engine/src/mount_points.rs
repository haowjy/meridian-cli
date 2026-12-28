//! Lays the [`MountPoints`] of a launch and takes them away again.
//!
//! Several CLIs may run in one directory, so each start holds a shared lock on the directories that its mount points are
//! in, which ends with its program. Whoever ends a CLI takes them away only if nobody else holds one.

use crate::sandbox::{MountPoints, StandIn, StandInKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::Path;

/// What git takes for the directory that `commondir` is in.
const OWN_DIRECTORY: &[u8] = b".\n";

/// They stay until this is dropped.
#[derive(Debug)]
pub(crate) struct Held {
    mount_points: MountPoints,
    locks: Vec<File>,
}

impl Held {
    pub fn lay(mount_points: &MountPoints) -> io::Result<Self> {
        let mut held = Self {
            mount_points: mount_points.clone(),
            locks: Vec::new(),
        };
        for directory in directories(mount_points) {
            // Where a file system has no locks, nothing is taken away either.
            if let Ok(directory) = File::open(directory)
                && directory.lock_shared().is_ok()
            {
                held.locks.push(directory);
            }
        }
        for stand_in in &mount_points.stand_ins {
            let Err(error) = create(stand_in) else {
                continue;
            };
            match error.kind() {
                // It is there. Or its directory isn't, where a CLI holds that one's place.
                ErrorKind::AlreadyExists | ErrorKind::NotFound | ErrorKind::NotADirectory => {}
                kind => {
                    let why = format!("{}: {error}", stand_in.path.display());
                    return Err(io::Error::new(kind, why));
                }
            }
        }
        Ok(held)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.locks.clear();
        sweep(&self.mount_points);
    }
}

fn directories(mount_points: &MountPoints) -> BTreeSet<&Path> {
    let stand_ins = mount_points.stand_ins.iter().map(|it| &it.path);
    let all = stand_ins.chain(&mount_points.litter);
    all.filter_map(|path| path.parent()).collect()
}

/// Take away what nobody has put anything into, once no CLI needs its directory.
pub(crate) fn sweep(mount_points: &MountPoints) {
    let mut by_dir: BTreeMap<&Path, (Vec<&Path>, Vec<&StandIn>)> = BTreeMap::new();
    for path in &mount_points.litter {
        if let Some(dir) = path.parent() {
            by_dir.entry(dir).or_default().0.push(path);
        }
    }
    for stand_in in &mount_points.stand_ins {
        if let Some(dir) = stand_in.path.parent() {
            by_dir.entry(dir).or_default().1.push(stand_in);
        }
    }
    // Deepest first so a stand-in directory is emptied before its own parent is swept.
    let mut dirs: Vec<_> = by_dir.into_iter().collect();
    dirs.sort_by(|(a, _), (b, _)| b.components().count().cmp(&a.components().count()));
    for (directory, (litter, stand_ins)) in dirs {
        let Ok(lock) = File::open(directory) else {
            continue;
        };
        if lock.try_lock().is_err() {
            continue;
        }
        // A stand-in may have some of them in it.
        for path in litter {
            take_away(path, true, 0o700, b"");
            take_away(path, false, 0o444, b"");
        }
        for stand_in in stand_ins {
            let (mode, text) = shape(stand_in.kind);
            let is_dir = stand_in.kind == StandInKind::Directory;
            take_away(&stand_in.path, is_dir, mode, text);
        }
        drop(lock);
    }
}

/// How a stand-in is made. A person's own empty directory mostly has another mode, and stays.
fn shape(kind: StandInKind) -> (u32, &'static [u8]) {
    match kind {
        StandInKind::Directory => (0o700, b""),
        StandInKind::EmptyFile => (0o600, b""),
        StandInKind::OwnDirectory => (0o600, OWN_DIRECTORY),
    }
}

#[cfg(unix)]
fn take_away(path: &Path, is_dir: bool, mode: u32, text: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(found) = fs::symlink_metadata(path) else {
        return;
    };
    if found.permissions().mode() & 0o777 != mode {
        return;
    }
    if is_dir && found.is_dir() {
        // It fails where something is in it: that is somebody's.
        let _ = fs::remove_dir(path);
    } else if !is_dir
        && found.is_file()
        && found.len() == text.len() as u64
        && fs::read(path).is_ok_and(|it| it == text)
    {
        let _ = fs::remove_file(path);
    }
}

#[cfg(unix)]
fn create(stand_in: &StandIn) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let (mode, text) = shape(stand_in.kind);
    if stand_in.kind == StandInKind::Directory {
        return fs::DirBuilder::new().mode(mode).create(&stand_in.path);
    }
    let mut options = File::options();
    options.write(true).create_new(true).mode(mode);
    options.open(&stand_in.path)?.write_all(text)
}

/// Only Linux needs any.
#[cfg(not(unix))]
fn take_away(_: &Path, _: bool, _: u32, _: &[u8]) {}

#[cfg(not(unix))]
fn create(_: &StandIn) -> io::Result<()> {
    Ok(())
}
