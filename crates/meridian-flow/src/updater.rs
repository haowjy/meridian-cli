//! Atomic-rename self-updater.
//!
//! On Unix, stages a temp file in the same directory and atomically renames
//! over `current_exe`. On Windows, renames the running executable aside to
//! `.old.exe` before placing the new binary, and cleans up `.old.exe` on next
//! startup.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::session::SessionManager;

pub const DEFAULT_AUTO_UPDATE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
pub const DEFAULT_IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Update manifest served at `MERIDIAN_FLOW_UPDATE_URL`.
///
/// Both `url` and `holder_url` point directly to raw platform binaries (for example
/// `meridian-flow-<target>[.exe]` and `meridian-hold-<target>[.exe]`), not `.tar.gz`/`.zip`
/// archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    /// Direct URL to the raw `meridian-flow` binary.
    pub url: String,
    /// Hex-encoded SHA-256 of the raw `meridian-flow` binary.
    pub sha256: String,
    /// Optional direct URL to the raw sibling `meridian-hold` binary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_url: Option<String>,
    /// Hex-encoded SHA-256 of the raw sibling `meridian-hold` binary (required when `holder_url` is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_sha256: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AutoUpdateConfig {
    pub update_url: String,
    pub current_version: String,
    pub current_exe: PathBuf,
    pub poll_interval: Duration,
    pub idle_poll_interval: Duration,
}

/// Parses a `major.minor.patch` semver triple (ignoring any leading `v` or pre-release suffix).
fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

pub fn old_binary_path(current_exe: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        current_exe.with_extension("old.exe")
    }
    #[cfg(not(windows))]
    {
        current_exe.with_extension("old")
    }
}

pub fn sibling_holder_path(current_exe: &Path) -> Option<PathBuf> {
    let parent = current_exe.parent()?;
    #[cfg(windows)]
    {
        Some(parent.join("meridian-hold.exe"))
    }
    #[cfg(not(windows))]
    {
        Some(parent.join("meridian-hold"))
    }
}

/// Removes any `.old.exe` left behind by a previous Windows rename-aside update.
pub fn cleanup_old_binary(current_exe: &Path) {
    let old = old_binary_path(current_exe);
    if old.exists() {
        let _ = fs::remove_file(&old);
    }
    if let Some(holder) = sibling_holder_path(current_exe) {
        let old_holder = old_binary_path(&holder);
        if old_holder.exists() {
            let _ = fs::remove_file(&old_holder);
        }
    }
}

/// Stages `new_binary` in `current_exe`'s directory and atomically replaces `current_exe`.
pub fn stage_and_swap(new_binary: &Path, current_exe: &Path) -> Result<()> {
    ensure!(
        new_binary.is_file(),
        "update binary does not exist: {}",
        new_binary.display()
    );
    let parent = current_exe
        .parent()
        .context("current executable has no parent directory")?;
    let staged = parent.join(format!(
        ".meridian-flow-update-{}.tmp",
        uuid::Uuid::new_v4()
    ));
    fs::copy(new_binary, &staged)
        .with_context(|| format!("staging update to {}", staged.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
        fs::rename(&staged, current_exe)?;
    }

    #[cfg(windows)]
    {
        let old = old_binary_path(current_exe);
        let _ = fs::remove_file(&old);
        if current_exe.exists() {
            fs::rename(current_exe, &old)?;
        }
        if let Err(err) = fs::rename(&staged, current_exe) {
            let _ = fs::rename(&old, current_exe);
            return Err(err.into());
        }
    }

    Ok(())
}

/// Spawns the background daemon idle-only auto-update loop using the default 6-hour poll interval.
pub fn spawn_auto_update_loop(
    update_url: String,
    sessions: Arc<SessionManager>,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let current_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("meridian-flow"));
    spawn_auto_update_loop_with_config(
        AutoUpdateConfig {
            update_url,
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            current_exe,
            poll_interval: DEFAULT_AUTO_UPDATE_INTERVAL,
            idle_poll_interval: DEFAULT_IDLE_POLL_INTERVAL,
        },
        sessions,
        shutdown_tx,
        shutdown_rx,
    )
}

/// Spawns the background daemon idle-only auto-update loop with explicit configuration (for tests).
pub fn spawn_auto_update_loop_with_config(
    cfg: AutoUpdateConfig,
    sessions: Arc<SessionManager>,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
        else {
            return;
        };

        let mut tick = tokio::time::interval(cfg.poll_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = tick.tick() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    match try_download_update(&client, &cfg).await {
                        Ok(Some(staged)) => {
                            let became_idle = wait_until_idle(
                                &sessions,
                                cfg.idle_poll_interval,
                                &mut shutdown_rx,
                            )
                            .await;
                            if !became_idle {
                                staged.cleanup();
                                break;
                            }
                            let swap_res = apply_staged_update(&staged, &cfg.current_exe);
                            staged.cleanup();
                            match swap_res {
                                Ok(()) => {
                                    eprintln!(
                                        "meridian-flow: applied update to v{}; triggering graceful restart.",
                                        staged.version
                                    );
                                    let _ = shutdown_tx.send(true);
                                    break;
                                }
                                Err(err) => {
                                    eprintln!("meridian-flow: auto-update swap failed: {err:#}");
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            eprintln!("meridian-flow: auto-update check failed: {err:#}");
                        }
                    }
                }
            }
        }
    })
}

struct StagedUpdate {
    version: String,
    flow_download: PathBuf,
    holder_download: Option<PathBuf>,
}

impl StagedUpdate {
    fn cleanup(&self) {
        let _ = fs::remove_file(&self.flow_download);
        if let Some(holder) = &self.holder_download {
            let _ = fs::remove_file(holder);
        }
    }
}

fn apply_staged_update(staged: &StagedUpdate, current_exe: &Path) -> Result<()> {
    if let Some(holder_download) = &staged.holder_download {
        let holder_target = sibling_holder_path(current_exe)
            .context("current executable has no parent directory for sibling meridian-hold")?;
        stage_and_swap(holder_download, &holder_target)
            .context("swapping sibling meridian-hold binary")?;
    }
    stage_and_swap(&staged.flow_download, current_exe).context("swapping meridian-flow binary")?;
    Ok(())
}

async fn download_and_verify(
    client: &reqwest::Client,
    url: &str,
    expected_sha256: &str,
    parent: &Path,
    prefix: &str,
) -> Result<PathBuf> {
    let bin_resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("downloading update binary {url}"))?;
    ensure!(
        bin_resp.status().is_success(),
        "update binary download {url} returned HTTP {}",
        bin_resp.status()
    );
    let bytes = bin_resp
        .bytes()
        .await
        .with_context(|| format!("reading update binary bytes from {url}"))?;

    let actual_sha = hex::encode(Sha256::digest(&bytes));
    let expected_sha = expected_sha256.trim().to_ascii_lowercase();
    ensure!(
        actual_sha == expected_sha,
        "update SHA256 mismatch for {url}: expected {expected_sha}, got {actual_sha}"
    );

    let download_path = parent.join(format!(".{prefix}-download-{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&download_path, &bytes)
        .with_context(|| format!("writing staged download to {}", download_path.display()))?;
    Ok(download_path)
}

async fn try_download_update(
    client: &reqwest::Client,
    cfg: &AutoUpdateConfig,
) -> Result<Option<StagedUpdate>> {
    let resp = client
        .get(&cfg.update_url)
        .send()
        .await
        .with_context(|| format!("fetching update manifest {}", cfg.update_url))?;
    ensure!(
        resp.status().is_success(),
        "update manifest returned HTTP {}",
        resp.status()
    );
    let manifest: UpdateManifest = resp.json().await.context("parsing update manifest JSON")?;
    if !is_newer_version(&cfg.current_version, &manifest.version) {
        return Ok(None);
    }

    let parent = cfg
        .current_exe
        .parent()
        .context("current executable has no parent directory")?;
    let flow_download = download_and_verify(
        client,
        &manifest.url,
        &manifest.sha256,
        parent,
        "meridian-flow",
    )
    .await?;

    let holder_download = if let Some(holder_url) = manifest.holder_url.as_deref() {
        let Some(holder_sha) = manifest.holder_sha256.as_deref() else {
            let _ = fs::remove_file(&flow_download);
            anyhow::bail!("update manifest sets holder_url without holder_sha256");
        };
        match download_and_verify(client, holder_url, holder_sha, parent, "meridian-hold").await {
            Ok(path) => Some(path),
            Err(err) => {
                let _ = fs::remove_file(&flow_download);
                return Err(err);
            }
        }
    } else {
        None
    };

    Ok(Some(StagedUpdate {
        version: manifest.version,
        flow_download,
        holder_download,
    }))
}

async fn wait_until_idle(
    sessions: &SessionManager,
    poll_interval: Duration,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> bool {
    loop {
        if *shutdown_rx.borrow() {
            return false;
        }
        if !sessions.has_active_or_queued_turns().await {
            return true;
        }
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return false;
                }
            }
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        mcp_proxy::McpRouter,
        outbox::TurnOutbox,
        session::{
            DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_IDLE_CAP, DEFAULT_WARM_TTL, OpenSessionSpec,
            ProcessHandle, ProcessSpawner, PromptSpec, SessionConfig, SpawnSpec,
        },
    };
    use meridian_harness::{HolderAction, LogRecord};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::{Mutex, mpsc},
    };

    struct DummySpawner {
        log_txs: std::sync::Mutex<Vec<mpsc::UnboundedSender<LogRecord>>>,
    }
    impl DummySpawner {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                log_txs: std::sync::Mutex::new(Vec::new()),
            })
        }
        fn finish_all(&self) {
            for tx in self.log_txs.lock().unwrap().drain(..) {
                let _ = tx.send(LogRecord::Exit(meridian_harness::Exit {
                    code: Some(0),
                    signal: None,
                    incomplete_cleanup: false,
                }));
            }
        }
    }
    impl ProcessSpawner for DummySpawner {
        fn spawn(
            &self,
            _spec: SpawnSpec,
            log_tx: mpsc::UnboundedSender<LogRecord>,
        ) -> Result<ProcessHandle> {
            self.log_txs.lock().unwrap().push(log_tx);
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HolderAction>();
            tokio::spawn(async move { while cmd_rx.recv().await.is_some() {} });
            Ok(ProcessHandle { cmd_tx })
        }
    }

    #[test]
    fn updater_swaps_binary_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("meridian-flow");
        let next = dir.path().join("meridian-flow-new");
        fs::write(&current, b"old-bin").unwrap();
        fs::write(&next, b"new-bin").unwrap();

        stage_and_swap(&next, &current).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"new-bin");
    }

    #[test]
    fn semver_comparison_handles_v_prefix() {
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
    }

    #[tokio::test]
    async fn auto_update_defers_while_active_or_unwinding_and_swaps_flow_and_holder_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let current_exe = dir.path().join("meridian-flow");
        let current_holder = sibling_holder_path(&current_exe).unwrap();
        fs::write(&current_exe, b"old-daemon-bin").unwrap();
        fs::write(&current_holder, b"old-holder-bin").unwrap();

        let new_bytes = b"new-daemon-bin-v0.2.0".to_vec();
        let new_sha = hex::encode(Sha256::digest(&new_bytes));
        let new_holder_bytes = b"new-holder-bin-v0.2.0".to_vec();
        let new_holder_sha = hex::encode(Sha256::digest(&new_holder_bytes));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let manifest_url = format!("http://{addr}/manifest.json");
        let bin_url = format!("http://{addr}/meridian-flow-bin");
        let holder_url = format!("http://{addr}/meridian-hold-bin");

        let bin_for_srv = new_bytes.clone();
        let holder_for_srv = new_holder_bytes.clone();
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /manifest.json ") {
                    let body = serde_json::to_string(&UpdateManifest {
                        version: "0.2.0".into(),
                        url: bin_url.clone(),
                        sha256: new_sha.clone(),
                        holder_url: Some(holder_url.clone()),
                        holder_sha256: Some(new_holder_sha.clone()),
                    })
                    .unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else if req.starts_with("GET /meridian-flow-bin ") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bin_for_srv.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(&bin_for_srv).await.unwrap();
                } else if req.starts_with("GET /meridian-hold-bin ") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        holder_for_srv.len()
                    );
                    sock.write_all(hdr.as_bytes()).await.unwrap();
                    sock.write_all(&holder_for_srv).await.unwrap();
                }
            }
        });

        let spawner = DummySpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let sessions = SessionManager::new(
            SessionConfig {
                home: dir.path().to_path_buf(),
                machine_id: "mach_upd".into(),
                proxy_exe: current_exe.clone(),
                daemon_ipc: "unused".into(),
                unwind_timeout: DEFAULT_UNWIND_TIMEOUT,
                warm_ttl: DEFAULT_WARM_TTL,
                warm_idle_cap: DEFAULT_WARM_IDLE_CAP,
            },
            spawner.clone(),
            Arc::clone(&outbox),
            McpRouter::new(),
        );

        // Start an active turn so `sessions.has_active_or_queued_turns()` is true.
        sessions
            .open_session(OpenSessionSpec {
                thread_id: "thr_upd".into(),
                harness: "claude".into(),
                cwd_key: "novel/thr_upd".into(),
                agent_prompt: "test".into(),
                skills: vec![],
                resume_session_id: None,
            })
            .await
            .unwrap();
        sessions
            .prompt(PromptSpec {
                thread_id: "thr_upd".into(),
                turn_id: "turn_upd".into(),
                prompt: "busy".into(),
                prior_conversation: None,
                model: None,
                effort: None,
            })
            .await
            .unwrap();
        assert!(sessions.has_active_or_queued_turns().await);

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = spawn_auto_update_loop_with_config(
            AutoUpdateConfig {
                update_url: manifest_url,
                current_version: "0.1.0".into(),
                current_exe: current_exe.clone(),
                poll_interval: Duration::from_secs(60),
                idle_poll_interval: Duration::from_millis(20),
            },
            Arc::clone(&sessions),
            shutdown_tx,
            shutdown_rx.clone(),
        );

        // Wait for manifest + both binary downloads to finish, while turn is still active.
        server.await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            fs::read(&current_exe).unwrap(),
            b"old-daemon-bin",
            "auto-update must NOT swap binary while a turn is active"
        );
        assert!(
            !*shutdown_rx.borrow(),
            "must NOT signal shutdown while busy"
        );

        // Cancel transitions to Unwinding — auto-update must STILL defer during unwind!
        sessions.cancel("thr_upd", "turn_upd").await.unwrap();
        assert!(sessions.has_active_or_queued_turns().await);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(
            fs::read(&current_exe).unwrap(),
            b"old-daemon-bin",
            "auto-update must NOT swap binary while a session is unwinding"
        );

        // Finish the unwinding process so the daemon becomes genuinely idle.
        spawner.finish_all();
        for _ in 0..50 {
            if !sessions.has_active_or_queued_turns().await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!sessions.has_active_or_queued_turns().await);

        // Auto-updater should now swap BOTH meridian-hold and meridian-flow and signal shutdown!
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("auto-update loop should finish after swap")
            .unwrap();

        assert_eq!(fs::read(&current_exe).unwrap(), new_bytes);
        assert_eq!(fs::read(&current_holder).unwrap(), new_holder_bytes);
        assert!(
            *shutdown_rx.borrow(),
            "must signal graceful shutdown after swap"
        );
    }
}
