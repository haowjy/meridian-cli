//! Idle-only atomic-rename self-updater.
//!
//! Never swaps while `active_turns > 0`. On Unix, stages a temp file in the
//! same directory and atomically renames over `current_exe`. On Windows,
//! renames the running executable aside to `.old.exe` before placing the new
//! binary, and cleans up `.old.exe` on next startup.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOutcome {
    Swapped,
    DeferredActiveTurns,
}

pub fn old_binary_path(current_exe: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        current_exe.with_extension("old.exe")
    }
    #[cfg(not(windows))]
    {
        current_exe.with_extension("old")
    }
}

/// Removes any `.old.exe` left behind by a previous Windows rename-aside update.
pub fn cleanup_old_binary(current_exe: &Path) {
    let old = old_binary_path(current_exe);
    if old.exists() {
        let _ = fs::remove_file(&old);
    }
}

/// Stages `new_binary` and atomically replaces `current_exe` only when `active_turns == 0`.
pub fn stage_and_swap(
    new_binary: &Path,
    current_exe: &Path,
    active_turns: usize,
) -> Result<UpdateOutcome> {
    if active_turns > 0 {
        return Ok(UpdateOutcome::DeferredActiveTurns);
    }
    ensure!(
        new_binary.is_file(),
        "update binary does not exist: {}",
        new_binary.display()
    );
    let parent = current_exe
        .parent()
        .context("current executable has no parent directory")?;
    let staged = parent.join(format!(
        ".meridian-flow-update-{}.tmp",
        uuid::Uuid::new_v4()
    ));
    fs::copy(new_binary, &staged)
        .with_context(|| format!("staging update to {}", staged.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
        fs::rename(&staged, current_exe)?;
    }

    #[cfg(windows)]
    {
        let old = old_binary_path(current_exe);
        let _ = fs::remove_file(&old);
        if current_exe.exists() {
            fs::rename(current_exe, &old)?;
        }
        if let Err(err) = fs::rename(&staged, current_exe) {
            let _ = fs::rename(&old, current_exe);
            return Err(err.into());
        }
    }

    Ok(UpdateOutcome::Swapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_defers_when_active_turns_nonzero_and_swaps_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("meridian-flow");
        let next = dir.path().join("meridian-flow-new");
        fs::write(&current, b"old-bin").unwrap();
        fs::write(&next, b"new-bin").unwrap();

        assert_eq!(
            stage_and_swap(&next, &current, 1).unwrap(),
            UpdateOutcome::DeferredActiveTurns
        );
        assert_eq!(fs::read(&current).unwrap(), b"old-bin");

        assert_eq!(
            stage_and_swap(&next, &current, 0).unwrap(),
            UpdateOutcome::Swapped
        );
        assert_eq!(fs::read(&current).unwrap(), b"new-bin");
    }
}
