use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use clap::{Parser, Subcommand};
use tokio::sync::Mutex;

use meridian_flow::{
    auth, config, hook_guard, keychain, local_llm, mcp_proxy,
    model_discovery::{self, ModelDiscoveryStore},
    outbox::TurnOutbox,
    service,
    session::{
        self, DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_IDLE_CAP, DEFAULT_WARM_TTL,
        HolderProcessSpawner, SessionConfig, SessionManager,
    },
    updater,
    ws::{self, WsClientConfig, WsSessionOutcome},
};

#[derive(Parser)]
#[command(
    name = "meridian-flow",
    version,
    about = "Meridian Flow local CLI runner daemon and MCP proxy"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the local runner daemon connected to Meridian Flow over outbound WSS.
    Daemon {
        #[arg(long, default_value = config::DEFAULT_SERVER_URL)]
        server: String,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        dev_token: Option<String>,
    },
    /// Thin stdio MCP forwarder invoked by local CLIs.
    McpProxy {
        #[arg(long)]
        thread: String,
        #[arg(long)]
        socket: String,
    },
    /// Internal PreToolUse hook guard invoked by local CLIs (e.g. agy).
    #[command(hide = true)]
    HookGuard {
        #[arg(long)]
        harness: String,
    },
    /// Sign in with WorkOS AuthKit OAuth + PKCE and save tokens in the OS Keychain.
    Login {
        #[arg(long, default_value = config::DEFAULT_SERVER_URL)]
        server: String,
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Clear saved OAuth tokens from the OS Keychain.
    Logout {
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Show machineId, login state, detected CLIs, and background service status.
    Status {
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Install, remove, or inspect the OS background service.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Atomic-rename self-updater.
    Update {
        #[arg(long)]
        binary: Option<PathBuf>,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Subcommand)]
enum ServiceAction {
    Install {
        #[arg(long, default_value = config::DEFAULT_SERVER_URL)]
        server: String,
        #[arg(long)]
        home: Option<PathBuf>,
    },
    Uninstall,
    Status,
}

#[tokio::main]
async fn main() -> Result<()> {
    if let Ok(exe) = std::env::current_exe() {
        updater::cleanup_old_binary(&exe);
    }

    let cli = Cli::parse();
    match cli.command {
        Command::McpProxy { thread, socket } => mcp_proxy::run_proxy(thread, socket).await,
        Command::HookGuard { harness } => hook_guard::run(&harness),
        Command::Login { server, home } => {
            let home = resolve_home(home)?;
            let tokens = auth::login(&home, &server).await?;
            println!("Signed in to {}.", tokens.server_url);
            Ok(())
        }
        Command::Logout { home } => {
            let home = resolve_home(home)?;
            keychain::delete_tokens(&home)?;
            println!("Cleared saved Meridian Flow credentials.");
            Ok(())
        }
        Command::Status { home } => {
            let home = resolve_home(home)?;
            let machine_id = config::load_or_create_machine_id(&home)?;
            let logged_in = keychain::load_tokens(&home)?.is_some();
            let clis = config::detect_clis();
            let model_cache = model_discovery::load_cache(&home);
            let local_models = local_llm::discover_local_models(
                &config::local_endpoints(&home),
                local_llm::DEFAULT_DISCOVERY_TIMEOUT,
            )
            .await;
            let svc = service::status().unwrap_or_else(|e| format!("unavailable ({e})"));
            println!("machineId:   {machine_id}");
            println!("machineName: {}", config::machine_name());
            println!("home:        {}", home.display());
            println!("loggedIn:    {logged_in}");
            println!("service:     {svc}");
            if clis.is_empty() {
                println!("clis:        none detected");
            } else {
                println!("clis:");
                for cli in clis {
                    println!(
                        "  - {} ({}) version={} verifiedIsolation={}",
                        cli.harness,
                        cli.binary,
                        cli.version.as_deref().unwrap_or("unknown"),
                        cli.verified_isolation
                    );
                    if let Some(cached) = model_cache.harnesses.get(cli.harness)
                        && !cached.models.is_empty()
                    {
                        println!(
                            "    models ({}): {}",
                            cached.models.len(),
                            cached.models.join(", ")
                        );
                    }
                }
            }
            if local_models.models.is_empty() {
                println!("localModels: none detected");
            } else {
                println!("localModels: {}", local_models.models.join(", "));
            }
            Ok(())
        }
        Command::Service { action } => match action {
            ServiceAction::Install { server, home } => {
                let home = resolve_home(home)?;
                let msg = service::install(&server, &home)?;
                println!("{msg}");
                Ok(())
            }
            ServiceAction::Uninstall => {
                let msg = service::uninstall()?;
                println!("{msg}");
                Ok(())
            }
            ServiceAction::Status => {
                let msg = service::status()?;
                println!("{msg}");
                Ok(())
            }
        },
        Command::Update { binary, check } => {
            if check {
                println!("meridian-flow {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            let new_bin = binary.ok_or_else(|| {
                anyhow::anyhow!("pass --binary <path> to stage an update, or --check")
            })?;
            let current_exe = std::env::current_exe()?;
            updater::stage_and_swap(&new_bin, &current_exe)?;
            println!("Updated {} successfully.", current_exe.display());
            Ok(())
        }
        Command::Daemon {
            server,
            home,
            dev_token,
        } => run_daemon(server, resolve_home(home)?, dev_token).await,
    }
}

fn resolve_home(home: Option<PathBuf>) -> Result<PathBuf> {
    match home {
        Some(h) => Ok(h),
        None => config::default_home(),
    }
}

const HEALTHY_CONNECTION_THRESHOLD: Duration = Duration::from_secs(30);

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                match sigterm.as_mut() {
                    Some(s) => {
                        let _ = s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn sleep_or_shutdown(
    delay: Duration,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    if *shutdown_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => *shutdown_rx.borrow(),
        _ = shutdown_rx.changed() => *shutdown_rx.borrow(),
    }
}

async fn run_daemon(server_url: String, home: PathBuf, dev_token: Option<String>) -> Result<()> {
    std::fs::create_dir_all(&home)?;
    session::sweep_orphaned_holders(&home).await;
    let machine_id = config::load_or_create_machine_id(&home)?;
    let ipc_endpoint = mcp_proxy::default_ipc_endpoint(&home);
    let proxy_exe = std::env::current_exe()?;
    let holder_bin = config::find_holder_binary();

    let outbox = Arc::new(Mutex::new(TurnOutbox::open(home.join("outbox"))?));
    let mcp_router = mcp_proxy::McpRouter::new();
    let ipc_server = mcp_proxy::spawn_ipc_server(ipc_endpoint.clone(), mcp_router.clone()).await?;

    let spawner = Arc::new(HolderProcessSpawner {
        home: home.clone(),
        holder_bin,
        proxy_exe: proxy_exe.clone(),
        daemon_ipc: ipc_endpoint.clone(),
    });
    let sessions = SessionManager::new(
        SessionConfig {
            home: home.clone(),
            machine_id: machine_id.clone(),
            proxy_exe: proxy_exe.clone(),
            daemon_ipc: ipc_endpoint,
            unwind_timeout: DEFAULT_UNWIND_TIMEOUT,
            warm_ttl: DEFAULT_WARM_TTL,
            warm_idle_cap: DEFAULT_WARM_IDLE_CAP,
            local_endpoints_override: None,
        },
        spawner,
        Arc::clone(&outbox),
        mcp_router.clone(),
    );

    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let model_discovery = ModelDiscoveryStore::new(home.clone(), machine_id.clone())?;
    sessions.set_model_discovery(Arc::clone(&model_discovery));
    let model_discovery_task =
        model_discovery.spawn_refresh_loop(Arc::clone(&sessions), shutdown_rx.clone());
    let housekeeping = sessions.spawn_housekeeping(shutdown_rx.clone());
    let explicit_update_url = std::env::var("MERIDIAN_FLOW_UPDATE_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let auto_updater = if !updater::is_auto_update_disabled(&proxy_exe)
        && (explicit_update_url.is_some() || dev_token.is_none())
    {
        Some(updater::spawn_auto_update_loop(
            explicit_update_url,
            Arc::clone(&sessions),
            shutdown_tx.clone(),
            shutdown_rx.clone(),
        ))
    } else {
        None
    };
    let signal_shutdown_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = signal_shutdown_tx.send(true);
    });

    let ws_cfg = WsClientConfig {
        server_url: server_url.clone(),
        machine_id: machine_id.clone(),
        machine_name: config::machine_name(),
        runner_version: env!("CARGO_PKG_VERSION").into(),
        os: config::os_name().into(),
    };

    let mut attempt: u32 = 0;
    let mut has_connected = false;
    // Set after a `4401`: the next connection uses a freshly refreshed token, and a
    // second `4401` on that token means the runner really was revoked.
    let mut retrying_after_4401 = false;
    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let token =
            match auth::ensure_valid_access_token(&home, dev_token.as_deref(), retrying_after_4401)
                .await
            {
                Ok(t) => t,
                Err(err) if retrying_after_4401 => {
                    eprintln!("meridian-flow: runner sign-in rejected ({err:#}); stopping.");
                    break;
                }
                Err(err) => {
                    eprintln!("meridian-flow: auth error: {err}");
                    let delay = ws::backoff_delay(attempt);
                    attempt = attempt.saturating_add(1);
                    if sleep_or_shutdown(delay, &mut shutdown_rx).await {
                        break;
                    }
                    continue;
                }
            };

        if has_connected {
            model_discovery.trigger_refresh();
        }
        has_connected = true;

        let started_at = Instant::now();
        match ws::run_once(
            &ws_cfg,
            &token,
            Arc::clone(&sessions),
            Arc::clone(&outbox),
            mcp_router.clone(),
            model_discovery.subscribe(),
            shutdown_rx.clone(),
        )
        .await
        {
            Ok(WsSessionOutcome::Revoked) if !retrying_after_4401 => {
                retrying_after_4401 = true;
            }
            Ok(WsSessionOutcome::Revoked) | Ok(WsSessionOutcome::Shutdown) => break,
            Ok(WsSessionOutcome::Disconnected) => {
                retrying_after_4401 = false;
                if started_at.elapsed() >= HEALTHY_CONNECTION_THRESHOLD {
                    attempt = 0;
                }
                let delay = ws::backoff_delay(attempt);
                attempt = attempt.saturating_add(1);
                if sleep_or_shutdown(delay, &mut shutdown_rx).await {
                    break;
                }
            }
            Err(err) => {
                eprintln!("meridian-flow: connection error: {err}");
                let delay = ws::backoff_delay(attempt);
                attempt = attempt.saturating_add(1);
                if sleep_or_shutdown(delay, &mut shutdown_rx).await {
                    break;
                }
            }
        }
    }

    sessions.shutdown_all().await;
    // Brief drain so queued holder Stop/CloseStdin frames reach their sockets before exit.
    tokio::time::sleep(Duration::from_millis(100)).await;
    ipc_server.abort();
    housekeeping.abort();
    model_discovery_task.abort();
    if let Some(handle) = auto_updater {
        handle.abort();
    }
    Ok(())
}
