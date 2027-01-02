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

#[cfg(test)]
mod tests {
    use super::policy_hook;
    use crate::transport::hash;
    use meridian_engine::adapter::{HarnessKind, LaunchRequest, Policy, SessionMode, plan_launch};
    use std::path::{Path, PathBuf};

    /// Codex trusts Meridian's hook by the SHA-256 of compact JSON with sorted keys; `serde_json/preserve_order`
    /// must not change that hash.
    #[test]
    fn codex_hook_hash_uses_sorted_json_keys() {
        let mut policy = Policy::default();
        policy.denied_commands.push("git push *".to_owned());
        let hook = policy_hook(Path::new("/bin/meridian"), Path::new("/tmp/policy.json")).unwrap();
        let mut request = LaunchRequest::new(
            HarnessKind::Codex,
            SessionMode::Fresh,
            PathBuf::from("/tmp"),
        );
        request.policy = policy;
        request.policy_hook = Some(hook);
        let plan = plan_launch(&request).unwrap();
        let hooks = plan
            .args
            .iter()
            .filter_map(|it| it.to_str())
            .find_map(|it| it.strip_prefix("hooks.PreToolUse="))
            .expect("Codex gets hooks.PreToolUse when a command is denied");
        let parsed: toml::Value = toml::from_str(&format!("v = {hooks}")).unwrap();
        let entry = &parsed["v"][0];
        let matcher = serde_json::to_string(entry["matcher"].as_str().unwrap()).unwrap();
        let handler = &entry["hooks"][0];
        let command = serde_json::to_string(handler["command"].as_str().unwrap()).unwrap();
        let timeout = handler["timeout"].as_integer().unwrap();
        let state = plan
            .args
            .iter()
            .filter_map(|it| it.to_str())
            .find(|it| it.starts_with("hooks.state="))
            .expect("Codex gets hooks.state when a command is denied");
        let sorted = format!(
            r#"{{"event_name":"pre_tool_use","hooks":[{{"async":false,"command":{command},"timeout":{timeout},"type":"command"}}],"matcher":{matcher}}}"#
        );
        let expected = format!("sha256:{}", hash(sorted));
        assert!(state.contains(&expected), "expected {expected} in {state}");
    }
}
