//! Managed per-chat workspace (`<home>/workspaces/<cwdKey>/`).
//!
//! Writes `CLAUDE.md`, `.claude/skills/<slug>/SKILL.md`, `mcp-config.json` (for Claude),
//! `AGENTS.md`, `.agents/skills/<slug>/SKILL.md` (for ACP; MCP servers are injected
//! inline via ACP `session/new.mcpServers`), and the `agy` workspace plugin
//! (`.agents/plugins.json`, `.agy/plugin.json`, `.agy/hooks.json`) that registers the
//! `PreToolUse` `hook-guard`. Never writes Space documents to disk.

use std::{
    collections::HashSet,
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
    let cwd_rel = validate_relative_path(cwd_key).context("invalid cwdKey")?;
    // Validate every skill slug and relative file path before touching disk.
    let mut validated_skills = Vec::with_capacity(skills.len());
    for skill in skills {
        let slug = safe_path_segment(&skill.slug).context("invalid skill slug")?;
        let mut files = Vec::new();
        if let Some(raw_files) = &skill.files {
            for f in raw_files {
                let rel = validate_relative_path(&f.path).context("invalid skill file path")?;
                files.push((rel, f.content.as_bytes()));
            }
        }
        validated_skills.push((slug, skill.content.as_bytes(), files));
    }

    let root = home.join("workspaces").join(cwd_rel);
    fs::create_dir_all(&root)?;

    let claude_md = root.join("CLAUDE.md");
    atomic_write(&claude_md, agent_prompt.as_bytes())?;
    let agents_md = root.join("AGENTS.md");
    atomic_write(&agents_md, agent_prompt.as_bytes())?;

    sync_skills_dir(&root.join(".claude").join("skills"), &validated_skills)?;
    sync_skills_dir(&root.join(".agents").join("skills"), &validated_skills)?;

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

    write_agy_isolation_plugin(&root, proxy_exe)?;

    Ok(PreparedWorkspace { root, mcp_config })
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

type ValidatedSkill<'a> = (&'a str, &'a [u8], Vec<(PathBuf, &'a [u8])>);

fn sync_skills_dir(skills_root: &Path, validated_skills: &[ValidatedSkill<'_>]) -> Result<()> {
    fs::create_dir_all(skills_root)?;
    let mut expected_slugs = HashSet::with_capacity(validated_skills.len());
    for (slug, content, files) in validated_skills {
        expected_slugs.insert((*slug).to_owned());
        let skill_dir = skills_root.join(slug);
        fs::create_dir_all(&skill_dir)?;

        let mut expected_files = HashSet::with_capacity(files.len() + 1);
        let skill_md = skill_dir.join("SKILL.md");
        atomic_write(&skill_md, content)?;
        expected_files.insert(PathBuf::from("SKILL.md"));

        for (rel, bytes) in files {
            let dest = skill_dir.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            atomic_write(&dest, bytes)?;
            expected_files.insert(rel.clone());
        }
        prune_stale_files(&skill_dir, Path::new(""), &expected_files)?;
    }

    for entry in fs::read_dir(skills_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let keep = name
            .to_str()
            .is_some_and(|slug| expected_slugs.contains(slug));
        if !keep {
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
    }
    Ok(())
}

fn prune_stale_files(
    dir: &Path,
    rel_prefix: &Path,
    expected_files: &HashSet<PathBuf>,
) -> Result<bool> {
    let mut has_expected = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let rel = rel_prefix.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            if prune_stale_files(&path, &rel, expected_files)? {
                has_expected = true;
            } else {
                fs::remove_dir_all(&path)?;
            }
        } else if expected_files.contains(&rel) {
            has_expected = true;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(has_expected)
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
    use crate::protocol::SkillFile;

    #[test]
    fn prepares_workspace_files_atomically_with_multi_segment_cwd_key() {
        let dir = tempfile::tempdir().unwrap();
        let ws = prepare_workspace(
            dir.path(),
            "novel/thr_1",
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

        assert_eq!(ws.root, dir.path().join("workspaces/novel/thr_1"));
        assert_eq!(
            fs::read_to_string(ws.root.join("CLAUDE.md")).unwrap(),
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
    fn prunes_stale_skills_and_files_on_reprepare() {
        let dir = tempfile::tempdir().unwrap();
        let ws = prepare_workspace(
            dir.path(),
            "novel/thr_1",
            "thr_1",
            "Prompt v1",
            &[
                SkillBundle {
                    slug: "keep".into(),
                    name: "Keep".into(),
                    content: "v1".into(),
                    files: Some(vec![
                        SkillFile {
                            path: "a.md".into(),
                            content: "keep-me".into(),
                        },
                        SkillFile {
                            path: "old/drop.md".into(),
                            content: "stale".into(),
                        },
                    ]),
                },
                SkillBundle {
                    slug: "removed".into(),
                    name: "Removed".into(),
                    content: "gone".into(),
                    files: None,
                },
            ],
            Path::new("meridian-flow"),
            "/tmp/s.sock",
        )
        .unwrap();
        assert!(ws.root.join(".claude/skills/removed/SKILL.md").exists());
        assert!(ws.root.join(".claude/skills/keep/old/drop.md").exists());

        prepare_workspace(
            dir.path(),
            "novel/thr_1",
            "thr_1",
            "Prompt v2",
            &[SkillBundle {
                slug: "keep".into(),
                name: "Keep".into(),
                content: "v2".into(),
                files: Some(vec![SkillFile {
                    path: "a.md".into(),
                    content: "updated".into(),
                }]),
            }],
            Path::new("meridian-flow"),
            "/tmp/s.sock",
        )
        .unwrap();

        assert!(!ws.root.join(".claude/skills/removed").exists());
        assert!(!ws.root.join(".claude/skills/keep/old").exists());
        assert_eq!(
            fs::read_to_string(ws.root.join(".claude/skills/keep/SKILL.md")).unwrap(),
            "v2"
        );
        assert_eq!(
            fs::read_to_string(ws.root.join(".claude/skills/keep/a.md")).unwrap(),
            "updated"
        );
    }

    #[test]
    fn renders_and_prunes_acp_workspace_layout() {
        let dir = tempfile::tempdir().unwrap();
        let ws = prepare_workspace(
            dir.path(),
            "novel/thr_acp",
            "thr_acp",
            "ACP prompt v1",
            &[
                SkillBundle {
                    slug: "keep".into(),
                    name: "Keep".into(),
                    content: "skill v1".into(),
                    files: Some(vec![
                        SkillFile {
                            path: "nested/a.md".into(),
                            content: "keep-me".into(),
                        },
                        SkillFile {
                            path: "old/drop.md".into(),
                            content: "stale".into(),
                        },
                    ]),
                },
                SkillBundle {
                    slug: "removed".into(),
                    name: "Removed".into(),
                    content: "gone".into(),
                    files: None,
                },
            ],
            Path::new("/usr/local/bin/meridian-flow"),
            "/tmp/flow-mcp.sock",
        )
        .unwrap();

        assert_eq!(
            fs::read_to_string(ws.root.join("AGENTS.md")).unwrap(),
            "ACP prompt v1"
        );
        assert_eq!(
            fs::read_to_string(ws.root.join(".agents/skills/keep/SKILL.md")).unwrap(),
            "skill v1"
        );
        assert_eq!(
            fs::read_to_string(ws.root.join(".agents/skills/keep/nested/a.md")).unwrap(),
            "keep-me"
        );
        assert!(ws.root.join(".agents/skills/removed/SKILL.md").exists());
        assert!(
            !ws.root.join(".agents/mcp_config.json").exists(),
            "ACP MCP servers are injected inline via session/new.mcpServers, not .agents/mcp_config.json"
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

        // Re-prepare with updated prompt and pruned skills.
        prepare_workspace(
            dir.path(),
            "novel/thr_acp",
            "thr_acp",
            "ACP prompt v2",
            &[SkillBundle {
                slug: "keep".into(),
                name: "Keep".into(),
                content: "skill v2".into(),
                files: Some(vec![SkillFile {
                    path: "nested/a.md".into(),
                    content: "updated".into(),
                }]),
            }],
            Path::new("/usr/local/bin/meridian-flow"),
            "/tmp/flow-mcp.sock",
        )
        .unwrap();

        assert_eq!(
            fs::read_to_string(ws.root.join("AGENTS.md")).unwrap(),
            "ACP prompt v2"
        );
        assert!(!ws.root.join(".agents/skills/removed").exists());
        assert!(!ws.root.join(".agents/skills/keep/old").exists());
        assert_eq!(
            fs::read_to_string(ws.root.join(".agents/skills/keep/SKILL.md")).unwrap(),
            "skill v2"
        );
        assert_eq!(
            fs::read_to_string(ws.root.join(".agents/skills/keep/nested/a.md")).unwrap(),
            "updated"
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
                    &[],
                    Path::new("meridian-flow"),
                    "/tmp/s.sock",
                )
                .is_err(),
                "cwdKey {bad_cwd:?} must be rejected"
            );
        }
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
