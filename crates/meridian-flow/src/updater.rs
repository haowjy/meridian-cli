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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub url: String,
    pub sha256: String,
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

/// Removes any `.old.exe` left behind by a previous Windows rename-aside update.
pub fn cleanup_old_binary(current_exe: &Path) {
    let old = old_binary_path(current_exe);
    if old.exists() {
        let _ = fs::remove_file(&old);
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
                        Ok(Some((version, download_path))) => {
                            let became_idle = wait_until_idle(
                                &sessions,
                                cfg.idle_poll_interval,
                                &mut shutdown_rx,
                            )
                            .await;
                            if !became_idle {
                                let _ = fs::remove_file(&download_path);
                                break;
                            }
                            let swap_res = stage_and_swap(&download_path, &cfg.current_exe);
                            let _ = fs::remove_file(&download_path);
                            match swap_res {
                                Ok(()) => {
                                    eprintln!(
                                        "meridian-flow: applied update to v{version}; triggering graceful restart."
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

async fn try_download_update(
    client: &reqwest::Client,
    cfg: &AutoUpdateConfig,
) -> Result<Option<(String, PathBuf)>> {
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

    let bin_resp = client
        .get(&manifest.url)
        .send()
        .await
        .with_context(|| format!("downloading update binary {}", manifest.url))?;
    ensure!(
        bin_resp.status().is_success(),
        "update binary download returned HTTP {}",
        bin_resp.status()
    );
    let bytes = bin_resp
        .bytes()
        .await
        .context("reading update binary bytes")?;

    let actual_sha = hex::encode(Sha256::digest(&bytes));
    let expected_sha = manifest.sha256.trim().to_ascii_lowercase();
    ensure!(
        actual_sha == expected_sha,
        "update SHA256 mismatch: expected {expected_sha}, got {actual_sha}"
    );

    let parent = cfg
        .current_exe
        .parent()
        .context("current executable has no parent directory")?;
    let download_path = parent.join(format!(
        ".meridian-flow-download-{}.tmp",
        uuid::Uuid::new_v4()
    ));
    fs::write(&download_path, &bytes)
        .with_context(|| format!("writing staged download to {}", download_path.display()))?;
    Ok(Some((manifest.version, download_path)))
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
        if sessions.active_turns().await.is_empty() {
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

    struct DummySpawner;
    impl ProcessSpawner for DummySpawner {
        fn spawn(
            &self,
            _spec: SpawnSpec,
            log_tx: mpsc::UnboundedSender<LogRecord>,
        ) -> Result<ProcessHandle> {
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HolderAction>();
            tokio::spawn(async move {
                let _keep_log_open = log_tx;
                while cmd_rx.recv().await.is_some() {}
            });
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
    async fn auto_update_defers_while_active_turns_exist_and_swaps_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let current_exe = dir.path().join("meridian-flow");
        fs::write(&current_exe, b"old-daemon-bin").unwrap();

        let new_bytes = b"new-daemon-bin-v0.2.0".to_vec();
        let new_sha = hex::encode(Sha256::digest(&new_bytes));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let manifest_url = format!("http://{addr}/manifest.json");
        let bin_url = format!("http://{addr}/meridian-flow-bin");

        let bin_for_srv = new_bytes.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /manifest.json ") {
                    let body = serde_json::to_string(&UpdateManifest {
                        version: "0.2.0".into(),
                        url: bin_url.clone(),
                        sha256: new_sha.clone(),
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
                }
            }
        });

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
            Arc::new(DummySpawner),
            Arc::clone(&outbox),
            McpRouter::new(),
        );

        // Start an active turn so `sessions.active_turns()` is non-empty.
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
        assert!(!sessions.active_turns().await.is_empty());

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

        // Wait for manifest + binary download to finish, while turn is still active.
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

        // Cancel the active turn so daemon becomes idle.
        sessions.cancel("thr_upd", "turn_upd").await.unwrap();
        assert!(sessions.active_turns().await.is_empty());

        // Auto-updater should now swap and signal shutdown!
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("auto-update loop should finish after swap")
            .unwrap();

        assert_eq!(fs::read(&current_exe).unwrap(), new_bytes);
        assert!(
            *shutdown_rx.borrow(),
            "must signal graceful shutdown after swap"
        );
    }
}
