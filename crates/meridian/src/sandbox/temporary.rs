//! Where a sandboxed agent keeps its temporary files: a directory of its launch alone, with a short path, since Claude needs that
//! ([`meridian_engine::adapter::TEMP_DIR_BYTES`]).
//!
//! **The name says whose it is**, so nothing has to be written down for a program that is killed: the daemon knows the
//! names of all launches that run, and at its start deletes any other that begins as its home's do.

use crate::transport::{Home, hash, random_id};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const PREFIX: &str = "mn";
const OF_THE_HOME: usize = 6;
const OF_THE_LAUNCH: usize = 8;

/// Of a launch, by the key of its shim. Others on this machine can't guess it and put something there first.
pub fn of_launch(home: &Home, shim_key: &str) -> io::Result<PathBuf> {
    named(home, &hash(shim_key))
}

fn named(home: &Home, name: &str) -> io::Result<PathBuf> {
    Ok(place()?.join(format!("{}{}", prefix(home), &name[..OF_THE_LAUNCH])))
}

fn prefix(home: &Home) -> String {
    format!("{PREFIX}{}", &home.id[..OF_THE_HOME])
}

/// `TMPDIR` is mostly too long on macOS, and may be the user's own.
fn place() -> io::Result<PathBuf> {
    match cfg!(windows) {
        true => fs::canonicalize(std::env::temp_dir()),
        false => fs::canonicalize("/tmp"),
    }
}

/// Empty, and this user's alone. What an earlier process of the same launch left there goes.
pub fn make(directory: &Path) -> io::Result<()> {
    remove(directory)?;
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(builder, 0o700);
    builder.create(directory)
}

pub fn remove(directory: &Path) -> io::Result<()> {
    let removed = match fs::remove_dir_all(directory) {
        // An agent's program may have left directories that nobody can write in, as Go's cache of modules has.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            open_all(directory)?;
            fs::remove_dir_all(directory)
        }
        removed => removed,
    };
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn open_all(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        // Not of what a link leads to.
        if entry.file_type()?.is_dir() {
            open_all(&entry.path())?;
        }
    }
    Ok(())
}

/// Those of this home that no launch in `running` has.
pub fn left_over(home: &Home, running: &HashSet<PathBuf>) -> io::Result<Vec<PathBuf>> {
    let prefix = prefix(home);
    let is_ours = |name: &OsStr| {
        let name = name.to_str().and_then(|it| it.strip_prefix(&prefix));
        name.is_some_and(|it| {
            it.len() == OF_THE_LAUNCH && it.bytes().all(|it| it.is_ascii_hexdigit())
        })
    };
    let mut found = Vec::new();
    for entry in fs::read_dir(place()?)? {
        let path = entry?.path();
        if path.file_name().is_some_and(is_ours) && !running.contains(&path) {
            found.push(path);
        }
    }
    Ok(found)
}

/// For a plan that nothing is started by.
pub struct Borrowed(PathBuf);

impl Borrowed {
    pub fn new(home: &Home) -> io::Result<Self> {
        let directory = named(home, &random_id()?)?;
        make(&directory)?;
        Ok(Self(directory))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Borrowed {
    fn drop(&mut self) {
        let _ = remove(&self.0);
    }
}
