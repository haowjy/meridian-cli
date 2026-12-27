//! A home's daemon as a service of its user: the system starts it at a login, and again when it ends without having
//! been told to. What a home needs is decided here, and what each system does for it in `platform::service`.
//!
//! The mark in the home decides ([`Home::has_service`]). What the system has without it starts nothing, so
//! whichever step an installation or a removal was killed at, the home can get a daemon.

use crate::limits::{Claim, Origin};
use crate::platform;
use crate::transport::{Home, error};
use crate::wire::{BUILD, ClientHello, ClientRequest, ClientResponse, Opening};
use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

/// As long as a client waits for a daemon that has much to read.
const LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize)]
pub struct Description {
    /// What the system calls it.
    pub name: String,
    /// Not when someone removed it behind Meridian's back: installing again repairs that.
    pub known_to_system: bool,
    /// The daemon that answers is the service's.
    pub running: bool,
    /// When the system starts it, and what the person can do about that.
    pub starts: String,
}

/// `None` for a home without one.
pub async fn describe(home: &Home) -> io::Result<Option<Description>> {
    if !home.has_service() {
        return Ok(None);
    }
    let running = is_running(home).await.unwrap_or(false);
    let name = home.service_name();
    let described = blocking(move || {
        Ok(Description {
            known_to_system: platform::service::is_known(&name)?,
            running,
            starts: platform::service::starts(),
            name,
        })
    });
    described.await.map(Some)
}

/// Make this program the home's service, in place of one that is there, and hand the home over to it. Returns
/// once its daemon answers. After a failure the home has no service, and starts its daemon as before.
pub async fn install(home: &Home, program: &Path) -> io::Result<Description> {
    blocking(platform::service::check).await?;
    let handed_over = async {
        put_in(home, program).await?;
        stop(home, Origin::owner()).await?;
        start(home).await?;
        let begun = Instant::now();
        while !is_running(home).await.unwrap_or(false) {
            if begun.elapsed() > LIMIT {
                let log = home.run("daemon.log");
                let problem = format!("its daemon doesn't answer; see {}", log.display());
                return Err(error(io::ErrorKind::TimedOut, problem));
            }
            sleep(Duration::from_millis(50)).await;
        }
        describe(home).await
    };
    let problem = match handed_over.await {
        Ok(Some(description)) => return Ok(description),
        Ok(None) => "it was removed meanwhile".to_owned(),
        Err(error) => error.to_string(),
    };
    let left = match remove(home).await {
        Ok(()) => String::new(),
        Err(error) => format!("; and it couldn't be removed again: {error}"),
    };
    let name = home.service_name();
    let problem = format!("the service {name} couldn't be installed: {problem}{left}");
    Err(io::Error::other(problem))
}

/// What the system needs first, and the mark last: from then on everything starts the service.
async fn put_in(home: &Home, program: &Path) -> io::Result<()> {
    let (home, program) = (home.clone(), program.to_owned());
    let put_in = move || {
        let args = ["service".as_ref(), home.root.as_os_str()];
        let name = home.service_name();
        platform::service::install(&name, &home.run(""), &program, &args)?;
        let temporary = home.run("service.tmp");
        let mut file = fs::File::create(&temporary)?;
        file.write_all(name.as_bytes())?;
        file.sync_all()?;
        platform::rename(&temporary, &home.service_mark())
    };
    blocking(put_in).await
}

/// Does nothing to one that runs.
pub async fn start(home: &Home) -> io::Result<()> {
    let home = home.clone();
    blocking(move || home.start_service()).await
}

/// Stop the home's daemon, whoever started it, and leave the service stopped until something needs a daemon or the
/// person logs in again. Returns whether there was one. Shims run on, and soon need one.
pub async fn stop(home: &Home, origin: Origin) -> io::Result<bool> {
    let is_owner = matches!(origin.claim, Claim::Owner);
    let was_running = ask_to_stop(home, origin).await?;
    if home.has_service() {
        // The daemon has judged whoever asked. Without one nobody has.
        if !was_running && !is_owner {
            let problem = "only a person may stop the daemon";
            return Err(error(io::ErrorKind::PermissionDenied, problem));
        }
        // One that keeps failing answers nobody, and would be started again.
        let home = home.clone();
        let stop = move || {
            let _turn = home.service_turn()?;
            platform::service::stop(&home.service_name())
        };
        blocking(stop).await?;
    }
    Ok(was_running)
}

/// Take the home's service away, or what is left of one. From then on its daemon is started when needed.
pub async fn remove(home: &Home) -> io::Result<()> {
    let of = home.clone();
    let _turn = blocking(move || of.service_turn()).await?;
    match fs::remove_file(home.service_mark()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    // Asked first, as it finishes handing out launches. Where it can't be asked the system ends it.
    if is_running(home).await.unwrap_or(false) {
        let _ = timeout(LIMIT, ask_to_stop(home, Origin::owner())).await;
    }
    let (name, files) = (home.service_name(), home.run(""));
    blocking(move || platform::service::remove(&name, &files)).await
}

/// What the system runs: it becomes the daemon, or keeps one running where the system can't. It has only
/// what a daemon gets of the environment that the system gave it.
pub fn run(root: &Path) -> io::Result<()> {
    let Some(home) = wanted(root) else {
        return Ok(());
    };
    let program = std::env::args_os().next().unwrap_or_default();
    platform::run_as_service(
        &home.service_name(),
        Path::new(&program),
        &["daemon".into(), "--service".into()],
        &home.environment(),
        &home.run("daemon.log"),
    )
}

/// The home there, if it still has a service. Nothing is made for one that was deleted.
pub fn wanted(root: &Path) -> Option<Home> {
    Home::find(root).ok().filter(Home::has_service)
}

/// Returns once the daemon has stopped, and whether there was one.
pub async fn ask_to_stop(home: &Home, origin: Origin) -> io::Result<bool> {
    let Ok(mut daemon) = home.connect().await else {
        return Ok(false);
    };
    daemon
        .send(&opening(ClientRequest::DaemonStop, origin))
        .await?;
    match daemon.receive().await {
        Ok(Some(ClientResponse::Error { message })) => return Err(io::Error::other(message)),
        Ok(Some(ClientResponse::Stopping)) => {}
        Ok(Some(other)) => return Err(io::Error::other(format!("unexpected answer {other:?}"))),
        // It was just leaving by itself, its program having been replaced.
        Ok(None) | Err(_) => {}
    }
    // It keeps the connection open until it has stopped.
    while let Ok(Some(_)) = daemon.receive::<ClientResponse>().await {}
    Ok(true)
}

/// Whether the daemon that answers is the service's.
async fn is_running(home: &Home) -> io::Result<bool> {
    let ask = async {
        let mut daemon = home.connect().await?;
        daemon
            .send(&opening(ClientRequest::Ping, Origin::owner()))
            .await?;
        daemon.receive().await
    };
    let answer = timeout(LIMIT, ask).await??;
    Ok(matches!(
        answer,
        Some(ClientResponse::Pong {
            supervised: true,
            ..
        })
    ))
}

/// The first line of a connection.
pub fn opening(request: ClientRequest, origin: Origin) -> Opening {
    Opening::Client(Box::new(ClientHello {
        build: BUILD.to_owned(),
        origin,
        key: None,
        request,
    }))
}

async fn blocking<T: Send + 'static>(
    what: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(what).await?
}
