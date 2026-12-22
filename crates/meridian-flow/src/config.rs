//! Local runner configuration, persistent machine/installation IDs, and CLI detection.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result};
use serde::Deserialize;
use uuid::Uuid;

use crate::protocol::{InstallationCapabilities, InstallationInfo};

pub const DEFAULT_SERVER_URL: &str = "https://meridianflow.app";

pub const DEFAULT_LOCAL_ENDPOINTS: &[&str] = &[
    "http://127.0.0.1:11434/v1",
    "http://127.0.0.1:8080/v1",
    "http://127.0.0.1:8000/v1",
];

const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// What identifies the CLI: its binary, or the whole `MERIDIAN_FLOW_ACP_CMD` for `acp`
    /// (`npx agent-a` and `npx agent-b` are different agents).
    pub binary: String,
    pub version: Option<String>,
    pub verified_isolation: bool,
}

/// Resolves the custom ACP v1 stdio command from `MERIDIAN_FLOW_ACP_CMD` (whitespace-split).
/// Returns `None` when `MERIDIAN_FLOW_ACP_CMD` is unset or blank.
pub fn acp_command() -> Option<(String, Vec<String>)> {
    let raw = std::env::var("MERIDIAN_FLOW_ACP_CMD").ok()?;
    parse_acp_command(&raw)
}

fn parse_acp_command(raw: &str) -> Option<(String, Vec<String>)> {
    let mut parts = raw.split_whitespace();
    let program = parts.next()?;
    Some((program.to_owned(), parts.map(str::to_owned).collect()))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Whether spawning `program` would find an executable: `PATH` lookup for a bare name,
/// the file itself for anything with a directory part.
fn is_launchable(program: &str) -> bool {
    let path = Path::new(program);
    if path.components().count() > 1 {
        is_executable_file(path)
    } else {
        find_in_path(program).is_some()
    }
}

/// Resolves the `agy` binary path without spawning a subprocess
/// (preferring `MERIDIAN_FLOW_AGY_BIN`, then `PATH`, then `~/.local/bin/agy` on Unix).
pub fn agy_binary() -> String {
    if let Ok(raw) = std::env::var("MERIDIAN_FLOW_AGY_BIN") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if find_in_path("agy").is_some() {
        return "agy".into();
    }
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = PathBuf::from(home).join(".local").join("bin").join("agy");
        if is_executable_file(&candidate) {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "agy".into()
}

/// Resolves the `codex` binary path without spawning a subprocess
/// (preferring `PATH`, falling back to `~/.local/bin/codex` on Unix).
pub fn codex_binary() -> String {
    if find_in_path("codex").is_some() {
        return "codex".into();
    }
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = PathBuf::from(home).join(".local").join("bin").join("codex");
        if is_executable_file(&candidate) {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "codex".into()
}

/// Resolves the `opencode` binary path without spawning a subprocess
/// (preferring `PATH`, falling back to `~/.opencode/bin/opencode` on Unix).
pub fn opencode_binary() -> String {
    if find_in_path("opencode").is_some() {
        return "opencode".into();
    }
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = PathBuf::from(home)
            .join(".opencode")
            .join("bin")
            .join("opencode");
        if is_executable_file(&candidate) {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "opencode".into()
}

/// Finds installed CLIs by running `<binary> --version`, each bounded by
/// `VERSION_PROBE_TIMEOUT` so a CLI that never answers can't hold up startup.
pub async fn detect_clis() -> Vec<DetectedCli> {
    let mut found = Vec::new();
    if let Some(version) = probe_cli_version("claude").await {
        found.push(DetectedCli {
            harness: "claude",
            binary: "claude".into(),
            version: Some(version),
            verified_isolation: true,
        });
    }

    let codex_bin = codex_binary();
    if let Some(version) = probe_cli_version(&codex_bin).await {
        found.push(DetectedCli {
            harness: "codex",
            binary: codex_bin,
            version: Some(version),
            // Codex 0.179 runs any MCP tool annotated `readOnlyHint` (from the user's own
            // `~/.codex/config.toml` servers) without an elicitation the driver could decline.
            verified_isolation: false,
        });
    }

    let opencode_bin = opencode_binary();
    if let Some(version) = probe_cli_version(&opencode_bin).await {
        found.push(DetectedCli {
            harness: "opencode",
            binary: opencode_bin,
            version: Some(version),
            verified_isolation: false,
        });
    }

    let agy_bin = agy_binary();
    if let Some(version) = probe_cli_version(&agy_bin).await {
        found.push(DetectedCli {
            harness: "agy",
            binary: agy_bin,
            version: Some(version),
            verified_isolation: false,
        });
    }

    if let Some((program, args)) = acp_command() {
        // Custom agents often reject `--version` or start serving instead of answering it.
        let version = match probe_cli_version(&program).await {
            None if is_launchable(&program) => Some("custom".into()),
            version => version,
        };
        if let Some(version) = version {
            found.push(DetectedCli {
                harness: "acp",
                binary: std::iter::once(program)
                    .chain(args)
                    .collect::<Vec<_>>()
                    .join(" "),
                version: Some(version),
                verified_isolation: false,
            });
        }
    }

    found
}

async fn probe_cli_version(binary: &str) -> Option<String> {
    let text = crate::model_discovery::probe_stdout(
        tokio::process::Command::new(binary).arg("--version"),
        &format!("{binary} --version"),
        VERSION_PROBE_TIMEOUT,
    )
    .await
    .ok()?;
    let first_line = text.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        Some("unknown".into())
    } else {
        Some(first_line.to_owned())
    }
}

pub fn build_installations_from_detected(
    home: &Path,
    machine_id: &str,
    detected: &[DetectedCli],
    cached_models: &crate::model_discovery::ModelCache,
    local_models: &[String],
) -> Result<Vec<InstallationInfo>> {
    let mut out = Vec::new();
    for cli in detected {
        let installation_id = load_or_create_installation_id(home, cli.harness)?;
        let (models, model_names) = if cli.harness == "claude" {
            (None, BTreeMap::new())
        } else if let Some(entry) = cached_models.models_for(cli) {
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
                    "claude" | "agy" | "acp" | "codex" | "opencode"
                )),
                steer: Some(false),
                mcp: Some(true),
                models,
                model_names,
                extra: BTreeMap::new(),
            },
            verified_isolation: cli.verified_isolation,
            warm_sessions: Vec::new(),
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
            warm_sessions: Vec::new(),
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

        let installations = build_installations_from_detected(
            dir.path(),
            "mach_local",
            &[],
            &crate::model_discovery::ModelCache::default(),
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

    #[test]
    fn parse_acp_command_returns_none_for_blank_and_splits_custom_command() {
        assert_eq!(parse_acp_command(""), None);
        assert_eq!(parse_acp_command("   \t\n "), None);
        assert_eq!(
            parse_acp_command("/usr/local/bin/custom-acp --stdio --flag"),
            Some((
                "/usr/local/bin/custom-acp".into(),
                vec!["--stdio".into(), "--flag".into()]
            ))
        );
    }

    #[test]
    fn build_installations_emits_distinct_agy_and_acp_installations() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = crate::model_discovery::ModelCache::default();
        cache.harnesses.insert(
            "agy".into(),
            crate::model_discovery::CachedHarnessModels {
                binary: Some("agy".into()),
                binary_version: Some("1.6.1".into()),
                discovered_at_unix_secs: 100,
                models: vec!["gemini-4-neon".into()],
                model_names: BTreeMap::from([("gemini-4-neon".into(), "Gemini Neon".into())]),
            },
        );
        cache.harnesses.insert(
            "acp".into(),
            crate::model_discovery::CachedHarnessModels {
                binary: Some("/opt/custom-acp".into()),
                binary_version: Some("custom".into()),
                discovered_at_unix_secs: 100,
                models: vec!["custom-model".into()],
                model_names: BTreeMap::new(),
            },
        );
        let detected = vec![
            DetectedCli {
                harness: "agy",
                binary: "agy".into(),
                version: Some("1.6.1".into()),
                verified_isolation: false,
            },
            DetectedCli {
                harness: "acp",
                binary: "/opt/custom-acp".into(),
                version: Some("custom".into()),
                verified_isolation: false,
            },
        ];

        let installations =
            build_installations_from_detected(dir.path(), "mach_1", &detected, &cache, &[])
                .unwrap();

        let agy = installations
            .iter()
            .find(|i| i.harness == "agy")
            .expect("agy installation");
        assert!(agy.installation_id.starts_with("inst_agy_"));
        assert!(!agy.verified_isolation);
        assert_eq!(agy.capabilities.resume, Some(true));
        assert_eq!(agy.capabilities.models, Some(vec!["gemini-4-neon".into()]));

        let acp = installations
            .iter()
            .find(|i| i.harness == "acp")
            .expect("acp installation");
        assert!(acp.installation_id.starts_with("inst_acp_"));
        assert!(!acp.verified_isolation);
        assert_eq!(acp.capabilities.resume, Some(true));
        assert_eq!(acp.capabilities.models, Some(vec!["custom-model".into()]));
        assert_ne!(agy.installation_id, acp.installation_id);
    }

    #[cfg(unix)]
    #[test]
    fn is_launchable_follows_path_for_bare_names_and_the_file_otherwise() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agent");
        fs::write(&file, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_launchable(file.to_str().unwrap()));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_launchable(file.to_str().unwrap()));
        assert!(is_launchable("sh"));
        assert!(!is_launchable("meridian-flow-no-such-agent"));
    }
}
