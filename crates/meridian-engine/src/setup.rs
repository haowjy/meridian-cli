//! What the user's own files say of a launch: whether they trust the directory, what their settings open, and what a CLI that
//! loads none of them has to get from us.

use crate::adapter::{for_cli, harness};
use crate::contract::{HarnessKind, LaunchRequest, UserFiles, UsersPlace};
use crate::platform::open_file;
use crate::resolve::plain_path;
use crate::sandbox::UserSetup;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

/// What the user's own shell and git run or obey.
const OF_THE_SHELL: [UsersPlace; 11] = [
    (".bashrc", None),
    (".bash_profile", None),
    (".profile", None),
    (".bash_login", None),
    (".zshenv", Some(("ZDOTDIR", ".zshenv"))),
    (".zprofile", Some(("ZDOTDIR", ".zprofile"))),
    (".zshrc", Some(("ZDOTDIR", ".zshrc"))),
    (".zlogin", Some(("ZDOTDIR", ".zlogin"))),
    (".gitconfig", Some(("GIT_CONFIG_GLOBAL", ""))),
    (".config/git", Some(("XDG_CONFIG_HOME", "git"))),
    (".config/fish", Some(("XDG_CONFIG_HOME", "fish"))),
];

pub(crate) const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// Windows has `Path` and finds it as `PATH`.
pub(crate) fn is_variable(name: impl AsRef<OsStr>, wanted: &str) -> bool {
    match cfg!(windows) {
        true => name.as_ref().eq_ignore_ascii_case(wanted),
        false => name.as_ref() == wanted,
    }
}

fn variable(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
    name: &str,
) -> Option<PathBuf> {
    let mut all = environment.iter().chain(&request.extra_env).rev();
    let (_, value) = all.find(|(it, _)| is_variable(it, name))?;
    (!value.is_empty()).then(|| PathBuf::from(value))
}

fn home(request: &LaunchRequest, environment: &[(OsString, OsString)]) -> io::Result<PathBuf> {
    let no_home = || io::Error::other(format!("the CLI's environment has no {HOME}"));
    variable(request, environment, HOME).ok_or_else(no_home)
}

/// Where all the CLIs, the user's shell and git keep what decides about everything they do, by the environment of this
/// launch: the real path, whether anything is there or not. An agent that can write in one of these, or in a
/// directory around one, gets out of every sandbox.
pub fn users_places(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
) -> io::Result<Vec<PathBuf>> {
    let home = home(request, environment)?;
    let of_clis = HarnessKind::ALL.iter();
    let of_clis = of_clis.flat_map(|it| harness(*it).users_places());
    let mut places: Vec<PathBuf> = request.account_dir.iter().cloned().collect();
    for (below_home, moved) in of_clis.chain(&OF_THE_SHELL) {
        places.push(home.join(below_home));
        let Some((name, below)) = moved else { continue };
        let Some(moved) = variable(request, environment, name) else {
            continue;
        };
        // Joined with nothing it would end in a slash, and a file has nothing below it.
        places.push(if below.is_empty() {
            moved
        } else {
            moved.join(below)
        });
    }
    Ok(places.iter().map(|it| real(it, 40)).collect())
}

/// Where that is, or would be made: through every link on the way, though what it leads to isn't there.
fn real(path: &Path, links: u8) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return path.to_owned();
    };
    let directory = real(directory, links);
    let path = directory.join(name);
    match std::fs::read_link(&path) {
        Ok(target) if links > 0 => real(&directory.join(target), links - 1),
        _ => path,
    }
}

/// For [`LaunchRequest::user`], and to tell the user before a launch. The request needs its kind, its account directory, its
/// [`crate::sandbox::Sandbox`], and the directory that the CLI starts in, which is the root of the project: Claude and Codex keep
/// the trust by that.
///
/// `environment` is all that the host will give the CLI, the home directory's variable too, less what the request adds. This
/// process may have another, and then other files would be read than the CLI reads. So it is never looked at.
///
/// An error where a file is there and can't be read, since the CLI may take it otherwise, and where something of theirs has the name of
/// [`crate::sandbox::Sandbox::server`]. Under a policy there is no launch then. Without one the CLI starts all the same, with no
/// [`LaunchRequest::user`], and its agent isn't let into its `task_dir`.
pub fn read_user_setup(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
) -> io::Result<UserSetup> {
    /// Claude's own state has megabytes. A link may lead to a device that never ends.
    const LONGEST: u64 = 64 << 20;
    let request = for_cli(request);
    if let Some(sandbox) = &request.sandbox {
        // Nothing may be shown of what it closes.
        sandbox.check(request.system).map_err(io::Error::other)?;
    }
    let variable = |name: &str| variable(&request, environment, name);
    let home = home(&request, environment)?;
    let text = |path: &Path| {
        let mut bytes = Vec::new();
        let read = open_file(path).and_then(|file| file.take(LONGEST).read_to_end(&mut bytes));
        match read {
            Ok(_) if bytes.len() as u64 == LONGEST => {
                Err(format!("can't read {}: it is too long", path.display()))
            }
            Ok(_) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            // A directory there may be the stand-in of another launch.
            Err(error) if is_nothing(&error) || error.kind() == ErrorKind::IsADirectory => {
                Ok(String::new())
            }
            // A path to nothing has no real one, so a link may still be in it.
            Err(_) if matches!(path.try_exists(), Ok(false)) => Ok(String::new()),
            Err(error) => Err(format!("can't read {}: {error}", path.display())),
        }
    };
    let names = |path: &Path| {
        let read = std::fs::read_dir(path).and_then(|entries| {
            let mut names: Vec<_> = entries
                .map(|it| Ok(it?.path()))
                .collect::<io::Result<_>>()?;
            names.sort();
            Ok(names)
        });
        match read {
            Err(error) if is_nothing(&error) => Ok(Vec::new()),
            read => read.map_err(|error| format!("can't read {}: {error}", path.display())),
        }
    };
    let real = |path: &Path| std::fs::canonicalize(path).map_or(path.into(), |it| plain_path(&it));
    let files = UserFiles {
        home: &home,
        variable: &variable,
        text: &text,
        names: &names,
        real: &real,
    };
    let setup = harness(request.kind).read_setup(&request, &files);
    setup.map_err(|why| io::Error::new(ErrorKind::InvalidData, why))
}

fn is_nothing(error: &io::Error) -> bool {
    [ErrorKind::NotFound, ErrorKind::NotADirectory].contains(&error.kind())
}
