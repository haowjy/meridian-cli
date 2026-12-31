//! What `import` says it did. `--json` prints it as it is.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How many sessions of Python Meridian's became what, each counted once.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ImportReport {
    pub python_home: PathBuf,
    /// Threads that weren't here before.
    pub new: usize,
    /// Those that Python Meridian has gone on with since the last import.
    pub updated: usize,
    pub unchanged: usize,
    /// Python Meridian has less of them now than when they were imported, so they stay as they were.
    pub kept: usize,
    /// Somebody has gone on with them here, so they are this program's own.
    pub continued_here: usize,
    pub skipped: Vec<NotImported>,
    /// Those of which the conversation is gone, and any record of what came of it.
    pub left_behind: usize,
    /// Says of each of those what it was.
    pub left_behind_file: PathBuf,
    /// The new ones that couldn't keep their ID, as another session has it.
    pub new_ids: Vec<NewId>,
    /// The files and folders that couldn't be read. Everything else was.
    pub problems: Vec<String>,
}

/// A session that the next import looks at again.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NotImported {
    pub project: String,
    pub session: String,
    pub why: String,
}

/// The old one still means it in its own project.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NewId {
    pub project: String,
    pub old: String,
    pub new: String,
}
