//! What the user's own files say of a launch: whether they trust the directory, what their settings open, and what a CLI that
//! loads none of them has to get from us.

use crate::adapter::{for_cli, harness};
use crate::contract::{LaunchRequest, UserFiles};
use crate::platform::open_file;
use crate::resolve::plain_path;
use crate::sandbox::UserSetup;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

/// For [`LaunchRequest::user`], and to tell the user before a launch. The request needs its kind, its account directory, its
/// policy with the ledger, and the directory that the CLI starts in, which is the root of the project: Claude and Codex keep
/// the trust by that.
///
/// `environment` is all that the host will give the CLI, the home directory's variable too, less what the request adds. This
/// process may have another, and then other files would be read than the CLI reads. So it is never looked at.
///
/// An error where a file is there and can't be read: then the CLI may take it otherwise.
pub fn read_user_setup(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
) -> io::Result<UserSetup> {
    /// Claude's own state has megabytes. A link may lead to a device that never ends.
    const LONGEST: u64 = 64 << 20;
    const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if request.sandbox.is_some() && request.ledger.as_os_str().is_empty() {
        // Nothing may be shown of what is in the ledger, and everything is in a directory without a name.
        return Err(io::Error::other("the request has a policy and no ledger"));
    }
    let request = for_cli(request);
    let variable = |name: &str| {
        let mut all = environment.iter().chain(&request.extra_env).rev();
        // Windows has `Path` and finds it as `PATH`.
        let (_, value) = all.find(|(it, _)| match cfg!(windows) {
            true => it.eq_ignore_ascii_case(name),
            false => it == name,
        })?;
        (!value.is_empty()).then(|| PathBuf::from(value))
    };
    let no_home = || io::Error::other(format!("the CLI's environment has no {HOME}"));
    let home = variable(HOME).ok_or_else(no_home)?;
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
