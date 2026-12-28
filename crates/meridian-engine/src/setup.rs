//! What the user's own files say of a launch: whether they trust the directory, and what their settings open.

use crate::adapter::{for_cli, harness};
use crate::contract::LaunchRequest;
use crate::sandbox::UserSetup;
use std::io;
use std::path::PathBuf;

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
    let harness = harness(request.kind);
    let mut texts = Vec::new();
    let files = harness.setup_files(&request, &home, &variable);
    for file in &files {
        texts.push(match std::fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                let why = format!("can't read {}: {error}", file.display());
                return Err(io::Error::new(error.kind(), why));
            }
        });
    }
    harness.read_setup(&request, &texts).map_err(|why| {
        let shown: Vec<_> = files.iter().map(|it| it.display().to_string()).collect();
        let why = format!("{why}, in one of {}", shown.join(", "));
        io::Error::new(io::ErrorKind::InvalidData, why)
    })
}
