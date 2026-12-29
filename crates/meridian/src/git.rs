//! What a directory is to git, and what git's own files say of a linked worktree, read without git but for [`tracks`]. Agents write in
//! worktrees, so nothing here follows what a file says without a second one that says the same.

use crate::files;
use crate::platform::can_enter;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Meridian's own file at the root of a project.
pub const PROJECT_FILE: &str = "meridian.toml";

/// The nearest directory around this one that is a checkout or has a `meridian.toml`. A linked worktree is one by itself.
pub fn root_around(directory: &Path) -> Option<&Path> {
    let is_root = |at: &&Path| Kind::of(at).is_checkout() || at.join(PROJECT_FILE).is_file();
    directory.ancestors().find(is_root)
}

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
        let common = path_in(&directory.join("commondir"), "");
        let common = common.map(|it| directory.join(it));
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
    let Some(text) = bytes(path) else {
        return false;
    };
    match text.strip_prefix(b"ref:") {
        Some(name) => name.trim_ascii_start().starts_with(b"refs/"),
        None => text.len() >= 40 && text[..40].iter().all(u8::is_ascii_hexdigit),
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
        let git_dir = path_in(&checkout.join(".git"), "gitdir: ")?;
        let git_dir = fs::canonicalize(checkout.join(git_dir)).ok()?;
        let common = path_in(&git_dir.join("commondir"), "")?;
        let common = fs::canonicalize(git_dir.join(common)).ok()?;
        if git_dir.parent()? != common.join("worktrees") {
            return None;
        }
        let registered = path_in(&git_dir.join("gitdir"), "");
        let registered = registered.and_then(|it| fs::canonicalize(git_dir.join(it)).ok());
        Some(Self {
            registered: registered.filter(|it| it.is_file()),
            git_dir,
            common,
        })
    }

    /// The main checkout, or the bare repository in its place.
    pub fn main(&self) -> &Path {
        let checkout = self
            .common
            .parent()
            .filter(|_| self.common.ends_with(".git"));
        checkout.unwrap_or(&self.common)
    }

    /// Whether the repository has it at this place, and not at another or at one that is gone.
    pub fn is_registered_at(&self, checkout: &Path) -> bool {
        self.registered.is_some() && self.registered == fs::canonicalize(checkout.join(".git")).ok()
    }
}

/// The path in a file, after what stands before it. Like git, up to the end of the line and with every space in it.
fn path_in(file: &Path, prefix: &str) -> Option<PathBuf> {
    let text = bytes(file)?;
    let mut path = text.strip_prefix(prefix.as_bytes())?;
    while let [rest @ .., b'\n' | b'\r'] = path {
        path = rest;
    }
    (!path.is_empty()).then(|| path_of(path))
}

#[cfg(unix)]
fn path_of(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::OsStr::from_bytes(bytes).into()
}

/// Git writes UTF-8 there. Anything else is a path to nothing, and still one.
#[cfg(not(unix))]
fn path_of(bytes: &[u8]) -> PathBuf {
    String::from_utf8_lossy(bytes).into_owned().into()
}

/// Of a short file, as git reads it: nothing says that it is UTF-8. A pipe in its place would never end.
pub fn bytes(path: &Path) -> Option<Vec<u8>> {
    const LONGEST: u64 = 64 << 10;
    let mut bytes = Vec::new();
    let file = files::open(path).ok()?;
    file.take(LONGEST).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Whether git has this file in its index, so that a clone brings it. No outside of any repository, and where there is no git. An
/// error is what git says when it can't tell.
pub fn tracks(file: &Path) -> Result<bool, String> {
    /// An agent can put a pipe in the place of what git reads.
    const LIMIT: Duration = Duration::from_secs(5);
    let (Some(directory), Some(name)) = (file.parent(), file.file_name()) else {
        return Ok(false);
    };
    if !directory.ancestors().any(may_be_repository) {
        return Ok(false);
    }
    let mut git = Command::new("git");
    for (variable, _) in std::env::vars_os() {
        if variable.to_string_lossy().starts_with("GIT_") {
            git.env_remove(variable);
        }
    }
    // What a repository's settings would have it run.
    git.env("GIT_NO_LAZY_FETCH", "1")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"])
        .arg(directory);
    // Where the case of a name doesn't count, another one is the same file.
    let name = format!(":(icase){}", name.to_string_lossy());
    git.args(["ls-files", "--cached", "-z", "--"]).arg(name);
    git.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut git = match git.spawn() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        started => started.map_err(|error| error.to_string())?,
    };
    let until = Instant::now() + LIMIT;
    while git.try_wait().map_err(|it| it.to_string())?.is_none() {
        if Instant::now() > until {
            let _ = git.kill();
            let _ = git.wait();
            return Err("it doesn't answer".to_owned());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let said = git.wait_with_output().map_err(|it| it.to_string())?;
    match said.status.success() {
        true => Ok(!said.stdout.is_empty()),
        false => {
            let why = String::from_utf8_lossy(&said.stderr);
            Err(why.lines().next().unwrap_or_default().to_owned())
        }
    }
}

/// Also one that is broken, of which git can't tell. A `.git` without any of the signs only holds the place of one, or is what
/// some program has left.
fn may_be_repository(directory: &Path) -> bool {
    let git = directory.join(".git");
    let signs = Signs::of(&git);
    git.is_file()
        || signs.has_head
        || signs.has_objects
        || signs.has_refs
        || Signs::of(directory).is_repository()
}
