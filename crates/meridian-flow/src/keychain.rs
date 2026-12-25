//! OS Keychain credential storage for WorkOS OAuth tokens.
//!
//! - macOS: `security add-generic-password` / `find-generic-password` / `delete-generic-password`
//! - Linux: `secret-tool store` / `lookup` / `clear` with `0600` file fallback
//! - Windows: DPAPI-protected file under `%LOCALAPPDATA%\meridian-flow\credentials.json`

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[cfg(not(windows))]
const SERVICE_NAME: &str = "meridian-flow";
#[cfg(not(windows))]
const ACCOUNT_NAME: &str = "oauth-tokens";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTokens {
    pub server_url: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

impl StoredTokens {
    pub fn is_expiring_soon(&self) -> bool {
        self.expires_at
            .is_some_and(|exp| Utc::now() + chrono::Duration::seconds(60) >= exp)
    }
}

pub fn save_tokens(home: &Path, tokens: &StoredTokens) -> Result<()> {
    let payload = serde_json::to_string(tokens)?;
    #[cfg(target_os = "macos")]
    {
        if macos_save(&payload).is_ok() {
            return Ok(());
        }
        // `load_tokens` reads the keychain first, so an older item would shadow the file.
        let _ = macos_delete();
    }
    #[cfg(target_os = "linux")]
    {
        if linux_secret_tool_save(&payload).is_ok() {
            return Ok(());
        }
        let _ = linux_secret_tool_delete();
    }
    save_file_fallback(home, &payload)
}

pub fn load_tokens(home: &Path) -> Result<Option<StoredTokens>> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(Some(raw)) = macos_load() {
            return Ok(Some(serde_json::from_str(&raw)?));
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(Some(raw)) = linux_secret_tool_load() {
            return Ok(Some(serde_json::from_str(&raw)?));
        }
    }
    load_file_fallback(home)
}

pub fn delete_tokens(home: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = macos_delete();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = linux_secret_tool_delete();
    }
    let path = credentials_file_path(home);
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    Ok(())
}

fn credentials_file_path(home: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local_app_data)
            .join("meridian-flow")
            .join("credentials.json");
    }
    home.join("credentials.json")
}

fn save_file_fallback(home: &Path, payload: &str) -> Result<()> {
    let path = credentials_file_path(home);
    crate::workspace::atomic_write(&path, payload.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn load_file_fallback(home: &Path) -> Result<Option<StoredTokens>> {
    let path = credentials_file_path(home);
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("reading credentials file {}", path.display()))?;
    Ok(Some(serde_json::from_str(&raw)?))
}

#[cfg(target_os = "macos")]
fn macos_save(payload: &str) -> Result<()> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    // Pass the payload via `security -i` stdin with `-X <hex>` so secrets never appear in argv / ps.
    let line = format!(
        "add-generic-password -U -s {SERVICE_NAME} -a {ACCOUNT_NAME} -X {}\n",
        hex::encode(payload.as_bytes())
    );
    // `security -i` reads 4096-byte lines: it would store a truncated password from a
    // longer one and run the rest as another command.
    anyhow::ensure!(
        line.len() <= 4096,
        "token payload too large for `security -i`"
    );
    let mut child = Command::new("security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(line.as_bytes())?;
    }
    let status = child.wait()?;
    anyhow::ensure!(status.success(), "security add-generic-password failed");
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_load() -> Result<Option<String>> {
    let out = std::process::Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            SERVICE_NAME,
            "-a",
            ACCOUNT_NAME,
            "-w",
        ])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let s = String::from_utf8(out.stdout)?.trim().to_owned();
    if s.is_empty() { Ok(None) } else { Ok(Some(s)) }
}

#[cfg(target_os = "macos")]
fn macos_delete() -> Result<()> {
    let _ = std::process::Command::new("security")
        .args([
            "delete-generic-password",
            "-s",
            SERVICE_NAME,
            "-a",
            ACCOUNT_NAME,
        ])
        .output()?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_secret_tool_save(payload: &str) -> Result<()> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut child = Command::new("secret-tool")
        .args([
            "store",
            "--label=Meridian Flow Runner",
            "service",
            SERVICE_NAME,
            "account",
            ACCOUNT_NAME,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(payload.as_bytes())?;
    }
    let status = child.wait()?;
    anyhow::ensure!(status.success(), "secret-tool store failed");
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_secret_tool_load() -> Result<Option<String>> {
    let out = std::process::Command::new("secret-tool")
        .args(["lookup", "service", SERVICE_NAME, "account", ACCOUNT_NAME])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let s = String::from_utf8(out.stdout)?.trim().to_owned();
    if s.is_empty() { Ok(None) } else { Ok(Some(s)) }
}

#[cfg(target_os = "linux")]
fn linux_secret_tool_delete() -> Result<()> {
    let _ = std::process::Command::new("secret-tool")
        .args(["clear", "service", SERVICE_NAME, "account", ACCOUNT_NAME])
        .output()?;
    Ok(())
}
