//! What an agent is held to, as the daemon leaves it in a file of the thread's: for the shim or the chat's client, which start the CLI
//! by it, and for the hook that the CLI runs before each call.

use crate::files;
use crate::transport::error;
use meridian_engine::adapter::{Policy, PolicyHook};
use meridian_engine::plain_path;
use std::io;
use std::path::Path;

/// One that can't be read is an error, and never an agent that is held to nothing.
pub fn read_policy(path: &Path) -> io::Result<Policy> {
    policy_in(files::read(path), path)
}

/// Of what was read from there.
pub fn policy_in(text: io::Result<String>, path: &Path) -> io::Result<Policy> {
    let policy = text.and_then(|it| Ok(serde_json::from_str(&it)?));
    policy.map_err(|why| {
        let problem = format!(
            "what the agent is held to can't be read from {}: {why}",
            path.display()
        );
        error(io::ErrorKind::InvalidData, problem)
    })
}

/// `program` is this one, as the CLI is to run it.
pub fn policy_hook(program: &Path, file: &Path) -> io::Result<PolicyHook> {
    let text = |path: &Path| {
        let path = plain_path(path).into_os_string().into_string();
        path.map_err(|_| error(io::ErrorKind::InvalidData, "a path isn't UTF-8"))
    };
    Ok(PolicyHook {
        program: text(program)?,
        file: text(file)?,
    })
}
