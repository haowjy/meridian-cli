//! Reads what an agent may have named, or have put in the place of something else. This program isn't in the agent's
//! sandbox, so it would read for it what the agent itself can't.
//!
//! **A file is opened once, and all that is asked of it is asked of what was opened**: whether it is a file, where it really
//! is, and what is in it. A path that was looked at before it was opened may lead somewhere else by then.

use crate::platform;
use crate::transport::error;
use meridian_engine::plain_path;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// As long as a line of the protocol. Nothing that is longer could be passed on.
const LONGEST: u64 = 4 << 20;

/// Never a pipe, for which this would wait until somebody writes.
pub fn open(path: &Path) -> io::Result<File> {
    let file = platform::open_without_waiting(path)?;
    match file.metadata()?.is_file() {
        true => Ok(file),
        false => Err(error(io::ErrorKind::InvalidInput, "isn't a file")),
    }
}

/// `may_be_at` is asked with its real path, after every link.
pub fn read(path: &Path, may_be_at: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<String> {
    let file = open(path)?;
    may_be_at(&platform::path_of(&file)?)?;
    let mut text = String::new();
    file.take(LONGEST + 1).read_to_string(&mut text)?;
    match text.len() as u64 > LONGEST {
        true => Err(error(io::ErrorKind::InvalidInput, "is longer than 4 MiB")),
        false => Ok(text),
    }
}

/// Only what is in this directory, whose path is a real one.
pub fn read_in(directory: &Path, path: &Path) -> io::Result<String> {
    read(path, |real| match real.starts_with(directory) {
        true => Ok(()),
        false => {
            let directory = plain_path(directory);
            let problem = format!("it leads out of {}", directory.display());
            Err(error(io::ErrorKind::InvalidInput, problem))
        }
    })
}
