//! What the user's own files say of a launch: whether they trust the directory, and what their settings open.

use crate::adapter::{for_cli, harness};
use crate::contract::{LaunchRequest, UserFiles};
use crate::resolve::plain_path;
use crate::sandbox::UserSetup;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

/// For [`LaunchRequest::user`], and to tell the user before a launch. The request needs its kind, its account
/// directory and the directory that the CLI starts in, which is the root of the project: Claude and Codex keep the trust
/// by that. The CLI's other files are looked for in this process's environment, which the CLI is to get too.
///
/// An error where a file is there and can't be read: then the CLI may take it otherwise.
pub fn read_user_setup(request: &LaunchRequest) -> io::Result<UserSetup> {
    let request = for_cli(request);
    let no_home = || io::Error::other("the user's home directory isn't known");
    let home = std::env::home_dir().ok_or_else(no_home)?;
    let variable = |name: &str| {
        let given = request.extra_env.iter().rev().find(|(it, _)| it == name);
        let value = given
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var_os(name));
        value.filter(|it| !it.is_empty()).map(PathBuf::from)
    };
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
