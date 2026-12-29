//! Meridian's plugins for the CLIs that a person's chats run in, written out for those CLIs to load.
//!
//! **A directory of them is never changed** (`clients/<hash of what is in it>`): Claude loads a plugin again whose files
//! change, and a chat keeps the plugins of the build that it was started by. It appears whole, by a rename.
//!
//! They name this program by its path. A CLI's `PATH` may lead to another `meridian`, by the person's own settings.

use crate::platform::{self, private_directory};
use crate::transport::{Home, hash, random_id, replace_private};
use std::fs;
use std::io;
use std::path::PathBuf;

const SHARED: &str = include_str!("../../clients/chat.ts");
const FILES: [(&str, &str); 6] = [
    (
        "claude/.claude-plugin/plugin.json",
        include_str!("../../clients/claude/plugin.json"),
    ),
    (
        "claude/hooks/hooks.json",
        include_str!("../../clients/claude/hooks.json"),
    ),
    (
        "claude/hooks/register.ts",
        include_str!("../../clients/claude/register.ts"),
    ),
    ("claude/hooks/chat.ts", SHARED),
    (
        "pi/meridian-next.ts",
        include_str!("../../clients/pi/meridian-next.ts"),
    ),
    ("pi/chat.ts", SHARED),
];

/// Where they are for this program, once they are there.
pub fn directory(home: &Home, meridian: &str) -> io::Result<PathBuf> {
    let program = format!(
        "export const MERIDIAN = {};\n",
        serde_json::to_string(meridian)?
    );
    let mut files = FILES.to_vec();
    files.extend(["claude/hooks/program.ts", "pi/program.ts"].map(|path| (path, program.as_str())));
    let mut name = hash(serde_json::to_vec(&files)?);
    name.truncate(16);
    let all = all(home);
    let directory = all.join(name);
    if directory.is_dir() {
        return Ok(directory);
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
    written.map(|()| directory)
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
