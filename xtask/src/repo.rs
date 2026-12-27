//! The repository's files: git, and paths relative to the root with `/` on every system.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Read when it runs, since a build cache may hand one checkout's binary to another.
pub fn root() -> Result<PathBuf, String> {
    let xtask = std::env::var_os("CARGO_MANIFEST_DIR").ok_or("run it as `cargo xtask`")?;
    let root = Path::new(&xtask).parent().ok_or("xtask has no parent")?;
    Ok(root.to_path_buf())
}

/// What git printed, or what it complained about.
pub fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let done = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|error| format!("can't run git: {error}"))?;
    if done.status.success() {
        Ok(String::from_utf8_lossy(&done.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&done.stderr).trim_end().to_owned())
    }
}

/// The files that a git command printed with `-z`.
pub fn git_files(root: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let listed = git(root, args)?;
    let files = listed.split('\0').filter(|file| !file.is_empty());
    Ok(files.map(str::to_owned).collect())
}

pub fn read(root: &Path, file: &str) -> Result<String, String> {
    let bytes = std::fs::read(root.join(file)).map_err(|error| format!("{file}: {error}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn dirname(file: &str) -> &str {
    file.rsplit_once('/')
        .map_or(".", |(directory, _)| directory)
}

pub fn basename(file: &str) -> &str {
    file.rsplit_once('/').map_or(file, |(_, name)| name)
}

/// `path` from `base`, without `.` and `..` where it can be; a closing `/` stays.
pub fn join(base: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|it| *it != "..") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    if parts.is_empty() {
        return ".".to_owned();
    }
    let slash = if path.ends_with('/') { "/" } else { "" };
    parts.join("/") + slash
}
