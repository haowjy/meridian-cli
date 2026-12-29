//! What git's own files say of a linked worktree, read without git. Agents write in worktrees, so nothing here follows
//! what a file says without a second one that says the same.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A checkout whose `.git` file leads to a repository that has such a worktree. Anybody can write that file, so the
/// repository has to know this very checkout, too: [`Linked::registered`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked {
    /// The worktree's own part of the repository, `<common>/worktrees/<name>`.
    pub git_dir: PathBuf,
    /// What all worktrees share: the main checkout's `.git`, or a bare repository.
    pub common: PathBuf,
    /// The `.git` file that the repository has for it, where there is one: a worktree that was moved or deleted has left
    /// its registration behind.
    pub registered: Option<PathBuf>,
}

impl Linked {
    /// `None` for any other checkout, a submodule too.
    pub fn read(checkout: &Path) -> Option<Self> {
        let link = text(&checkout.join(".git"))?;
        let git_dir = fs::canonicalize(checkout.join(link.strip_prefix("gitdir:")?.trim())).ok()?;
        let common = text(&git_dir.join("commondir"))?;
        let common = fs::canonicalize(git_dir.join(common.trim())).ok()?;
        if git_dir.parent()? != common.join("worktrees") {
            return None;
        }
        let registered = text(&git_dir.join("gitdir"));
        let registered = registered.and_then(|it| fs::canonicalize(git_dir.join(it.trim())).ok());
        Some(Self {
            registered: registered.filter(|it| it.is_file()),
            git_dir,
            common,
        })
    }

    /// Whether the repository has it at this place, and not at another or at one that is gone.
    pub fn is_registered_at(&self, checkout: &Path) -> bool {
        self.registered.is_some() && self.registered == fs::canonicalize(checkout.join(".git")).ok()
    }
}

/// Of a file that holds one path. A pipe in its place would never end.
fn text(path: &Path) -> Option<String> {
    const LONGEST: u64 = 64 << 10;
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    let file = fs::File::open(path).ok()?;
    file.take(LONGEST).read_to_string(&mut text).ok()?;
    Some(text)
}
