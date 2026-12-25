//! Bounded, non-blocking per-harness model discovery and persistent disk cache.
//!
//! Startup builds initial `InstallationInfo` entries immediately from `detect_clis()` plus
//! `<home>/model-cache.json` so `register` is never blocked on CLI subprocesses. A background
//! loop then probes detected harnesses (`codex`, `opencode`, `agy`, `acp`) and local OpenAI-compatible
//! endpoints concurrently, persists changes atomically to `<home>/model-cache.json`, and
//! publishes updated `Vec<InstallationInfo>` over a `tokio::sync::watch` channel so the active
//! WebSocket connection re-sends `register` only when installations actually changed.

use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use meridian_harness::{acp::wire as acp_wire, codex::wire as codex_wire};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{Mutex, mpsc, watch},
};
use uuid::Uuid;

use crate::{
    config::{self, DetectedCli},
    local_llm,
    protocol::InstallationInfo,
    session::SessionManager,
    workspace::atomic_write,
};

pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_CODEX_PAGES: usize = 10;
const MODEL_CACHE_FILENAME: &str = "model-cache.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredHarnessModels {
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_names: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedHarnessModels {
    /// `DetectedCli::binary` the models came from; another binary's models never apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_version: Option<String>,
    #[serde(default)]
    pub discovered_at_unix_secs: u64,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub model_names: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCache {
    #[serde(default)]
    pub harnesses: BTreeMap<String, CachedHarnessModels>,
}

impl ModelCache {
    /// Last known non-empty models for `cli`, possibly from an older version of it.
    pub fn models_for(&self, cli: &DetectedCli) -> Option<&CachedHarnessModels> {
        self.harnesses.get(cli.harness).filter(|entry| {
            !entry.models.is_empty() && entry.binary.as_deref() == Some(cli.binary.as_str())
        })
    }

    /// Stores what `cli` reported and returns whether anything changed. An empty list
    /// keeps the last known models.
    fn record(&mut self, cli: &DetectedCli, discovered: DiscoveredHarnessModels) -> bool {
        let normalized = normalize_discovered(discovered);
        let unchanged = self.models_for(cli).is_some_and(|existing| {
            existing.models == normalized.models
                && existing.model_names == normalized.model_names
                && existing.binary_version == cli.version
        });
        if normalized.models.is_empty() || unchanged {
            return false;
        }
        self.harnesses.insert(
            cli.harness.to_owned(),
            CachedHarnessModels {
                binary: Some(cli.binary.clone()),
                binary_version: cli.version.clone(),
                discovered_at_unix_secs: now_unix_secs(),
                models: normalized.models,
                model_names: normalized.model_names,
            },
        );
        true
    }
}

pub fn cache_path(home: &Path) -> PathBuf {
    home.join(MODEL_CACHE_FILENAME)
}

/// Loads `<home>/model-cache.json`. Missing, empty, or corrupt/half-written files
/// return an empty cache without failing startup.
pub fn load_cache(home: &Path) -> ModelCache {
    let path = cache_path(home);
    let Ok(raw) = fs::read_to_string(&path) else {
        return ModelCache::default();
    };
    if raw.trim().is_empty() {
        return ModelCache::default();
    }
    let Ok(mut parsed) = serde_json::from_str::<ModelCache>(&raw) else {
        return ModelCache::default();
    };
    for entry in parsed.harnesses.values_mut() {
        let normalized = normalize_discovered(DiscoveredHarnessModels {
            models: std::mem::take(&mut entry.models),
            model_names: std::mem::take(&mut entry.model_names),
        });
        entry.models = normalized.models;
        entry.model_names = normalized.model_names;
    }
    parsed
}

/// Atomically persists `<home>/model-cache.json` via temp file + flush/sync + rename.
pub fn save_cache(home: &Path, cache: &ModelCache) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(cache)?;
    atomic_write(&cache_path(home), &bytes)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn normalize_discovered(raw: DiscoveredHarnessModels) -> DiscoveredHarnessModels {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    let mut model_names = BTreeMap::new();
    for id in raw.models {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_owned()) {
            models.push(trimmed.to_owned());
            if let Some(name) = raw
                .model_names
                .get(&id)
                .or_else(|| raw.model_names.get(trimmed))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                model_names.insert(trimmed.to_owned(), name.to_owned());
            }
        }
    }
    DiscoveredHarnessModels {
        models,
        model_names,
    }
}

/// Spawns a probe as the leader of its own process group (Unix), so `kill_and_reap` also
/// reaches what it started: npm shims (`codex`, `opencode`) run the real CLI as a
/// grandchild, and ACP agents start MCP servers.
fn spawn_probe(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.kill_on_drop(true).spawn()
}

/// Kills a probe's process group and reaps its leader. A no-op once the leader was reaped.
async fn kill_and_reap(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // The leader is unreaped, so its pid (the group id) can't have been reused.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}

/// Runs `cmd` to completion with no stdin and returns its stdout, failing on a nonzero exit
/// or when `timeout` passes.
pub(crate) async fn probe_stdout(
    cmd: &mut Command,
    label: &str,
    timeout: Duration,
) -> Result<String> {
    let mut child = spawn_probe(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .with_context(|| format!("spawning {label}"))?;
    let mut stdout = child
        .stdout
        .take()
        .with_context(|| format!("missing stdout on {label}"))?;

    let probe_res = tokio::time::timeout(timeout, async {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).await?;
        let status = child.wait().await?;
        if !status.success() {
            bail!("{label} exited with status {status}");
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    })
    .await;

    drop(stdout);
    kill_and_reap(&mut child).await;

    match probe_res {
        Ok(res) => res,
        Err(_) => bail!("{label} timed out after {timeout:?}"),
    }
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Parses a single `codex` `model/list` JSON-RPC `result` object, appending discovered models
/// (skipping `hidden: true` entries) and returning `nextCursor` if present and non-empty.
pub fn parse_codex_model_list_page(
    result: &Value,
    seen: &mut HashSet<String>,
    out: &mut DiscoveredHarnessModels,
) -> Option<String> {
    if let Some(data) = result.get("data").and_then(Value::as_array) {
        for entry in data {
            if entry.get("hidden").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(id) = entry
                .get("id")
                .or_else(|| entry.get("model"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if seen.insert(id.to_owned()) {
                out.models.push(id.to_owned());
                if let Some(display_name) = entry
                    .get("displayName")
                    .or_else(|| entry.get("display_name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.model_names
                        .insert(id.to_owned(), display_name.to_owned());
                }
            }
        }
    }
    result
        .get("nextCursor")
        .or_else(|| result.get("next_cursor"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

async fn read_jsonrpc_response(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    expected_id: u64,
    protocol: &str,
) -> Result<Value> {
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        if obj.get("method").is_some() {
            continue;
        }
        if obj.get("id").and_then(Value::as_u64) != Some(expected_id) {
            continue;
        }
        if let Some(err) = obj.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("JSON-RPC error");
            if let Some(code) = err.get("code").and_then(Value::as_i64) {
                bail!("{protocol} error ({code}): {msg}");
            }
            bail!("{protocol} error for id {expected_id}: {msg}");
        }
        return Ok(obj.get("result").cloned().unwrap_or(Value::Null));
    }
    bail!("EOF while waiting for {protocol} response id {expected_id}")
}

/// Probes `codex app-server --stdio` for available models via JSON-RPC `model/list`.
pub async fn probe_codex_models(
    binary: &str,
    timeout: Duration,
) -> Result<DiscoveredHarnessModels> {
    let mut child = spawn_probe(
        Command::new(binary)
            .args(["app-server", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .with_context(|| format!("spawning {binary} app-server"))?;

    let mut stdin = child
        .stdin
        .take()
        .context("missing stdin on codex app-server")?;
    let stdout = child
        .stdout
        .take()
        .context("missing stdout on codex app-server")?;
    let mut lines = BufReader::new(stdout).lines();

    let probe_res = tokio::time::timeout(timeout, async {
        let init_req =
            codex_wire::initialize_request(1, "meridian-flow", env!("CARGO_PKG_VERSION"));
        stdin.write_all(init_req.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        let _ = read_jsonrpc_response(&mut lines, 1, "JSON-RPC").await?;

        let initialized = codex_wire::initialized_notification();
        stdin.write_all(initialized.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;

        let mut out = DiscoveredHarnessModels::default();
        let mut seen = HashSet::new();
        let mut cursor: Option<String> = None;

        for page in 0..MAX_CODEX_PAGES {
            let req_id = 2 + page as u64;
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let list_req = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "model/list",
                "params": params,
            })
            .to_string();
            stdin.write_all(list_req.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
            stdin.flush().await?;

            let result = read_jsonrpc_response(&mut lines, req_id, "JSON-RPC").await?;
            cursor = parse_codex_model_list_page(&result, &mut seen, &mut out);
            if cursor.is_none() {
                break;
            }
        }

        Ok::<DiscoveredHarnessModels, anyhow::Error>(out)
    })
    .await;

    drop(stdin);
    drop(lines);
    kill_and_reap(&mut child).await;

    match probe_res {
        Ok(res) => res,
        Err(_) => bail!("codex model/list probe timed out after {timeout:?}"),
    }
}

/// Strips ANSI CSI/OSC escape sequences from a string.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parses stdout from `opencode models`: strips ANSI escapes, trims whitespace, skips blank
/// lines, keeps valid `provider/model` IDs (non-empty sides, no internal whitespace), and
/// deduplicates preserving order.
pub fn parse_opencode_models_output(raw: &str) -> DiscoveredHarnessModels {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for raw_line in raw.lines() {
        let cleaned = strip_ansi(raw_line);
        let line = cleaned.trim();
        if line.is_empty() || line.chars().any(char::is_whitespace) {
            continue;
        }
        let Some((provider, model)) = line.split_once('/') else {
            continue;
        };
        if provider.is_empty() || model.is_empty() {
            continue;
        }
        if seen.insert(line.to_owned()) {
            models.push(line.to_owned());
        }
    }
    DiscoveredHarnessModels {
        models,
        model_names: BTreeMap::new(),
    }
}

/// Probes `<opencode_bin> models` with a bounded timeout, in a temp cwd under the same
/// environment `opencode acp` sessions launch with, so it lists only the providers those
/// sessions can use.
pub async fn probe_opencode_models(
    binary: &str,
    env: &BTreeMap<String, OsString>,
    env_remove: &[&str],
    timeout: Duration,
) -> Result<DiscoveredHarnessModels> {
    let tempdir = TempDirGuard::new("meridian-flow-opencode-probe")?;
    let mut cmd = Command::new(binary);
    for key in env_remove {
        cmd.env_remove(key);
    }
    cmd.envs(env).arg("models").current_dir(tempdir.path());
    let text = probe_stdout(&mut cmd, &format!("{binary} models"), timeout).await?;
    Ok(parse_opencode_models_output(&text))
}

/// Probes an ACP v1 CLI (`initialize` -> `initialized` -> `session/new` in an isolated temp dir)
/// and extracts models via `meridian_harness::acp::wire::parse_session_created_result`.
pub async fn probe_acp_models(
    program: &str,
    args: &[String],
    timeout: Duration,
) -> Result<DiscoveredHarnessModels> {
    let tempdir = TempDirGuard::new("meridian-flow-acp-probe")?;
    let mut child = spawn_probe(
        Command::new(program)
            .args(args)
            .current_dir(tempdir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .with_context(|| format!("spawning ACP probe {program}"))?;

    let mut stdin = child.stdin.take().context("missing stdin on ACP probe")?;
    let stdout = child.stdout.take().context("missing stdout on ACP probe")?;
    let mut lines = BufReader::new(stdout).lines();

    let probe_res = tokio::time::timeout(timeout, async {
        let init_req = acp_wire::initialize_request(1, "meridian-flow", env!("CARGO_PKG_VERSION"));
        stdin.write_all(init_req.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        let _ = read_jsonrpc_response(&mut lines, 1, "ACP").await?;

        let initialized = acp_wire::initialized_notification();
        stdin.write_all(initialized.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;

        let session_new = acp_wire::session_new_request(2, tempdir.path(), &[], None);
        stdin.write_all(session_new.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;

        let result = read_jsonrpc_response(&mut lines, 2, "ACP").await?;
        let created = acp_wire::parse_session_created_result(&result);
        Ok::<DiscoveredHarnessModels, anyhow::Error>(DiscoveredHarnessModels {
            models: created.models,
            model_names: created.model_names,
        })
    })
    .await;

    drop(stdin);
    drop(lines);
    kill_and_reap(&mut child).await;
    drop(tempdir);

    match probe_res {
        Ok(res) => res,
        Err(_) => bail!("ACP model probe timed out after {timeout:?}"),
    }
}

struct DiscoveryState {
    detected: Vec<DetectedCli>,
    cache: ModelCache,
    local_models: Vec<String>,
}

/// Shared, non-blocking model discovery state that feeds `ws::run_once` via a `watch` channel
/// and accepts live model updates from `SessionManager` (e.g. ACP `session/new`).
pub struct ModelDiscoveryStore {
    home: PathBuf,
    machine_id: String,
    state: Mutex<DiscoveryState>,
    installations_tx: watch::Sender<Vec<InstallationInfo>>,
    refresh_tx: mpsc::UnboundedSender<()>,
    refresh_rx: Mutex<Option<mpsc::UnboundedReceiver<()>>>,
}

impl ModelDiscoveryStore {
    /// Initializes immediately from `detect_clis()` + `<home>/model-cache.json` without
    /// blocking on any CLI model probe subprocesses.
    pub async fn new(home: PathBuf, machine_id: String) -> Result<Arc<Self>> {
        let detected = config::detect_clis().await;
        Self::with_detected(home, machine_id, detected)
    }

    pub fn with_detected(
        home: PathBuf,
        machine_id: String,
        detected: Vec<DetectedCli>,
    ) -> Result<Arc<Self>> {
        let cache = load_cache(&home);
        let initial =
            config::build_installations_from_detected(&home, &machine_id, &detected, &cache, &[])?;
        let (installations_tx, _) = watch::channel(initial);
        let (refresh_tx, refresh_rx) = mpsc::unbounded_channel();
        Ok(Arc::new(Self {
            home,
            machine_id,
            state: Mutex::new(DiscoveryState {
                detected,
                cache,
                local_models: Vec::new(),
            }),
            installations_tx,
            refresh_tx,
            refresh_rx: Mutex::new(Some(refresh_rx)),
        }))
    }

    pub fn subscribe(&self) -> watch::Receiver<Vec<InstallationInfo>> {
        self.installations_tx.subscribe()
    }

    pub fn current_installations(&self) -> Vec<InstallationInfo> {
        self.installations_tx.borrow().clone()
    }

    /// Requests an asynchronous background refresh (used on WS reconnect).
    pub fn trigger_refresh(&self) {
        let _ = self.refresh_tx.send(());
    }

    /// Records models observed live during a real harness session (such as ACP `session/new`),
    /// persisting to `<home>/model-cache.json` and notifying `ws::run_once` if anything changed.
    pub async fn record_live_models(&self, harness: &str, discovered: DiscoveredHarnessModels) {
        if harness == "claude" {
            return;
        }
        let mut state = self.state.lock().await;
        let Some(cli) = state
            .detected
            .iter()
            .find(|c| c.harness == harness)
            .cloned()
        else {
            return;
        };
        if state.cache.record(&cli, discovered) {
            self.persist_and_publish(&state);
        }
    }

    /// Runs one concurrent discovery pass across detected CLIs (`codex`, `opencode`, `agy`, `acp`)
    /// and local OpenAI-compatible endpoints. Probe failures/timeouts preserve the harness's
    /// last known cached models.
    pub async fn refresh_all(&self, sessions: &SessionManager, probe_timeout: Duration) {
        let detected = config::detect_clis().await;

        let codex_cli = detected.iter().find(|c| c.harness == "codex").cloned();
        let opencode_cli = detected.iter().find(|c| c.harness == "opencode").cloned();
        let agy_cli = detected.iter().find(|c| c.harness == "agy").cloned();
        let acp_cli = detected.iter().find(|c| c.harness == "acp").cloned();
        // Each ACP probe leaves a native session in the agent's own store (agy keeps a
        // conversation database per `session/new`), so probe only when nothing is cached for
        // this command and version; live `session/new` captures keep the cache current after that.
        let (agy_cached, acp_cached) = {
            let state = self.state.lock().await;
            let is_cached = |cli: &DetectedCli| {
                state
                    .cache
                    .models_for(cli)
                    .is_some_and(|entry| entry.binary_version == cli.version)
            };
            (
                agy_cli.as_ref().is_some_and(is_cached),
                acp_cli.as_ref().is_some_and(is_cached),
            )
        };
        let agy_cmd = agy_cli
            .as_ref()
            .filter(|_| !agy_cached)
            .map(|cli| (cli.binary.clone(), vec!["acp".to_owned()]));
        let acp_cmd = acp_cli
            .as_ref()
            .filter(|_| !acp_cached)
            .and_then(|_| config::acp_command());
        let local_endpoints = config::local_endpoints(&self.home);

        let codex_fut = async {
            match &codex_cli {
                Some(cli) => Some(probe_codex_models(&cli.binary, probe_timeout).await),
                None => None,
            }
        };
        let opencode_fut = async {
            match &opencode_cli {
                Some(cli) => Some(
                    match crate::driver::opencode_isolation_env(&self.home, None) {
                        Ok(env) => {
                            probe_opencode_models(
                                &cli.binary,
                                &env,
                                crate::driver::OPENCODE_ENV_REMOVE,
                                probe_timeout,
                            )
                            .await
                        }
                        Err(err) => Err(err),
                    },
                ),
                None => None,
            }
        };
        let agy_fut = async {
            match &agy_cmd {
                Some((program, args)) => Some(probe_acp_models(program, args, probe_timeout).await),
                None => None,
            }
        };
        let acp_fut = async {
            match &acp_cmd {
                Some((program, args)) => Some(probe_acp_models(program, args, probe_timeout).await),
                None => None,
            }
        };
        let local_fut = local_llm::discover_local_models(
            &local_endpoints,
            local_llm::DEFAULT_DISCOVERY_TIMEOUT,
        );

        let (codex_res, opencode_res, agy_res, acp_res, local_discovered) =
            tokio::join!(codex_fut, opencode_fut, agy_fut, acp_fut, local_fut);

        sessions
            .update_local_model_endpoints(local_discovered.model_endpoints)
            .await;

        let results = [
            (codex_cli, codex_res),
            (opencode_cli, opencode_res),
            (agy_cli, agy_res),
            (acp_cli, acp_res),
        ]
        .into_iter()
        .filter_map(|(cli, res)| Some((cli?, res?)))
        .collect();

        self.apply_refresh_results(detected, results, local_discovered.models)
            .await;
    }

    async fn apply_refresh_results(
        &self,
        detected: Vec<DetectedCli>,
        probe_results: Vec<(DetectedCli, Result<DiscoveredHarnessModels>)>,
        local_models: Vec<String>,
    ) {
        let mut state = self.state.lock().await;
        state.detected = detected;
        state.local_models = local_models;

        let mut cache_changed = false;

        for (cli, res) in probe_results {
            match res {
                Ok(discovered) => cache_changed |= state.cache.record(&cli, discovered),
                Err(err) => {
                    // Preserve last known cached models on probe failure or timeout.
                    let harness = cli.harness;
                    eprintln!("meridian-flow: model discovery for {harness} failed: {err:#}");
                }
            }
        }

        if cache_changed && let Err(err) = save_cache(&self.home, &state.cache) {
            eprintln!("meridian-flow: failed saving model cache: {err:#}");
        }
        self.publish_installations(&state);
    }

    fn persist_and_publish(&self, state: &DiscoveryState) {
        if let Err(err) = save_cache(&self.home, &state.cache) {
            eprintln!("meridian-flow: failed saving model cache: {err:#}");
        }
        self.publish_installations(state);
    }

    fn publish_installations(&self, state: &DiscoveryState) {
        let next = match config::build_installations_from_detected(
            &self.home,
            &self.machine_id,
            &state.detected,
            &state.cache,
            &state.local_models,
        ) {
            Ok(insts) => insts,
            Err(err) => {
                eprintln!("meridian-flow: failed building installations: {err:#}");
                return;
            }
        };
        if *self.installations_tx.borrow() != next {
            self.installations_tx.send_replace(next);
        }
    }

    /// Spawns the background refresh loop: runs immediately after startup, then refreshes
    /// periodically (`DEFAULT_REFRESH_INTERVAL`), on `SIGHUP` (Unix), and on explicit
    /// `trigger_refresh()` calls (e.g. WS reconnect), shutting down cleanly on `shutdown_rx`.
    pub fn spawn_refresh_loop(
        self: &Arc<Self>,
        sessions: Arc<SessionManager>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let store = Arc::clone(self);
        tokio::spawn(async move {
            let mut refresh_rx = store.refresh_rx.lock().await.take();

            // Immediate startup probe pass (cancellable on shutdown).
            if *shutdown_rx.borrow() {
                return;
            }
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                }
                _ = store.refresh_all(&sessions, DEFAULT_PROBE_TIMEOUT) => {}
            }

            let mut periodic = tokio::time::interval(DEFAULT_REFRESH_INTERVAL);
            periodic.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            periodic.tick().await; // consume immediate tick

            #[cfg(unix)]
            let mut sighup =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

            loop {
                if *shutdown_rx.borrow() {
                    break;
                }

                let should_refresh = tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        false
                    }
                    _ = periodic.tick() => true,
                    res = async {
                        match refresh_rx.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if res.is_none() {
                            refresh_rx = None;
                            false
                        } else {
                            // Drain coalesced refresh triggers.
                            if let Some(rx) = refresh_rx.as_mut() {
                                while rx.try_recv().is_ok() {}
                            }
                            true
                        }
                    }
                    _ = async {
                        #[cfg(unix)]
                        {
                            match sighup.as_mut() {
                                Some(s) => {
                                    let _ = s.recv().await;
                                }
                                None => std::future::pending::<()>().await,
                            }
                        }
                        #[cfg(not(unix))]
                        {
                            std::future::pending::<()>().await
                        }
                    } => true,
                };

                if should_refresh {
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _ = store.refresh_all(&sessions, DEFAULT_PROBE_TIMEOUT) => {}
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[test]
    fn parse_codex_model_list_filters_hidden_dedupes_and_extracts_display_names() {
        let mut seen = HashSet::new();
        let mut out = DiscoveredHarnessModels::default();

        let page1 = json!({
            "data": [
                { "id": "  gpt-5.4  ", "displayName": "  GPT-5.4  ", "hidden": false },
                { "id": "secret-internal", "displayName": "Hidden", "hidden": true },
                { "model": "o4-mini", "displayName": "" },
                { "id": "gpt-5.4", "displayName": "Duplicate Ignored" }
            ],
            "nextCursor": "cursor_2"
        });
        let cursor = parse_codex_model_list_page(&page1, &mut seen, &mut out);
        assert_eq!(cursor.as_deref(), Some("cursor_2"));

        let page2 = json!({
            "data": [
                { "id": "gpt-5.4-codex", "displayName": "GPT-5.4 Codex" }
            ],
            "nextCursor": null
        });
        let cursor2 = parse_codex_model_list_page(&page2, &mut seen, &mut out);
        assert_eq!(cursor2, None);

        assert_eq!(out.models, vec!["gpt-5.4", "o4-mini", "gpt-5.4-codex"]);
        assert_eq!(
            out.model_names,
            BTreeMap::from([
                ("gpt-5.4".into(), "GPT-5.4".into()),
                ("gpt-5.4-codex".into(), "GPT-5.4 Codex".into()),
            ])
        );
    }

    #[test]
    fn parse_opencode_models_strips_ansi_filters_malformed_and_dedupes() {
        let raw = "\
\x1b[32mopencode-go/claude-sonnet-5-5\x1b[0m
  
not-a-provider-model
/missing-provider
missing-model/
has space/in-id
\x1b[1;34mopenai/gpt-5.4\x1b[0m
opencode-go/claude-sonnet-5-5
anthropic/claude-opus-5-5
\x1b]0;window title\x07google/gemini-4-neon
";
        let parsed = parse_opencode_models_output(raw);
        assert_eq!(
            parsed.models,
            vec![
                "opencode-go/claude-sonnet-5-5",
                "openai/gpt-5.4",
                "anthropic/claude-opus-5-5",
                "google/gemini-4-neon",
            ]
        );
        assert!(parsed.model_names.is_empty());
    }

    #[test]
    fn disk_cache_atomic_write_roundtrips_and_tolerates_corrupt_or_missing_files() {
        let dir = tempfile::tempdir().unwrap();

        // Missing file -> empty cache.
        assert_eq!(load_cache(dir.path()), ModelCache::default());

        // Corrupt / half-written file -> empty cache (never fails).
        fs::write(cache_path(dir.path()), b"{\"harnesses\":{\"codex\":{\"mod").unwrap();
        assert_eq!(load_cache(dir.path()), ModelCache::default());

        // Empty file -> empty cache.
        fs::write(cache_path(dir.path()), b"   \n").unwrap();
        assert_eq!(load_cache(dir.path()), ModelCache::default());

        // Valid atomic write -> roundtrips cleanly.
        let mut cache = ModelCache::default();
        cache.harnesses.insert(
            "codex".into(),
            CachedHarnessModels {
                binary: Some("codex".into()),
                binary_version: Some("codex-cli 0.179.0".into()),
                discovered_at_unix_secs: 1_700_000_000,
                models: vec!["gpt-5.4".into(), "o4-mini".into()],
                model_names: BTreeMap::from([("gpt-5.4".into(), "GPT-5.4".into())]),
            },
        );
        save_cache(dir.path(), &cache).unwrap();
        let reloaded = load_cache(dir.path());
        assert_eq!(reloaded, cache);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_codex_paginates_and_cleans_up_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_executable_script(
            dir.path(),
            "fake-codex",
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      echo '{"id":1,"result":{"userAgent":"fake-codex"}}'
      ;;
    *'"method":"model/list"'*'"cursor":"p2"'*)
      echo '{"id":3,"result":{"data":[{"id":"m-two","displayName":"Model Two"}],"nextCursor":null}}'
      ;;
    *'"method":"model/list"'*)
      echo '{"id":2,"result":{"data":[{"id":"m-one","displayName":"Model One"},{"id":"m-hid","hidden":true}],"nextCursor":"p2"}}'
      ;;
  esac
done
"#,
        );

        let discovered = probe_codex_models(script.to_str().unwrap(), Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(discovered.models, vec!["m-one", "m-two"]);
        assert_eq!(
            discovered.model_names,
            BTreeMap::from([
                ("m-one".into(), "Model One".into()),
                ("m-two".into(), "Model Two".into()),
            ])
        );

        // Hanging process must time out and be killed cleanly.
        let sleeper = write_executable_script(dir.path(), "hang-codex", "#!/bin/sh\nsleep 30\n");
        let err = probe_codex_models(sleeper.to_str().unwrap(), Duration::from_millis(120))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "got {err:#}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_opencode_parses_output_and_cleans_up_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_executable_script(
            dir.path(),
            "fake-opencode",
            "#!/bin/sh\nprintf '\\033[36mopenai/gpt-5.4\\033[0m\\n\\nignored line\\nanthropic/claude-opus-5-5\\nopenai/gpt-5.4\\n'\n",
        );

        let discovered = probe_opencode_models(
            script.to_str().unwrap(),
            &BTreeMap::new(),
            &[],
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(
            discovered.models,
            vec!["openai/gpt-5.4", "anthropic/claude-opus-5-5"]
        );

        // Runs under the launch environment: overrides applied, removed keys absent.
        let env_script = write_executable_script(
            dir.path(),
            "env-opencode",
            "#!/bin/sh\nprintf 'mark/%s\\nhome/%s\\n' \"$PROBE_MARK\" \"${HOME:-unset}\"\n",
        );
        let env = BTreeMap::from([("PROBE_MARK".to_owned(), OsString::from("set"))]);
        let discovered = probe_opencode_models(
            env_script.to_str().unwrap(),
            &env,
            &["HOME"],
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(discovered.models, vec!["mark/set", "home/unset"]);

        let sleeper = write_executable_script(dir.path(), "hang-opencode", "#!/bin/sh\nsleep 30\n");
        let err = probe_opencode_models(
            sleeper.to_str().unwrap(),
            &BTreeMap::new(),
            &[],
            Duration::from_millis(120),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "got {err:#}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_acp_parses_session_new_and_cleans_up_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_executable_script(
            dir.path(),
            "fake-acp",
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
      ;;
    *'"method":"session/new"'*)
      echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","models":{"availableModels":[{"modelId":"expanded-high","name":"Expanded"}]},"configOptions":[{"id":"model","category":"model","options":[{"value":"gemini-4-neon","name":"Gemini Neon"},{"value":"claude-opus-5-5","name":"Claude Opus 5.5"}]}]}}'
      ;;
  esac
done
"#,
        );

        let discovered = probe_acp_models(script.to_str().unwrap(), &[], Duration::from_secs(3))
            .await
            .unwrap();
        assert_eq!(discovered.models, vec!["gemini-4-neon", "claude-opus-5-5"]);
        assert_eq!(
            discovered.model_names,
            BTreeMap::from([
                ("claude-opus-5-5".into(), "Claude Opus 5.5".into()),
                ("gemini-4-neon".into(), "Gemini Neon".into()),
            ])
        );

        let sleeper = write_executable_script(dir.path(), "hang-acp", "#!/bin/sh\nsleep 30\n");
        let err = probe_acp_models(sleeper.to_str().unwrap(), &[], Duration::from_millis(120))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"), "got {err:#}");
    }

    #[tokio::test]
    async fn store_preserves_cached_models_on_probe_failure_and_updates_on_live_capture() {
        let dir = tempfile::tempdir().unwrap();
        let mut seed_cache = ModelCache::default();
        seed_cache.harnesses.insert(
            "codex".into(),
            CachedHarnessModels {
                binary: Some("codex".into()),
                binary_version: Some("0.179".into()),
                discovered_at_unix_secs: 100,
                models: vec!["gpt-5.4".into()],
                model_names: BTreeMap::from([("gpt-5.4".into(), "GPT-5.4".into())]),
            },
        );
        save_cache(dir.path(), &seed_cache).unwrap();

        let detected = vec![
            DetectedCli {
                harness: "codex",
                binary: "codex".into(),
                version: Some("0.179".into()),
                verified_isolation: false,
            },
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
            DetectedCli {
                harness: "claude",
                binary: "claude".into(),
                version: Some("2.1.0".into()),
                verified_isolation: true,
            },
        ];

        let store = ModelDiscoveryStore::with_detected(
            dir.path().to_path_buf(),
            "mach_1".into(),
            detected.clone(),
        )
        .unwrap();
        let mut rx = store.subscribe();

        // Initial installations immediately include cached codex models, and no claude models.
        let init = rx.borrow_and_update().clone();
        let codex_init = init.iter().find(|i| i.harness == "codex").unwrap();
        assert_eq!(codex_init.capabilities.models, Some(vec!["gpt-5.4".into()]));
        let claude_init = init.iter().find(|i| i.harness == "claude").unwrap();
        assert_eq!(claude_init.capabilities.models, None);

        // Simulated failed codex probe preserves cached codex models and does not trigger change.
        store
            .apply_refresh_results(
                detected.clone(),
                vec![(detected[0].clone(), Err(anyhow::anyhow!("timeout")))],
                vec![],
            )
            .await;
        assert!(!rx.has_changed().unwrap());
        let after_fail = store.current_installations();
        let codex_after = after_fail.iter().find(|i| i.harness == "codex").unwrap();
        assert_eq!(
            codex_after.capabilities.models,
            Some(vec!["gpt-5.4".into()])
        );

        // Live agy session/new capture updates cache under "agy" without touching "acp".
        store
            .record_live_models(
                "agy",
                DiscoveredHarnessModels {
                    models: vec!["gemini-4-neon".into()],
                    model_names: BTreeMap::from([("gemini-4-neon".into(), "Gemini Neon".into())]),
                },
            )
            .await;
        assert!(rx.has_changed().unwrap());
        let updated = rx.borrow_and_update().clone();
        let agy_inst = updated.iter().find(|i| i.harness == "agy").unwrap();
        assert_eq!(
            agy_inst.capabilities.models,
            Some(vec!["gemini-4-neon".into()])
        );
        assert_eq!(
            agy_inst.capabilities.model_names,
            BTreeMap::from([("gemini-4-neon".into(), "Gemini Neon".into())])
        );
        let acp_before = updated.iter().find(|i| i.harness == "acp").unwrap();
        assert_eq!(acp_before.capabilities.models, None);

        // Live custom ACP session/new capture updates cache under "acp" independently.
        store
            .record_live_models(
                "acp",
                DiscoveredHarnessModels {
                    models: vec!["custom-model".into()],
                    model_names: BTreeMap::from([("custom-model".into(), "Custom Model".into())]),
                },
            )
            .await;
        assert!(rx.has_changed().unwrap());
        let updated = rx.borrow_and_update().clone();
        let acp_inst = updated.iter().find(|i| i.harness == "acp").unwrap();
        assert_eq!(
            acp_inst.capabilities.models,
            Some(vec!["custom-model".into()])
        );
        assert_eq!(
            acp_inst.capabilities.model_names,
            BTreeMap::from([("custom-model".into(), "Custom Model".into())])
        );

        // Persisted on disk under distinct keys.
        let on_disk = load_cache(dir.path());
        assert_eq!(
            on_disk.harnesses["agy"].models,
            vec!["gemini-4-neon".to_owned()]
        );
        assert_eq!(
            on_disk.harnesses["acp"].models,
            vec!["custom-model".to_owned()]
        );
    }

    #[test]
    fn cached_models_apply_only_to_the_command_they_came_from() {
        let acp = |command: &str, version: &str| DetectedCli {
            harness: "acp",
            binary: command.into(),
            version: Some(version.into()),
            verified_isolation: false,
        };
        let discovered = DiscoveredHarnessModels {
            models: vec!["model-a".into()],
            model_names: BTreeMap::new(),
        };
        let mut cache = ModelCache::default();
        assert!(cache.record(&acp("npx agent-a", "11.0.0"), discovered.clone()));
        assert!(!cache.record(&acp("npx agent-a", "11.0.0"), discovered));

        assert!(cache.models_for(&acp("npx agent-a", "11.1.0")).is_some());
        assert!(cache.models_for(&acp("npx agent-b", "11.0.0")).is_none());
    }
}
