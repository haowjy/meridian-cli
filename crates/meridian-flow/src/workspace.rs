//! Managed per-chat workspace (`<home>/workspaces/<cwdKey>/`).
//!
//! Writes only `CLAUDE.md`, `.claude/skills/<slug>/SKILL.md` (+ skill files),
//! and `mcp-config.json` pointing to `meridian-flow mcp-proxy`. Never writes
//! Space documents to disk.

use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use crate::protocol::SkillBundle;

#[derive(Debug, Clone)]
pub struct PreparedWorkspace {
    pub root: PathBuf,
    pub claude_md: PathBuf,
    pub mcp_config: PathBuf,
}

pub fn prepare_workspace(
    home: &Path,
    cwd_key: &str,
    thread_id: &str,
    agent_prompt: &str,
    skills: &[SkillBundle],
    proxy_exe: &Path,
    daemon_ipc: &str,
) -> Result<PreparedWorkspace> {
    let cwd_key = safe_path_segment(cwd_key).context("invalid cwdKey")?;
    let root = home.join("workspaces").join(cwd_key);
    fs::create_dir_all(&root)?;

    let claude_md = root.join("CLAUDE.md");
    atomic_write(&claude_md, agent_prompt.as_bytes())?;

    let skills_root = root.join(".claude").join("skills");
    fs::create_dir_all(&skills_root)?;
    for skill in skills {
        let slug = safe_path_segment(&skill.slug).context("invalid skill slug")?;
        let skill_dir = skills_root.join(slug);
        fs::create_dir_all(&skill_dir)?;
        atomic_write(&skill_dir.join("SKILL.md"), skill.content.as_bytes())?;
        if let Some(files) = &skill.files {
            for f in files {
                let rel = validate_relative_path(&f.path)?;
                let dest = skill_dir.join(rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                atomic_write(&dest, f.content.as_bytes())?;
            }
        }
    }

    let mcp_config = root.join("mcp-config.json");
    let config_json = json!({
        "mcpServers": {
            "flow": {
                "command": proxy_exe.to_string_lossy(),
                "args": [
                    "mcp-proxy",
                    "--thread",
                    thread_id,
                    "--socket",
                    daemon_ipc
                ]
            }
        }
    });
    let serialized = serde_json::to_vec_pretty(&config_json)?;
    atomic_write(&mcp_config, &serialized)?;

    Ok(PreparedWorkspace {
        root,
        claude_md,
        mcp_config,
    })
}

/// Accepts a server-supplied id only when it names exactly one ordinary path component,
/// so joining it can neither climb out of its directory nor, on Windows, re-root the
/// path through a drive prefix (`C:x`) or a reserved device name.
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

fn validate_relative_path(raw: &str) -> Result<PathBuf> {
    let path = Path::new(raw);
    ensure!(
        !path.is_absolute(),
        "skill file path must be relative: {raw}"
    );
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            _ => anyhow::bail!("unsafe skill file path: {raw}"),
        }
    }
    ensure!(!clean.as_os_str().is_empty(), "empty skill file path");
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
    {
        let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        file.write_all(contents)?;
        file.flush()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SkillFile;

    #[test]
    fn prepares_workspace_files_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let ws = prepare_workspace(
            dir.path(),
            "cwd_123",
            "thr_1",
            "You are a helpful editor.",
            &[SkillBundle {
                slug: "style".into(),
                name: "Style".into(),
                content: "# Style guide".into(),
                files: Some(vec![SkillFile {
                    path: "sub/rules.md".into(),
                    content: "Keep it crisp.".into(),
                }]),
            }],
            Path::new("/usr/local/bin/meridian-flow"),
            "/tmp/flow-mcp.sock",
        )
        .unwrap();

        assert_eq!(
            fs::read_to_string(&ws.claude_md).unwrap(),
            "You are a helpful editor."
        );
        assert_eq!(
            fs::read_to_string(ws.root.join(".claude/skills/style/SKILL.md")).unwrap(),
            "# Style guide"
        );
        assert_eq!(
            fs::read_to_string(ws.root.join(".claude/skills/style/sub/rules.md")).unwrap(),
            "Keep it crisp."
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
    }

    #[test]
    fn rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            prepare_workspace(
                dir.path(),
                "../escape",
                "thr_1",
                "prompt",
                &[],
                Path::new("meridian-flow"),
                "/tmp/s.sock",
            )
            .is_err()
        );
        for bad in [".", "..", "", "a/b", "a\\b", "C:x", ".hidden"] {
            assert!(safe_path_segment(bad).is_err(), "{bad:?} must be rejected");
        }
        assert!(safe_path_segment("turn_01HXYZ-abc").is_ok());
        assert!(
            prepare_workspace(
                dir.path(),
                "ok",
                "thr_1",
                "prompt",
                &[SkillBundle {
                    slug: "s".into(),
                    name: "s".into(),
                    content: "c".into(),
                    files: Some(vec![SkillFile {
                        path: "../escape.md".into(),
                        content: "bad".into(),
                    }]),
                }],
                Path::new("meridian-flow"),
                "/tmp/s.sock",
            )
            .is_err()
        );
    }
}
