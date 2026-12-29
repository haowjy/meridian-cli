//! What the user's own files say of a launch: whether they trust the directory, and what their settings open.

use crate::adapter::{for_cli, harness};
use crate::contract::{HarnessKind, LaunchRequest, UserFiles, UsersPlace};
use crate::resolve::plain_path;
use crate::sandbox::UserSetup;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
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

fn variable(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
    name: &str,
) -> Option<PathBuf> {
    let mut all = environment.iter().chain(&request.extra_env).rev();
    let (_, value) = all.find(|(it, _)| it == name)?;
    (!value.is_empty()).then(|| PathBuf::from(value))
}

fn home(request: &LaunchRequest, environment: &[(OsString, OsString)]) -> io::Result<PathBuf> {
    const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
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

/// For [`LaunchRequest::user`], and to tell the user before a launch. The request needs its kind, its account
/// directory and the directory that the CLI starts in, which is the root of the project: Claude and Codex keep the trust
/// by that.
///
/// `environment` is all that the host will give the CLI, the home directory's variable too, less what the request adds. This
/// process may have another, and then other files would be read than the CLI reads. So it is never looked at.
///
/// An error where a file is there and can't be read: then the CLI may take it otherwise.
pub fn read_user_setup(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
) -> io::Result<UserSetup> {
    let request = for_cli(request);
    let variable = |name: &str| variable(&request, environment, name);
    let home = home(&request, environment)?;
    let text = |path: &Path| match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        // A directory there may be the stand-in of another launch.
        Err(error) if [ErrorKind::NotFound, ErrorKind::IsADirectory].contains(&error.kind()) => {
            Ok(String::new())
        }
        Err(error) => Err(format!("can't read {}: {error}", path.display())),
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
            Err(error)
                if [ErrorKind::NotFound, ErrorKind::NotADirectory].contains(&error.kind()) =>
            {
                Ok(Vec::new())
            }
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
