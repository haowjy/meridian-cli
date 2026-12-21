//! Local runner configuration, persistent machine/installation IDs, and CLI detection.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use uuid::Uuid;

use crate::protocol::{InstallationCapabilities, InstallationInfo, WarmSessionInfo};

pub const DEFAULT_SERVER_URL: &str = "https://meridianflow.app";

pub const DEFAULT_LOCAL_ENDPOINTS: &[&str] = &[
    "http://127.0.0.1:11434/v1",
    "http://127.0.0.1:8080/v1",
    "http://127.0.0.1:8000/v1",
];

#[derive(Debug, Default, Deserialize)]
struct UserConfig {
    local_endpoints: Option<Vec<String>>,
    #[serde(default)]
    local_model_names: BTreeMap<String, String>,
}

/// Resolves configured OpenAI-compatible local model endpoints in precedence order:
/// 1. `MERIDIAN_FLOW_LOCAL_ENDPOINTS` env var (comma-separated URLs)
/// 2. `<home>/config.toml` (`local_endpoints = ["http://127.0.0.1:11434/v1", ...]`)
/// 3. Default probe list (Ollama 11434, llama.cpp 8080, mlx-lm 8000)
pub fn local_endpoints(home: &Path) -> Vec<String> {
    if let Ok(raw) = std::env::var("MERIDIAN_FLOW_LOCAL_ENDPOINTS") {
        let parsed: Vec<String> = raw
            .split(',')
            .filter_map(crate::local_llm::normalize_endpoint)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    if let Some(from_file) = read_user_config(&home.join("config.toml")).local_endpoints {
        return from_file
            .iter()
            .filter_map(|e| crate::local_llm::normalize_endpoint(e))
            .collect();
    }
    DEFAULT_LOCAL_ENDPOINTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Reads `<home>/config.toml`. A missing file is an empty config; a file that does not
/// parse is reported and then treated as empty, so a typo never stops the daemon.
fn read_user_config(path: &Path) -> UserConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return UserConfig::default();
    };
    toml::from_str(&raw).unwrap_or_else(|err| {
        eprintln!(
            "meridian-flow: ignoring {} because it is not valid: {err}",
            path.display()
        );
        UserConfig::default()
    })
}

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
    pub binary: String,
    pub version: Option<String>,
    pub verified_isolation: bool,
}

/// Resolves the ACP v1 stdio command from `MERIDIAN_FLOW_ACP_CMD` (whitespace-split),
/// falling back to `["agy", "acp", "--stdio"]`.
pub fn acp_command() -> (String, Vec<String>) {
    if let Ok(raw) = std::env::var("MERIDIAN_FLOW_ACP_CMD") {
        let mut parts = raw.split_whitespace();
        if let Some(program) = parts.next() {
            return (program.to_owned(), parts.map(str::to_owned).collect());
        }
    }
    ("agy".to_owned(), vec!["acp".into(), "--stdio".into()])
}

/// Resolves the `codex` binary path (preferring `PATH`, falling back to `~/.local/bin/codex` on Unix).
pub fn codex_binary() -> String {
    resolve_codex()
        .map(|(bin, _)| bin)
        .unwrap_or_else(|| "codex".into())
}

/// Resolves the `opencode` binary path (preferring `PATH`, falling back to `~/.opencode/bin/opencode` on Unix).
pub fn opencode_binary() -> String {
    resolve_opencode()
        .map(|(bin, _)| bin)
        .unwrap_or_else(|| "opencode".into())
}

fn resolve_codex() -> Option<(String, String)> {
    if let Some(version) = probe_cli_version("codex") {
        return Some(("codex".into(), version));
    }
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = PathBuf::from(home).join(".local").join("bin").join("codex");
        if candidate.is_file() {
            let bin = candidate.to_string_lossy().into_owned();
            if let Some(version) = probe_cli_version(&bin) {
                return Some((bin, version));
            }
        }
    }
    None
}

fn resolve_opencode() -> Option<(String, String)> {
    if let Some(version) = probe_cli_version("opencode") {
        return Some(("opencode".into(), version));
    }
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = PathBuf::from(home)
            .join(".opencode")
            .join("bin")
            .join("opencode");
        if candidate.is_file() {
            let bin = candidate.to_string_lossy().into_owned();
            if let Some(version) = probe_cli_version(&bin) {
                return Some((bin, version));
            }
        }
    }
    None
}

pub fn detect_clis() -> Vec<DetectedCli> {
    let mut found = Vec::new();
    if let Some(version) = probe_cli_version("claude") {
        found.push(DetectedCli {
            harness: "claude",
            binary: "claude".into(),
            version: Some(version),
            verified_isolation: true,
        });
    }

    if let Some((binary, version)) = resolve_codex() {
        found.push(DetectedCli {
            harness: "codex",
            binary,
            version: Some(version),
            // Codex 0.179 runs any MCP tool annotated `readOnlyHint` (from the user's own
            // `~/.codex/config.toml` servers) without an elicitation the driver could decline.
            verified_isolation: false,
        });
    }

    if let Some((binary, version)) = resolve_opencode() {
        found.push(DetectedCli {
            harness: "opencode",
            binary,
            version: Some(version),
            verified_isolation: false,
        });
    }

    let custom_acp = std::env::var("MERIDIAN_FLOW_ACP_CMD")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .is_some();
    let (acp_bin, _) = acp_command();
    let acp_version = probe_cli_version(&acp_bin)
        .or_else(|| (custom_acp && Path::new(&acp_bin).is_file()).then(|| "custom".into()));
    if let Some(version) = acp_version {
        found.push(DetectedCli {
            harness: "acp",
            binary: acp_bin,
            version: Some(version),
            verified_isolation: false,
        });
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

pub async fn build_installations(
    home: &Path,
    machine_id: &str,
    warm_sessions_by_harness: &BTreeMap<String, Vec<WarmSessionInfo>>,
) -> Result<Vec<InstallationInfo>> {
    let endpoints = local_endpoints(home);
    let discovered = crate::local_llm::discover_local_models(
        &endpoints,
        crate::local_llm::DEFAULT_DISCOVERY_TIMEOUT,
    )
    .await;
    build_installations_with_local(
        home,
        machine_id,
        warm_sessions_by_harness,
        &discovered.models,
    )
}

pub fn build_installations_with_local(
    home: &Path,
    machine_id: &str,
    warm_sessions_by_harness: &BTreeMap<String, Vec<WarmSessionInfo>>,
    local_models: &[String],
) -> Result<Vec<InstallationInfo>> {
    let detected = detect_clis();
    let cache = crate::model_discovery::load_cache(home);
    build_installations_from_detected(
        home,
        machine_id,
        &detected,
        &cache,
        warm_sessions_by_harness,
        local_models,
    )
}

pub fn build_installations_from_detected(
    home: &Path,
    machine_id: &str,
    detected: &[DetectedCli],
    cached_models: &crate::model_discovery::ModelCache,
    warm_sessions_by_harness: &BTreeMap<String, Vec<WarmSessionInfo>>,
    local_models: &[String],
) -> Result<Vec<InstallationInfo>> {
    let mut out = Vec::new();
    for cli in detected {
        let installation_id = load_or_create_installation_id(home, cli.harness)?;
        let (models, model_names) = if cli.harness == "claude" {
            (None, BTreeMap::new())
        } else if let Some(entry) = cached_models.harnesses.get(cli.harness)
            && !entry.models.is_empty()
        {
            (Some(entry.models.clone()), entry.model_names.clone())
        } else {
            (None, BTreeMap::new())
        };
        out.push(InstallationInfo {
            machine_id: machine_id.to_owned(),
            installation_id,
            harness: cli.harness.to_owned(),
            binary_version: cli.version.clone(),
            capabilities: InstallationCapabilities {
                streaming: Some(true),
                resume: Some(matches!(
                    cli.harness,
                    "claude" | "acp" | "codex" | "opencode"
                )),
                steer: Some(false),
                mcp: Some(true),
                models,
                model_names,
                extra: BTreeMap::new(),
            },
            verified_isolation: cli.verified_isolation,
            warm_sessions: warm_sessions_by_harness
                .get(cli.harness)
                .cloned()
                .unwrap_or_default(),
        });
    }
    if !local_models.is_empty() {
        let installation_id = load_or_create_installation_id(home, "local")?;
        let configured_names = read_user_config(&home.join("config.toml")).local_model_names;
        let model_names: BTreeMap<String, String> = local_models
            .iter()
            .filter_map(|id| {
                configured_names
                    .get(id)
                    .map(|name| name.trim())
                    .filter(|name| !name.is_empty())
                    .map(|name| (id.clone(), name.to_owned()))
            })
            .collect();
        out.push(InstallationInfo {
            machine_id: machine_id.to_owned(),
            installation_id,
            harness: "local".into(),
            binary_version: Some("openai-compatible".into()),
            capabilities: InstallationCapabilities {
                streaming: Some(true),
                resume: Some(true),
                steer: Some(false),
                mcp: Some(true),
                models: Some(local_models.to_vec()),
                model_names,
                extra: BTreeMap::new(),
            },
            verified_isolation: true,
            warm_sessions: warm_sessions_by_harness
                .get("local")
                .cloned()
                .unwrap_or_default(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn parses_local_endpoints_and_model_names_from_config_toml() {
        let toml = r#"
# User config
local_endpoints = [
  "http://127.0.0.1:11434/v1/", # Ollama
  'http://127.0.0.1:8080/v1',
]
[local_model_names]
"qwen2.5:32b" = "Qwen 32B"
"gemma3:27b" = "Gemma 27B"
[other]
local_endpoints = ["http://ignored:9999/v1"]
"#;
        let cfg = toml::from_str::<UserConfig>(toml).expect("valid config.toml");
        let normalized: Vec<String> = cfg
            .local_endpoints
            .unwrap()
            .into_iter()
            .filter_map(|e| crate::local_llm::normalize_endpoint(&e))
            .collect();
        assert_eq!(
            normalized,
            vec![
                "http://127.0.0.1:11434/v1".to_owned(),
                "http://127.0.0.1:8080/v1".to_owned(),
            ]
        );
        assert_eq!(
            cfg.local_model_names,
            BTreeMap::from([
                ("gemma3:27b".to_owned(), "Gemma 27B".to_owned()),
                ("qwen2.5:32b".to_owned(), "Qwen 32B".to_owned()),
            ])
        );

        let empty = toml::from_str::<UserConfig>("local_endpoints = []").unwrap();
        assert_eq!(empty.local_endpoints, Some(vec![]));
        assert!(empty.local_model_names.is_empty());

        let blank = toml::from_str::<UserConfig>("# nothing here").unwrap();
        assert_eq!(blank.local_endpoints, None);
        assert!(blank.local_model_names.is_empty());
    }

    #[tokio::test]
    async fn build_installations_advertises_discovered_local_models_with_verified_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await.unwrap();
            let body = r#"{"data":[{"id":"qwen3:32b"},{"id":"gemma3:27b"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let config_path = dir.path().join("config.toml");
        fs::write(
            &config_path,
            format!(
                "local_endpoints = [\"http://{addr}/v1\"]\n\n[local_model_names]\n\"qwen3:32b\" = \"Qwen 3 32B\"\n\"uninstalled:7b\" = \"Should Not Appear\"\n"
            ),
        )
        .unwrap();

        let discovered = crate::local_llm::discover_local_models(
            &local_endpoints(dir.path()),
            crate::local_llm::DEFAULT_DISCOVERY_TIMEOUT,
        )
        .await;
        server.await.unwrap();

        let installations = build_installations_with_local(
            dir.path(),
            "mach_local",
            &BTreeMap::new(),
            &discovered.models,
        )
        .unwrap();
        let local_inst = installations
            .iter()
            .find(|i| i.harness == "local")
            .expect("expected local installation to be advertised");
        assert!(local_inst.verified_isolation);
        assert!(local_inst.installation_id.starts_with("inst_local_"));
        assert_eq!(
            local_inst.binary_version.as_deref(),
            Some("openai-compatible")
        );
        assert_eq!(local_inst.capabilities.streaming, Some(true));
        assert_eq!(local_inst.capabilities.resume, Some(true));
        assert_eq!(local_inst.capabilities.steer, Some(false));
        assert_eq!(local_inst.capabilities.mcp, Some(true));
        assert_eq!(
            local_inst.capabilities.models,
            Some(vec!["qwen3:32b".into(), "gemma3:27b".into()])
        );
        assert_eq!(
            local_inst.capabilities.model_names,
            BTreeMap::from([("qwen3:32b".into(), "Qwen 3 32B".into())])
        );
        let serialized = serde_json::to_value(&local_inst.capabilities).unwrap();
        assert_eq!(serialized["modelNames"]["qwen3:32b"], "Qwen 3 32B");
        assert!(serialized["modelNames"].get("uninstalled:7b").is_none());
    }
}
