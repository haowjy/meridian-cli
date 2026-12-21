//! Local runner configuration, persistent machine/installation IDs, and CLI detection.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};
use uuid::Uuid;

use crate::protocol::{InstallationCapabilities, InstallationInfo, WarmSessionInfo};

pub const DEFAULT_SERVER_URL: &str = "https://meridianflow.app";

pub fn default_home() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("MERIDIAN_FLOW_HOME") {
        return Ok(PathBuf::from(dir));
    }
    #[cfg(unix)]
    let base = std::env::var_os("HOME").context("HOME is not set")?;
    #[cfg(windows)]
    let base = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("LOCALAPPDATA"))
        .context("USERPROFILE is not set")?;
    Ok(PathBuf::from(base).join(".meridian-flow"))
}

pub fn load_or_create_machine_id(home: &Path) -> Result<String> {
    fs::create_dir_all(home)?;
    let path = home.join("machine-id");
    if let Ok(raw) = fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    let id = format!("mach_{}", Uuid::new_v4().simple());
    crate::workspace::atomic_write(&path, id.as_bytes())?;
    Ok(id)
}

pub fn load_or_create_installation_id(home: &Path, harness: &str) -> Result<String> {
    let dir = home.join("installations");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{harness}.id"));
    if let Ok(raw) = fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    let id = format!("inst_{harness}_{}", Uuid::new_v4().simple());
    crate::workspace::atomic_write(&path, id.as_bytes())?;
    Ok(id)
}

pub fn machine_name() -> String {
    if let Ok(name) = std::env::var("MERIDIAN_FLOW_MACHINE_NAME")
        && !name.trim().is_empty()
    {
        return name;
    }
    if let Ok(name) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME"))
        && !name.trim().is_empty()
    {
        return name;
    }
    if let Ok(out) = Command::new("hostname").output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return s;
        }
    }
    "local-machine".into()
}

pub fn os_name() -> &'static str {
    std::env::consts::OS
}

#[derive(Debug, Clone)]
pub struct DetectedCli {
    pub harness: &'static str,
    pub binary: &'static str,
    pub version: Option<String>,
    pub verified_isolation: bool,
}

pub fn detect_clis() -> Vec<DetectedCli> {
    let candidates = [("claude", "claude", true), ("acp", "agy", false)];
    let mut found = Vec::new();
    for (harness, binary, verified) in candidates {
        if let Some(version) = probe_cli_version(binary) {
            found.push(DetectedCli {
                harness,
                binary,
                version: Some(version),
                verified_isolation: verified,
            });
        }
    }
    found
}

fn probe_cli_version(binary: &str) -> Option<String> {
    let out = Command::new(binary).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let first_line = text.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        Some("unknown".into())
    } else {
        Some(first_line.to_owned())
    }
}

pub fn build_installations(
    home: &Path,
    machine_id: &str,
    warm_sessions: Vec<WarmSessionInfo>,
) -> Result<Vec<InstallationInfo>> {
    let detected = detect_clis();
    let mut out = Vec::new();
    for cli in detected {
        let installation_id = load_or_create_installation_id(home, cli.harness)?;
        out.push(InstallationInfo {
            machine_id: machine_id.to_owned(),
            installation_id,
            harness: cli.harness.to_owned(),
            binary_version: cli.version,
            capabilities: InstallationCapabilities {
                streaming: Some(true),
                resume: Some(cli.harness == "claude"),
                steer: Some(false),
                mcp: Some(true),
                models: None,
                extra: BTreeMap::new(),
            },
            verified_isolation: cli.verified_isolation,
            warm_sessions: if cli.harness == "claude" {
                warm_sessions.clone()
            } else {
                Vec::new()
            },
        });
    }
    Ok(out)
}

pub fn find_holder_binary() -> PathBuf {
    if let Some(env_bin) = std::env::var_os("MERIDIAN_HOLD_BIN") {
        return PathBuf::from(env_bin);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        #[cfg(windows)]
        let sibling = dir.join("meridian-hold.exe");
        #[cfg(not(windows))]
        let sibling = dir.join("meridian-hold");
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from("meridian-hold")
}
