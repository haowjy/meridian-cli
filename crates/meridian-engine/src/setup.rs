//! What the person's own files say of a launch.

use crate::adapter::{for_cli, harness};
use crate::checkouts::UserFiles;
use crate::contract::{Harness, LaunchRequest};
use crate::platform::open_file;
use crate::policy::Policy;
use crate::resolve::plain_path;
use crate::{HOME_VARIABLE, same_variable};
use serde_json::Value;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

type ByFiles = fn(&dyn Harness, &LaunchRequest, &UserFiles) -> Result<Option<Value>, String>;

/// For [`LaunchRequest::policy_settings`], once the request has its policy and its other settings. An error is a reason not to launch.
pub fn policy_settings(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
) -> io::Result<Option<Value>> {
    if request.policy == Policy::default() {
        return Ok(None);
    }
    by_files(request, environment, |it, request, files| {
        it.policy_settings(request, files)
    })
}

/// For [`LaunchRequest::task_dir_settings`]. The request needs its kind, its system, the directory that the CLI starts in and `task_dir`. For a CLI that needs no settings to work there, no file is read.
///
/// `environment` is all that the host will give the CLI, the home directory's variable too, less what the request adds. This
/// process may have another, and then other files would be read than the CLI reads. So it is never looked at.
///
/// An error is no reason not to launch: the agent then isn't let into its `task_dir`, and the CLI does there what it does by itself.
pub fn task_dir_settings(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
) -> io::Result<Option<Value>> {
    by_files(request, environment, |it, request, files| {
        it.task_dir_settings(request, files)
    })
}

fn by_files(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
    read: ByFiles,
) -> io::Result<Option<Value>> {
    /// A link may lead to a device that never ends.
    const LONGEST: u64 = 64 << 20;
    let request = for_cli(request);
    let mut variables = environment.iter().chain(&request.extra_env).rev();
    let home = variables.find(|(name, _)| same_variable(name, HOME_VARIABLE));
    let home = home.filter(|(_, value)| !value.is_empty());
    let no_home = || io::Error::other(format!("the CLI's environment has no {HOME_VARIABLE}"));
    let home = PathBuf::from(&home.ok_or_else(no_home)?.1);
    let text = |path: &Path| {
        let mut bytes = Vec::new();
        let read = open_file(path).and_then(|file| file.take(LONGEST).read_to_end(&mut bytes));
        match read {
            Ok(_) if bytes.len() as u64 == LONGEST => {
                Err(format!("can't read {}: it is too long", path.display()))
            }
            Ok(_) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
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
        text: &text,
        names: &names,
        real: &real,
    };
    let settings = read(harness(request.kind), &request, &files);
    settings.map_err(|why| io::Error::new(ErrorKind::InvalidData, why))
}

fn is_nothing(error: &io::Error) -> bool {
    [ErrorKind::NotFound, ErrorKind::NotADirectory].contains(&error.kind())
}
