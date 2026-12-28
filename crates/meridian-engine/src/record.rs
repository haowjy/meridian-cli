//! The one file an attempt ever has at its path: the CLI's record, or a cleanup's claim that the
//! attempt will never run. It is linked into place whole, never replaced and never deleted.

use crate::LaunchMode;
use crate::sandbox::MountPoints;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptFile {
    Started(AttemptRecord),
    Claimed(ClaimRecord),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub attempt_id: String,
    pub mode: LaunchMode,
    pub pid: u32,
    /// When the process was born, in the system's own terms. With the PID it names one process,
    /// across reboots too.
    pub birth: String,
    /// For a cleanup to take away.
    #[serde(default, skip_serializing_if = "MountPoints::is_empty")]
    pub mount_points: MountPoints,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRecord {
    pub attempt_id: String,
    pub reason: String,
}

#[derive(Debug)]
pub(crate) enum PublishResult {
    Published,
    /// Another file was there first; this is what it says.
    Lost(AttemptFile),
}

pub(crate) fn publish_once(path: &Path, file: &AttemptFile) -> io::Result<PublishResult> {
    let temporary = temporary_beside(path);
    let written = File::create_new(&temporary).and_then(|mut handle| {
        handle.write_all(&serde_json::to_vec(file)?)?;
        // A power cut must not leave an empty file at a path that is never written again.
        handle.sync_all()
    });
    let linked = written.and_then(|()| fs::hard_link(&temporary, path));
    let _ = fs::remove_file(&temporary);
    match linked {
        Ok(()) => Ok(PublishResult::Published),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            read(path).map(PublishResult::Lost)
        }
        Err(error) => Err(error),
    }
}

pub fn read(path: &Path) -> io::Result<AttemptFile> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// A name no process has used: one killed after linking leaves its temporary file as a second name
/// for the record, so writing to that name again would change the record.
fn temporary_beside(path: &Path) -> PathBuf {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}-{nanos}-{count}.tmp", std::process::id()));
    name.into()
}
