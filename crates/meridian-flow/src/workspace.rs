//! Managed per-chat workspace (`<home>/workspaces/<cwdKey>/`) and per-session runtime
//! directory (`<home>/sessions/<threadId>/`).
//!
//! Writes `system-prompt.md` and `mcp-config.json` into `<home>/sessions/<threadId>/`,
//! keeping `<home>/workspaces/<cwdKey>/` clean for future Space disk sync. Writes the `agy`
//! workspace isolation plugin (`.agents/plugins.json`, `.agy/plugin.json`, `.agy/hooks.json`)
//! into `root` only when `write_agy_plugin` is enabled (`HarnessKind::Acp` running `agy`).
//! Never writes Space documents, `CLAUDE.md`, `AGENTS.md`, or skill trees to disk.

use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde_json::json;

#[derive(Debug, Clone)]
pub struct PreparedWorkspace {
    pub root: PathBuf,
    pub session_dir: PathBuf,
    /// `None` when Flow sent an empty agent prompt.
    pub system_prompt_file: Option<PathBuf>,
    pub mcp_config: PathBuf,
}

pub fn prepare_workspace(
    home: &Path,
    cwd_key: &str,
    thread_id: &str,
    agent_prompt: &str,
    proxy_exe: &Path,
    daemon_ipc: &str,
    write_agy_plugin: bool,
) -> Result<PreparedWorkspace> {
    let cwd_rel = validate_relative_path(cwd_key).context("invalid cwdKey")?;
    let safe_thread_id = safe_path_segment(thread_id).context("invalid threadId")?;

    let root = home.join("workspaces").join(cwd_rel);
    fs::create_dir_all(&root)?;

    let session_dir = home.join("sessions").join(safe_thread_id);
    fs::create_dir_all(&session_dir)?;

    let system_prompt_file = session_dir.join("system-prompt.md");
    atomic_write(&system_prompt_file, agent_prompt.as_bytes())?;

    let mcp_config = session_dir.join("mcp-config.json");
    let config_json = json!({
        "mcpServers": {
            "flow": {
                "command": proxy_exe.to_string_lossy(),
                "args": [
                    "mcp-proxy",
                    "--thread",
                    safe_thread_id,
                    "--socket",
                    daemon_ipc
                ]
            }
        }
    });
    let serialized = serde_json::to_vec_pretty(&config_json)?;
    atomic_write(&mcp_config, &serialized)?;

    if write_agy_plugin {
        write_agy_isolation_plugin(&root, proxy_exe)?;
    }

    Ok(PreparedWorkspace {
        root,
        session_dir,
        system_prompt_file: (!agent_prompt.is_empty()).then_some(system_prompt_file),
        mcp_config,
    })
}

fn agy_hook_guard_command(proxy_exe: &Path) -> String {
    let exe = proxy_exe.to_string_lossy();
    #[cfg(windows)]
    {
        format!("\"{}\" hook-guard --harness agy", exe.replace('"', "\\\""))
    }
    #[cfg(not(windows))]
    {
        let escaped = exe.replace('\'', "'\\''");
        format!("exec '{escaped}' hook-guard --harness agy")
    }
}

fn write_agy_isolation_plugin(root: &Path, proxy_exe: &Path) -> Result<()> {
    let plugins_json = serde_json::to_vec(&json!({
        "entries": [{ "path": ".agy" }]
    }))?;
    atomic_write(&root.join(".agents").join("plugins.json"), &plugins_json)?;

    let plugin_json = serde_json::to_vec(&json!({
        "name": "flow-isolation",
        "version": "1.0.0",
        "description": "Flow tool isolation guard"
    }))?;
    atomic_write(&root.join(".agy").join("plugin.json"), &plugin_json)?;

    let hooks_json = serde_json::to_vec_pretty(&json!({
        "flow-isolation": {
            "PreToolUse": [
                {
                    "matcher": "*",
                    "hooks": [
                        {
                            "type": "command",
                            "command": agy_hook_guard_command(proxy_exe),
                            "timeout": 10
                        }
                    ]
                }
            ]
        }
    }))?;
    atomic_write(&root.join(".agy").join("hooks.json"), &hooks_json)?;
    Ok(())
}

/// Accepts a server-supplied id only when it names exactly one ordinary path component,
/// so joining it can neither climb out of its directory nor, on Windows, re-root the
/// path through a drive prefix (`C:x`).
pub fn safe_path_segment(raw: &str) -> Result<&str> {
    let mut components = Path::new(raw).components();
    let single = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(seg)), None) if seg == raw
    );
    ensure!(
        single && !raw.contains(['/', '\\', ':']) && !raw.starts_with('.'),
        "unsafe path segment: {raw:?}"
    );
    Ok(raw)
}

/// Accepts a relative path composed of 1+ `Component::Normal` segments separated by `/`.
/// Rejects empty paths, `.`, `..`, leading/trailing `/`, empty segments (`a//b`),
/// backslashes, and Windows drive prefixes (`C:x`) on all platforms.
fn validate_relative_path(raw: &str) -> Result<PathBuf> {
    ensure!(
        !raw.is_empty() && !raw.contains(['\\', ':']),
        "unsafe relative path: {raw:?}"
    );
    let mut clean = PathBuf::new();
    for seg in raw.split('/') {
        let mut components = Path::new(seg).components();
        let normal = matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(c)), None) if c == seg
        );
        ensure!(
            normal && !seg.is_empty() && seg != "." && seg != "..",
            "unsafe relative path: {raw:?}"
        );
        clean.push(seg);
    }
    ensure!(!clean.as_os_str().is_empty(), "empty relative path");
    Ok(clean)
}

pub fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().context("missing parent directory")?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        uuid::Uuid::new_v4()
    ));
    let write_res = (|| -> Result<()> {
        let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        file.write_all(contents)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_clean_workspace_and_session_files_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let ws = prepare_workspace(
            dir.path(),
            "novel/thr_1",
            "thr_1",
            "You are a helpful editor.",
            Path::new("/usr/local/bin/meridian-flow"),
            "/tmp/flow-mcp.sock",
            false,
        )
        .unwrap();

        assert_eq!(ws.root, dir.path().join("workspaces/novel/thr_1"));
        assert_eq!(ws.session_dir, dir.path().join("sessions/thr_1"));
        assert_eq!(
            ws.system_prompt_file,
            Some(dir.path().join("sessions/thr_1/system-prompt.md"))
        );
        assert_eq!(
            ws.mcp_config,
            dir.path().join("sessions/thr_1/mcp-config.json")
        );

        // Workspace root must remain completely clean when write_agy_plugin is false.
        assert!(ws.root.is_dir());
        assert_eq!(fs::read_dir(&ws.root).unwrap().count(), 0);
        assert!(!ws.root.join("CLAUDE.md").exists());
        assert!(!ws.root.join("AGENTS.md").exists());
        assert!(!ws.root.join(".claude").exists());
        assert!(!ws.root.join(".agents").exists());
        assert!(!ws.root.join(".agy").exists());

        assert_eq!(
            fs::read_to_string(ws.system_prompt_file.as_ref().unwrap()).unwrap(),
            "You are a helpful editor."
        );
        let mcp: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&ws.mcp_config).unwrap()).unwrap();
        assert_eq!(
            mcp["mcpServers"]["flow"]["command"],
            "/usr/local/bin/meridian-flow"
        );
        assert_eq!(
            mcp["mcpServers"]["flow"]["args"],
            json!([
                "mcp-proxy",
                "--thread",
                "thr_1",
                "--socket",
                "/tmp/flow-mcp.sock"
            ])
        );

        // Re-prepare updates system-prompt.md atomically while keeping root clean.
        prepare_workspace(
            dir.path(),
            "novel/thr_1",
            "thr_1",
            "Updated editor persona.",
            Path::new("/usr/local/bin/meridian-flow"),
            "/tmp/flow-mcp.sock",
            false,
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(ws.system_prompt_file.as_ref().unwrap()).unwrap(),
            "Updated editor persona."
        );
        assert_eq!(fs::read_dir(&ws.root).unwrap().count(), 0);
    }

    #[test]
    fn writes_agy_isolation_plugin_only_when_requested() {
        let dir = tempfile::tempdir().unwrap();
        let ws = prepare_workspace(
            dir.path(),
            "novel/thr_acp",
            "thr_acp",
            "ACP prompt v1",
            Path::new("/usr/local/bin/meridian-flow"),
            "/tmp/flow-mcp.sock",
            true,
        )
        .unwrap();

        assert!(!ws.root.join("CLAUDE.md").exists());
        assert!(!ws.root.join("AGENTS.md").exists());
        assert!(!ws.root.join(".claude").exists());
        assert!(!ws.root.join(".agents/skills").exists());
        assert!(
            !ws.root.join(".agents/mcp_config.json").exists(),
            "ACP MCP servers are injected inline via session/new.mcpServers, not .agents/mcp_config.json"
        );
        assert_eq!(
            fs::read_to_string(ws.system_prompt_file.as_ref().unwrap()).unwrap(),
            "ACP prompt v1"
        );

        let plugins: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(ws.root.join(".agents/plugins.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(plugins, json!({ "entries": [{ "path": ".agy" }] }));

        let plugin: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(ws.root.join(".agy/plugin.json")).unwrap())
                .unwrap();
        assert_eq!(
            plugin,
            json!({
                "name": "flow-isolation",
                "version": "1.0.0",
                "description": "Flow tool isolation guard"
            })
        );

        let hooks: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(ws.root.join(".agy/hooks.json")).unwrap())
                .unwrap();
        let entry = &hooks["flow-isolation"]["PreToolUse"][0];
        assert_eq!(entry["matcher"], "*");
        assert_eq!(entry["hooks"][0]["type"], "command");
        assert_eq!(entry["hooks"][0]["timeout"], 10);
        #[cfg(not(windows))]
        assert_eq!(
            entry["hooks"][0]["command"],
            "exec '/usr/local/bin/meridian-flow' hook-guard --harness agy"
        );
        #[cfg(windows)]
        assert_eq!(
            entry["hooks"][0]["command"],
            "\"/usr/local/bin/meridian-flow\" hook-guard --harness agy"
        );
    }

    #[test]
    fn rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        for bad_cwd in [
            "",
            ".",
            "..",
            "../escape",
            "novel/../escape",
            "novel/./thr_1",
            "/novel/thr_1",
            "novel/",
            "novel//thr_1",
            "novel\\thr_1",
            "C:x",
            "C:/novel",
        ] {
            assert!(
                prepare_workspace(
                    dir.path(),
                    bad_cwd,
                    "thr_1",
                    "prompt",
                    Path::new("meridian-flow"),
                    "/tmp/s.sock",
                    false,
                )
                .is_err(),
                "cwdKey {bad_cwd:?} must be rejected"
            );
        }
        for bad_thread in [".", "..", "", "a/b", "a\\b", "C:x", ".hidden"] {
            assert!(
                safe_path_segment(bad_thread).is_err(),
                "{bad_thread:?} must be rejected"
            );
            assert!(
                prepare_workspace(
                    dir.path(),
                    "novel/ok",
                    bad_thread,
                    "prompt",
                    Path::new("meridian-flow"),
                    "/tmp/s.sock",
                    false,
                )
                .is_err(),
                "threadId {bad_thread:?} must be rejected"
            );
        }
        assert!(safe_path_segment("turn_01HXYZ-abc").is_ok());
    }

    #[test]
    fn quotes_agy_hook_guard_command_safely() {
        let path = Path::new("/Users/o'reilly/My Apps/meridian-flow");
        let cmd = agy_hook_guard_command(path);
        #[cfg(not(windows))]
        assert_eq!(
            cmd,
            "exec '/Users/o'\\''reilly/My Apps/meridian-flow' hook-guard --harness agy"
        );
        #[cfg(windows)]
        assert_eq!(
            cmd,
            "\"/Users/o'reilly/My Apps/meridian-flow\" hook-guard --harness agy"
        );
    }
}
