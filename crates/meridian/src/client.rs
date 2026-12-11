use std::{
    env, fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::{io::BufReader, net::UnixStream};
use uuid::Uuid;

use crate::{
    Command, SpawnOp, daemon, launch, platform, state,
    wire::{self, Create, Hello, PythonCaller, Reply, Request, Target, Wait},
};

pub async fn main(command: Command) -> Result<()> {
    let image = platform::invoked_image()?;
    match command {
        Command::Daemon { home } => {
            platform::check_start_boundary()?;
            let home = resolve_home(home)?;
            let image = if image == home.join("run/bin/meridian") {
                fs::read_link(image)?
            } else {
                image
            };
            daemon::serve(home, image).await
        }
        Command::Spawn(spawn) => {
            let key = Uuid::new_v4();
            let (op, input, as_json) = match spawn.op {
                None => {
                    let inherited = launch::filtered(
                        env::vars_os()
                            .filter_map(|(k, v)| {
                                Some((k.into_string().ok()?, v.into_string().ok()?))
                            })
                            .collect(),
                    );
                    (
                        "spawn.create",
                        serde_json::to_value(Create {
                            key,
                            cwd: env::current_dir()?,
                            env: inherited,
                            agent: spawn.agent.context("missing agent")?,
                            prompt: spawn.prompt.context("missing prompt")?,
                            model: spawn.model,
                            desc: spawn.desc,
                        })?,
                        spawn.json,
                    )
                }
                Some(SpawnOp::Wait {
                    handles,
                    timeout,
                    json,
                }) => (
                    "spawn.wait",
                    serde_json::to_value(Wait {
                        key,
                        handles,
                        timeout_ms: timeout.saturating_mul(1000),
                    })?,
                    json,
                ),
                Some(SpawnOp::Show { handle, json }) => {
                    ("spawn.show", serde_json::to_value(Target { handle })?, json)
                }
            };
            let home = resolve_home(None)?;
            let image = if image == home.join("run/bin/meridian") {
                fs::read_link(image)?
            } else {
                image
            };
            let mut value = request(
                &home,
                &image,
                Request {
                    id: 1,
                    op: op.into(),
                    input,
                },
            )
            .await?;
            if op == "spawn.wait" {
                for row in value["threads"]
                    .as_array_mut()
                    .context("missing threads in daemon reply")?
                {
                    if row.get("report").is_none()
                        && let Some(path) = row["report_path"].as_str()
                    {
                        row["report"] = Value::String(
                            fs::read_to_string(path)
                                .with_context(|| format!("cannot read report {path}"))?,
                        );
                    }
                }
            }
            if as_json {
                println!("{}", serde_json::to_string(&value)?);
            } else if op == "spawn.create" {
                println!(
                    "{}",
                    value["handle"]
                        .as_str()
                        .context("missing handle in daemon reply")?
                );
            } else if op == "spawn.wait" {
                if value["timed_out"] == json!(true) {
                    println!("Wait timed out.");
                }
                for row in value["threads"]
                    .as_array()
                    .context("missing threads in daemon reply")?
                {
                    let handle = row["handle"].as_str().unwrap_or_default();
                    let status = row["status"].as_str().unwrap_or_default();
                    println!("{handle}: {status}");
                    if let Some(text) = row["report"].as_str().or_else(|| row["reason"].as_str()) {
                        println!("{text}");
                    }
                }
            } else {
                println!("{}", serde_json::to_string_pretty(&value)?);
            }
            Ok(())
        }
    }
}

fn resolve_home(override_path: Option<PathBuf>) -> Result<PathBuf> {
    let os_home = env::home_dir();
    let home = override_path
        .or_else(|| env::var_os(wire::HOME).map(PathBuf::from))
        .or_else(|| os_home.as_ref().map(|home| home.join(".meridian-next")))
        .context("cannot determine Meridian home")?;
    // Resolve even a nonexistent leaf before creating it, to avoid creating anything under Python's home.
    let home = env::current_dir()?.join(home);
    let resolved = resolve_missing(&home)?;
    if let Some(os_home) = os_home {
        let python = resolve_missing(&os_home.join(".meridian"))?;
        ensure!(
            !resolved.starts_with(python),
            "meridian-next cannot use Python Meridian's home"
        );
    }
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&resolved)?;
    platform::check_owned_path(&resolved, 0o700, true)?;
    let run = resolved.join("run");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run)?;
    platform::check_owned_path(&run, 0o700, true)?;
    Ok(resolved)
}

fn resolve_missing(path: &Path) -> Result<PathBuf> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().context("invalid home")?;
            let name = path.file_name().context("invalid home")?;
            Ok(resolve_missing(parent)?.join(name))
        }
        Err(e) => Err(e.into()),
    }
}

async fn request(home: &Path, image: &Path, request: Request) -> Result<Value> {
    let path = platform::socket_path(&home.join("run/daemon"))?;
    let token = env::var_os(wire::TOKEN)
        .map(|value| {
            value
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid thread token"))
        })
        .transpose()?;
    let hello = Hello::new(token, python_caller()?);
    let mut start = Instant::now();
    let mut recovery_started = None;
    let mut warned = false;
    loop {
        match connect(home, image, &path, start + STARTUP_LIMIT).await? {
            Some(mut stream) => {
                let (read, mut write) = stream.split();
                let mut read = BufReader::new(read);
                let mut handshook = false;
                let exchanged = async {
                    wire::write(&mut write, &hello).await?;
                    let peer = tokio::time::timeout(
                        Duration::from_secs(3),
                        wire::read::<Hello>(&mut read),
                    )
                    .await;
                    let Ok(peer) = peer else {
                        return Ok(None);
                    };
                    let Some(peer) = peer? else {
                        return Ok(None);
                    };
                    ensure!(
                        peer.versions.iter().any(|version| hello.versions.contains(version)),
                        "daemon build {} does not speak protocol v1",
                        peer.build
                    );
                    if !warned && peer.build != hello.build {
                        eprintln!(
                            "warning: daemon build {} differs from client {}; using the shared protocol",
                            peer.build, hello.build
                        );
                        warned = true;
                    }
                    handshook = true;
                    wire::write(&mut write, &request).await?;
                    wire::read::<Reply>(&mut read).await
                }
                .await;
                match exchanged {
                    Ok(Some(Reply::Ok { id, ok })) if id == request.id => return Ok(ok),
                    Ok(Some(Reply::Error { id, error }))
                        if id == request.id
                            && error.code == "recovering"
                            && recovery_started.get_or_insert_with(Instant::now).elapsed()
                                < Duration::from_secs(18) =>
                    {
                        start = Instant::now();
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                    Ok(Some(Reply::Error { id, error })) if id == request.id => {
                        bail!("{}: {}", error.code, error.message)
                    }
                    Ok(Some(_)) => bail!("daemon returned a different request ID"),
                    Ok(None) => {}
                    Err(e) if e.downcast_ref::<std::io::Error>().is_some() => {}
                    Err(e) => return Err(e),
                }
                // A long wait can lose its connection after the startup deadline.
                if handshook && start.elapsed() >= STARTUP_LIMIT {
                    start = Instant::now();
                }
                tokio::time::sleep(RETRY).await;
            }
            None => bail!(
                "daemon unavailable; see {}",
                home.join("run/daemon.stderr").display()
            ),
        }
    }
}

const STARTUP_LIMIT: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_millis(100);

async fn try_connect(path: &Path) -> Result<Option<UnixStream>> {
    match UnixStream::connect(path).await {
        Ok(stream) => Ok(Some(stream)),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

async fn connect(
    home: &Path,
    image: &Path,
    path: &Path,
    deadline: Instant,
) -> Result<Option<UnixStream>> {
    if Instant::now() >= deadline {
        return Ok(None);
    }
    if let Some(stream) = try_connect(path).await? {
        return Ok(Some(stream));
    }
    let run = home.join("run");
    let start = state::lock_file(&run.join("start.lock"))?;
    let daemon = state::lock_file(&run.join("daemon.lock"))?;
    let mut starting = false;
    let mut last_launch = None;
    while Instant::now() < deadline {
        if !starting {
            match start.try_lock() {
                Ok(()) => starting = true,
                Err(std::fs::TryLockError::WouldBlock) => (),
                Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
            }
        }
        // Another client may have started a daemon before we took start.lock.
        if let Some(stream) = try_connect(path).await? {
            return Ok(Some(stream));
        }
        if starting
            && last_launch.is_none_or(|time: Instant| time.elapsed() >= Duration::from_secs(5))
        {
            match daemon.try_lock() {
                Ok(()) => {
                    daemon.unlock()?;
                    platform::detach(image, home)?;
                    last_launch = Some(Instant::now());
                }
                Err(std::fs::TryLockError::WouldBlock) => (),
                Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
            }
        }
        tokio::time::sleep(RETRY).await;
    }
    Ok(None)
}

fn python_caller() -> Result<Option<PythonCaller>> {
    let Some(raw) = env::var_os(wire::PYTHON_BOUNDARY) else {
        return Ok(None);
    };
    let raw = raw.to_str().context("invalid Python caller boundary")?;
    let value: Value = serde_json::from_str(raw).context("invalid Python caller boundary")?;
    ensure!(
        value.get("pid_namespace").is_some(),
        "invalid Python caller boundary"
    );
    let boundary = serde_json::from_value(value).context("invalid Python caller boundary")?;
    let parse_depth = |name| -> Result<Option<u32>> {
        env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| v.trim().parse().with_context(|| format!("invalid {name}")))
            .transpose()
    };
    let id = env::var("MERIDIAN_SPAWN_ID")
        .ok()
        .filter(|id| !id.is_empty())
        .or_else(|| {
            env::var("MERIDIAN_CHAT_ID")
                .ok()
                .filter(|id| !id.is_empty())
        })
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let workspace = env::var_os("MERIDIAN_TASK_DIR")
        .or_else(|| env::var_os("MERIDIAN_PROJECT_DIR"))
        .map(PathBuf::from)
        .unwrap_or(env::current_dir()?);
    Ok(Some(PythonCaller {
        id,
        workspace: workspace.canonicalize()?,
        boundary,
        depth: parse_depth("_MERIDIAN_DEPTH")?.unwrap_or(0),
        max_depth: parse_depth("_MERIDIAN_CALLER_MAX_DEPTH")?,
    }))
}
