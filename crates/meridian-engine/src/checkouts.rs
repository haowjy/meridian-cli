//! The directory that a CLI starts in and the one that its agent works in, by what the person's files say of the two. None of it
//! does I/O.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The operating system that the CLI runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum System {
    Linux,
    MacOs,
    Windows,
}

impl System {
    pub const CURRENT: Self = if cfg!(windows) {
        Self::Windows
    } else if cfg!(target_os = "macos") {
        Self::MacOs
    } else {
        Self::Linux
    };
}

/// The user's files, for a CLI that keeps settings there. Errors are for a person, and name the file.
pub struct UserFiles<'a> {
    pub home: &'a Path,
    /// Of the environment that the CLI will have.
    pub variable: &'a dyn Fn(&str) -> Option<PathBuf>,
    /// Of a file that anybody may have laid there, by where it really is: a link that takes its place meanwhile isn't followed.
    /// Empty where there is no such file.
    pub text: &'a dyn Fn(&Path) -> Result<String, String>,
    /// What a directory has, in the order of the names. Nothing where there is none.
    pub names: &'a dyn Fn(&Path) -> Result<Vec<PathBuf>, String>,
    /// Where a path leads, through every link.
    pub real: &'a dyn Fn(&Path) -> PathBuf,
}

impl UserFiles<'_> {
    /// What it says, wherever links lead.
    pub fn read(&self, path: &Path) -> Result<String, String> {
        (self.text)(&(self.real)(path))
    }

    /// The root of the repository or worktree around a directory, or itself outside of one.
    pub fn checkout_of<'b>(&self, directory: &'b Path) -> &'b Path {
        let has_git = |it: &&Path| {
            let git = it.join(".git");
            !(self.names)(&git).unwrap_or_default().is_empty()
                || self.read(&git).is_ok_and(|it| !it.is_empty())
        };
        directory.ancestors().find(has_git).unwrap_or(directory)
    }
}

/// The checkout that a CLI starts in, and the other one that its agent works in, each by its real path. A call may go through in
/// the second only if it does in the first, so whatever closes something in the first has to close the same in the second.
pub struct Checkouts<'a> {
    files: &'a UserFiles<'a>,
    pub first: PathBuf,
    pub second: PathBuf,
    /// The first as the launch was given it, by whatever links.
    given: PathBuf,
}

impl<'a> Checkouts<'a> {
    /// An error where a rule couldn't name one of the two directories.
    pub fn new(files: &'a UserFiles, cwd: &Path, task_dir: &Path) -> Result<Self, String> {
        let root = |path: &Path| {
            let path = (files.real)(path);
            check_path(&path)?;
            Ok::<_, String>(files.checkout_of(&path).to_owned())
        };
        Ok(Self {
            files,
            first: root(cwd)?,
            second: root(task_dir)?,
            given: files.checkout_of(cwd).to_owned(),
        })
    }

    /// Whether a whole path without patterns is in the first or above it, by whatever links.
    pub fn may_be_in_first(&self, path: &Path) -> bool {
        let real = |it: &Path| (self.files.real)(it);
        // Of a path to nothing, only what is above it has a real one.
        let is_in = path.ancestors().any(|it| real(it).starts_with(&self.first));
        is_in || self.first.starts_with(real(path))
    }

    /// Whether a text that isn't a path has the first one's in it, also as `~/` or `$HOME/` would begin it. Not where the name
    /// goes on, as `main.old` does.
    pub fn is_first_in(&self, text: &str) -> bool {
        let spelled = |it: &Path| it.display().to_string().replace('\\', "/");
        let text = text.replace('\\', "/");
        let goes_on = |it: char| it.is_alphanumeric() || "-_.".contains(it);
        let has = |name: &str| {
            let mut rests = text
                .match_indices(name)
                .map(|(at, _)| &text[at + name.len()..]);
            rests.any(|rest| !rest.starts_with(goes_on))
        };
        let home = self.files.home;
        let real_home = (self.files.real)(home);
        [(&self.first, &*real_home), (&self.given, home)]
            .into_iter()
            .any(|(first, home)| match first.strip_prefix(home) {
                Ok(rest) if !rest.as_os_str().is_empty() => has(&format!("/{}", spelled(rest))),
                _ => has(&spelled(first)),
            })
    }
}

/// A path goes into the rules of a CLI, where some characters are patterns.
pub(crate) fn check_path(path: &Path) -> Result<(), String> {
    let shown = path.display();
    let is_plain = path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
        && !path.components().any(|part| part.as_os_str() == "..");
    if !path.is_absolute() || !is_plain {
        return Err(format!("{shown} isn't a whole and plain path"));
    }
    let Some(text) = path.to_str() else {
        return Err(format!("{shown} isn't Unicode"));
    };
    let is_pattern = |it: char| it.is_control() || "*?[]{}".contains(it);
    if text.contains(is_pattern) || (cfg!(not(windows)) && text.contains('\\')) {
        return Err(format!(
            "{shown} has a character that rules take for a pattern"
        ));
    }
    match path.parent() {
        Some(_) => Ok(()),
        None => Err(format!("{shown} is the whole disk")),
    }
}
