//! Meridian's plugins for the CLIs that a person's chats run in, written out for those CLIs to load. The engine knows
//! which files a CLI has.
//!
//! **A directory of one is never changed** (`clients/<hash of what is in it>`): Claude loads a plugin again whose files
//! change, and a chat keeps the plugin of the build that it was started by. It appears whole, by a rename.
//!
//! It names this program by its path. A CLI's `PATH` may lead to another `meridian`, by the person's own settings.

use crate::platform::{self, private_directory};
use crate::transport::{Home, hash, random_id, replace_private};
use meridian_engine::adapter::{HarnessKind, tui_plugin};
use std::fs;
use std::io;
use std::path::PathBuf;

/// Where this CLI's is, once it is there. `None` for a CLI that has none.
pub fn directory(home: &Home, cli: HarnessKind, meridian: &str) -> io::Result<Option<PathBuf>> {
    let files = tui_plugin(cli, meridian);
    if files.is_empty() {
        return Ok(None);
    }
    let mut name = hash(serde_json::to_vec(&files)?);
    name.truncate(16);
    let all = all(home);
    let directory = all.join(name);
    if directory.is_dir() {
        return Ok(Some(directory));
    }
    private_directory(&all, &home.root)?;
    let temporary = all.join(format!("{}.tmp", random_id()?));
    let write = || {
        for (path, contents) in files {
            let path = temporary.join(path);
            private_directory(path.parent().expect("it is in one"), &home.root)?;
            replace_private(&path, contents.as_bytes())?;
        }
        platform::rename(&temporary, &directory)?;
        platform::sync_directory(&all)
    };
    let written = write();
    if written.is_err() {
        let _ = fs::remove_dir_all(&temporary);
    }
    written.map(|()| Some(directory))
}

/// Only while no chat runs: each may have any of them open.
pub fn delete_all(home: &Home) -> io::Result<()> {
    match fs::remove_dir_all(all(home)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        deleted => deleted,
    }
}

fn all(home: &Home) -> PathBuf {
    home.root.join("clients")
}
