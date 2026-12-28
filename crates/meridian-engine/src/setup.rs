//! What the user's own files say of a launch: whether they trust the directory, and what their settings open.

use crate::adapter::{for_cli, harness};
use crate::contract::{LaunchRequest, UserFiles};
use crate::resolve::plain_path;
use crate::sandbox::UserSetup;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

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
    const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let request = for_cli(request);
    let variable = |name: &str| {
        let mut all = environment.iter().chain(&request.extra_env).rev();
        let (_, value) = all.find(|(it, _)| it == name)?;
        (!value.is_empty()).then(|| PathBuf::from(value))
    };
    let no_home = || io::Error::other(format!("the CLI's environment has no {HOME}"));
    let home = variable(HOME).ok_or_else(no_home)?;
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
