//! What git's own files say of a linked worktree, read without git. Agents write in worktrees, so nothing here follows
//! what a file says without a second one that says the same.

use crate::platform::can_enter;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// What git takes a directory for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The main checkout, with the repository in its `.git`.
    Main,
    Linked(Linked),
    /// Its `.git` file leads elsewhere, as a submodule's does.
    Elsewhere,
    /// A repository itself.
    Bare,
    /// A part of the checkout around it, if there is one. Its `.git` may be there and hold no repository: git then looks
    /// further, and so does everybody else.
    Nothing,
}

impl Kind {
    pub fn of(directory: &Path) -> Self {
        let git = directory.join(".git");
        if git.is_file() {
            return Linked::read(directory).map_or(Self::Elsewhere, Self::Linked);
        }
        match (
            Signs::of(&git).is_repository(),
            Signs::of(directory).is_repository(),
        ) {
            (true, _) => Self::Main,
            (_, true) => Self::Bare,
            _ => Self::Nothing,
        }
    }

    pub fn is_checkout(&self) -> bool {
        !matches!(self, Self::Bare | Self::Nothing)
    }
}

/// What git looks at to tell whether a directory is a repository. `is_git_directory` in its `setup.c` is the same from 2.17 to
/// 2.98:
///
/// 1. `HEAD` names a ref or a commit, or is a link to `refs/…`, whether that is there or not.
/// 2. The *common directory* is what the file `commondir` names, or this one without such a file.
/// 3. In the common directory `objects` and `refs` can be entered. A file that can be run passes for that.
///
/// Git then obeys `config` in the common directory, runs the `hooks` there, and may read `config.worktree` in this one. It asks this
/// of `.git` first, then of the directory around it, and then goes up. A `.git` that is a file and leads nowhere ends that.
///
/// `GIT_OBJECT_DIRECTORY` and `GIT_COMMON_DIR` replace a part of it, and are left out here: whoever has one set for good has
/// all their repositories share that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signs {
    pub has_head: bool,
    /// Where `commondir` leads, unless that is here.
    pub common: Option<PathBuf>,
    /// These are about the directory itself, wherever the common one is.
    pub has_objects: bool,
    pub has_refs: bool,
}

impl Signs {
    pub fn of(directory: &Path) -> Self {
        let common = text(&directory.join("commondir"));
        let common = common.filter(|it| !it.is_empty());
        let common = common.map(|it| directory.join(it.trim_end_matches(['\n', '\r'])));
        let is_here = |it: &PathBuf| match (fs::canonicalize(it), fs::canonicalize(directory)) {
            (Ok(common), Ok(here)) => common == here,
            _ => false,
        };
        Self {
            has_head: is_head(&directory.join("HEAD")),
            common: common.filter(|it| !is_here(it)),
            has_objects: can_enter(&directory.join("objects")),
            has_refs: can_enter(&directory.join("refs")),
        }
    }

    pub fn is_repository(&self) -> bool {
        let holds = |common: &PathBuf| {
            ["objects", "refs"]
                .iter()
                .all(|it| can_enter(&common.join(it)))
        };
        let common = self.common.as_ref().map(holds);
        self.has_head && common.unwrap_or(self.has_objects && self.has_refs)
    }
}

fn is_head(path: &Path) -> bool {
    if let Ok(target) = fs::read_link(path) {
        return target.starts_with("refs");
    }
    let Some(text) = text(path) else { return false };
    let is_hash = |it: &str| it.len() >= 40 && it.bytes().take(40).all(|it| it.is_ascii_hexdigit());
    match text.strip_prefix("ref:") {
        Some(name) => name.trim_start().starts_with("refs/"),
        None => is_hash(&text),
    }
}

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
