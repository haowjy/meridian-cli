//! What the person's own files say of a launch.

use crate::adapter::{for_cli, harness};
use crate::contract::{LaunchRequest, UserFiles};
use crate::platform::open_file;
use crate::policy::Policy;
use crate::resolve::plain_path;
use crate::{HOME_VARIABLE, same_variable};
use serde_json::Value;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

/// For [`LaunchRequest::policy_settings`], once the request has its policy and its other settings.
///
/// `environment` is all that the host will give the CLI, the home directory's variable too, less what the request adds. This
/// process may have another, and then other files would be read than the CLI reads. So it is never looked at.
///
/// An error is a reason not to launch.
pub fn policy_settings(
    request: &LaunchRequest,
    environment: &[(OsString, OsString)],
) -> io::Result<Option<Value>> {
    if request.policy == Policy::default() {
        return Ok(None);
    }
    /// A link may lead to a device that never ends.
    const LONGEST: u64 = 64 << 20;
    let request = for_cli(request);
    let mut variables = environment.iter().chain(&request.extra_env).rev();
    let home = variables.find(|(name, _)| same_variable(name, HOME_VARIABLE));
    let home = home.filter(|(_, value)| !value.is_empty());
    let no_home = || io::Error::other(format!("the CLI's environment has no {HOME_VARIABLE}"));
    let home = PathBuf::from(&home.ok_or_else(no_home)?.1);
    let read = |path: &Path| {
        let path =
            std::fs::canonicalize(path).map_or_else(|_| path.to_owned(), |it| plain_path(&it));
        let mut bytes = Vec::new();
        let read = open_file(&path).and_then(|file| file.take(LONGEST).read_to_end(&mut bytes));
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
    let files = UserFiles {
        home: &home,
        read: &read,
    };
    let settings = harness(request.kind).policy_settings(&request, &files);
    settings.map_err(|why| io::Error::new(ErrorKind::InvalidData, why))
}

fn is_nothing(error: &io::Error) -> bool {
    [ErrorKind::NotFound, ErrorKind::NotADirectory].contains(&error.kind())
}
