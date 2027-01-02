//! A Meridian home, and how programs on this machine reach its daemon.
//!
//! **What a daemon that can't start says goes to `run/daemon.log`, and whoever waits for it passes that on**
//! (`transport::DaemonLog`). A person hears of nothing else.
//!
//! **One program at a time starts a daemon** (`run/start.lock`), and whoever else needs one waits for that, so slow
//! starts don't pile up. It is also all that a client in an agent's job on Windows has to go by: that job lets no
//! daemon out, so the client starts none and the agent's shim does. The same goes for a client in a sandbox on Linux from
//! which a daemon wouldn't see the CLIs (`platform::pid_namespace`). A shim must therefore begin within the 5 seconds
//! after which a client gives up, and it does so 1 to 3 seconds after it lost a daemon, also one that left before the
//! shim had reached it.
//!
//! **A daemon that was started is waited for while its process runs**, up to `START_LIMIT`, whichever way it was
//! started (`Home::comes`). Time alone says nothing: the first run of a new program took 3 to 7 seconds on an idle
//! Windows PC with Defender on, and 33 on a busy one. For the service the system is asked
//! (`platform::service::has_process`), and otherwise what `platform::detach` returned. A start that brought none
//! counts towards the 5 seconds after which a client gives up.
//!
//! **With a service `start_daemon` starts that**, and a daemon without it only when none has come within three
//! seconds and the system isn't running the service's program. A system may report a start that it never made, as
//! Windows does while nobody is logged in. The service's daemon asks whoever holds the lock to stop, so the home
//! always ends up with that one.

use crate::ShimLock;
use crate::platform;
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::time::{Instant, sleep};

pub use platform::{ClientStream, Listener, ServerStream};

pub const HOME_VARIABLE: &str = "MERIDIAN_NEXT_HOME";
/// Python Meridian's, which this program goes by too: the two can share a home.
const SHARED_HOME_VARIABLE: &str = "MERIDIAN_HOME";
pub const BUILD: &str = env!("CARGO_PKG_VERSION");

/// Of every file in a home that another build reads. **Raise it for whatever an earlier build would get wrong**, and have this one read
/// what is there all the same: nothing of a home is lost by an upgrade. A daemon refuses a home with a higher one, so only what an
/// earlier build may ignore comes without that ([`Fact`](crate::daemon::state::Fact)).
pub(crate) const STATE_VERSION: u32 = 11;

/// The first that every later build reads. Those before it are of development builds.
const OLDEST_READ: u32 = 11;

pub(crate) const VERSION_FILE: &str = "state-version";

pub(crate) fn check_version(home: &Path) -> io::Result<Option<u32>> {
    let path = home.join("state").join(VERSION_FILE);
    let found = match fs::read_to_string(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        found => found?,
    };
    let found = found.trim();
    let (home, path) = (home.display(), path.display());
    let problem = match found.parse::<u32>() {
        Ok(version @ OLDEST_READ..=STATE_VERSION) => return Ok(Some(version)),
        Ok(..OLDEST_READ) => format!(
            "{home} is from an earlier development build of meridian-next, and no later build reads its threads. Delete \
             `state` in it to begin anew. Your configuration stays, and so do the CLIs' own sessions"
        ),
        Ok(_) => format!(
            "{home} is from a newer build of meridian-next than this one ({BUILD}), which can't read it. Upgrade this one, or \
             set {HOME_VARIABLE} to another directory"
        ),
        Err(_) => format!("{path} is damaged: it says {found:?}, which is no version"),
    };
    Err(error(io::ErrorKind::Unsupported, problem))
}

/// From a daemon's start until it answers. The first run of a new program can take half a minute where a virus scanner
/// reads it on a busy machine, and building the index again from a long history takes as long.
pub const START_LIMIT: Duration = Duration::from_secs(60);

/// How often to see whether a daemon answers.
const ASK_AGAIN: Duration = Duration::from_millis(5);

const LONGEST_LINE: usize = 4 << 20;
const TOO_LONG: &str = "longer than the 4 MiB that one request or answer may have. A lower --limit makes a list shorter";

pub fn error(kind: io::ErrorKind, message: impl Into<String>) -> io::Error {
    io::Error::new(kind, message.into())
}

pub async fn blocking<T: Send + 'static>(
    what: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(what).await?
}

/// A folder for throwaway files below the user's own one of the system's, which nobody else can read. It is made, and something can be
/// written in it.
pub fn temporary_directory(parts: &[&str]) -> io::Result<PathBuf> {
    let own = platform::temporary_directory();
    platform::private_directory(&own, &own)?;
    let path = parts.iter().fold(own, |path, part| path.join(part));
    fs::create_dir_all(&path)?;
    // A sandbox can refuse writes in a directory that is this user's.
    let probe = path.join(format!(".{}.tmp", random_id()?));
    fs::write(&probe, "")?;
    fs::remove_file(&probe)?;
    Ok(path)
}

/// For a request key: never the same twice.
pub fn random_id() -> io::Result<String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id)?;
    Ok(hex(id))
}

/// Whether [`random_id`] could have made it.
pub fn is_random_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|it| matches!(it, b'0'..=b'9' | b'a'..=b'f'))
}

/// A version 4 UUID, as a CLI takes for a new session's ID.
pub fn random_uuid() -> io::Result<String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id)?;
    id[6] = id[6] & 0x0f | 0x40;
    id[8] = id[8] & 0x3f | 0x80;
    let parts = [&id[..4], &id[4..6], &id[6..8], &id[8..10], &id[10..]];
    Ok(parts.map(hex).join("-"))
}

pub fn hash(bytes: impl AsRef<[u8]>) -> String {
    hex(Sha256::digest(bytes))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let digits = bytes.as_ref().iter().map(|byte| format!("{byte:02x}"));
    digits.collect()
}

#[derive(Debug, Clone)]
pub struct Home {
    /// Its real path, so that every way of naming it finds the same daemon.
    pub root: PathBuf,
    /// Names the home where its path can't be: in a socket's or pipe's name, and in attempt IDs.
    pub id: String,
}

impl Home {
    pub fn from_environment() -> io::Result<Self> {
        let root = Self::environment_root()?;
        check_version(&root)?;
        Self::open(&root)
    }

    /// Stopping a service must work even when its daemon can't read this home.
    pub fn environment_root() -> io::Result<PathBuf> {
        let named = [HOME_VARIABLE, SHARED_HOME_VARIABLE]
            .into_iter()
            .find_map(|it| std::env::var_os(it).filter(|home| !home.is_empty()));
        let root = match named {
            Some(root) => from_tilde(root.into()),
            None => std::env::home_dir()
                .ok_or_else(|| error(io::ErrorKind::NotFound, "no home directory"))?
                .join(".meridian-next"),
        };
        // Until everything of Python Meridian's has been brought over, it alone writes there.
        if let Some(usual) = usual_home()
            && resolved(&usual)? == resolved(&root)?
        {
            let problem = format!(
                "{} is the home of your own Meridian, which meridian-next doesn't use yet. Set {HOME_VARIABLE} to another \
                 directory",
                usual.display()
            );
            return Err(error(io::ErrorKind::InvalidInput, problem));
        }
        Ok(root)
    }

    pub fn open(root: &Path) -> io::Result<Self> {
        platform::private_directory(&root.join("run"), root)?;
        Self::find(root)
    }

    /// One that is there already. It makes nothing.
    pub fn find(root: &Path) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        let mut id = hash(root.as_os_str().as_encoded_bytes());
        id.truncate(16);
        Ok(Self { root, id })
    }

    pub fn run(&self, name: &str) -> PathBuf {
        self.root.join("run").join(name)
    }

    /// Goes first on every CLI's `PATH`: there `meridian` is this build.
    pub fn launchers(&self) -> PathBuf {
        self.root.join("bin")
    }

    /// All that the daemon and its shims get of the environment they are started from.
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        // The last two let a shim start a daemon through systemd.
        const KEPT: [&str; 8] = [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SystemRoot",
            "TMPDIR",
            "TEMP",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ];
        let kept = KEPT
            .iter()
            .filter_map(|name| Some((OsString::from(name), std::env::var_os(name)?)));
        kept.chain([(HOME_VARIABLE.into(), self.root.clone().into())])
            .collect()
    }

    pub async fn connect(&self) -> io::Result<Connection<ClientStream>> {
        let stream = platform::connect(&self.root, &self.id).await?;
        Ok(Connection::new(stream))
    }

    /// What the system's service manager calls this home's service.
    pub fn service_name(&self) -> String {
        format!("meridian-daemon-{}", self.id)
    }

    /// Holds the service's name while the home has one, whatever the system has. A home that was copied or
    /// moved has another name, and so no service.
    pub fn service_mark(&self) -> PathBuf {
        self.run("service")
    }

    pub fn has_service(&self) -> bool {
        fs::read_to_string(self.service_mark()).is_ok_and(|name| name == self.service_name())
    }

    /// Where a daemon that is about to start writes what goes wrong. One that has grown long is set aside first,
    /// before the daemon has it open. Shims that still do go on writing to that.
    pub fn log_for_daemon(&self) -> PathBuf {
        const LONGEST: u64 = 5 << 20;
        let log = self.run("daemon.log");
        if fs::metadata(&log).is_ok_and(|it| it.len() > LONGEST) {
            // It may be held, or another program was faster. Then it is moved some other time.
            let _ = platform::rename(&log, &self.run("daemon.log.1"));
        }
        log
    }

    /// Every daemon that something needs is started here, one at a time: whoever comes meanwhile waits for that one.
    /// Returns whether a daemon answers, once one does, none is on its way or it is too late.
    ///
    /// A home with a service gets that, and a daemon without it only when the service brings none, as before a login
    /// or when its program is gone: the service's own daemon takes over from that one once it comes. One daemon too
    /// many leaves by itself.
    pub async fn start_daemon(&self, image: &Path, until: Instant) -> io::Result<bool> {
        let path = self.run("start.lock");
        let _turn = loop {
            let turn = ShimLock::try_acquire(&path)?;
            // Asked after that, as whoever had the turn may just have brought one.
            let answers = self.connect().await.is_ok();
            if answers || Instant::now() > until {
                return Ok(answers);
            }
            match turn {
                Some(turn) => break turn,
                None => sleep(ASK_AGAIN).await,
            }
        };
        let log = self.log_for_daemon();
        if self.has_service() {
            let Err(error) = self.start_service(until).await else {
                return Ok(true);
            };
            let mut log = platform::open_shared(&log, true)?;
            let name = self.service_name();
            writeln!(log, "starting a daemon without {name}: {error}")?;
        }
        let (image, environment) = (image.to_owned(), self.environment());
        // It takes seconds where a virus scanner reads the program first.
        let started = blocking(move || {
            crate::detach_daemon(&image, &["daemon".into()], &environment, Some(&log))
        });
        let started = Arc::new(started.await?);
        self.comes(until, move || started.runs()).await
    }

    /// Whether a daemon answers, after waiting for it while the one that was started runs. Until that listens, only the
    /// system knows of it, and how long that takes says nothing about whether it will.
    async fn comes(
        &self,
        until: Instant,
        runs: impl Fn() -> io::Result<bool> + Clone + Send + 'static,
    ) -> io::Result<bool> {
        /// Looking may take a program of the system's.
        const LOOK_AGAIN: Duration = Duration::from_millis(100);
        loop {
            let look = Instant::now() + LOOK_AGAIN;
            // Before it is asked for the last time.
            let is_coming = Instant::now() < until && blocking(runs.clone()).await?;
            loop {
                if self.connect().await.is_ok() {
                    return Ok(true);
                }
                if !is_coming {
                    return Ok(false);
                }
                sleep(ASK_AGAIN).await;
                if Instant::now() > look {
                    break;
                }
            }
        }
    }

    /// Held while the system is asked to start the service, to stop it or to forget it. A start in between calls
    /// off a stop, and one while the system is forgetting it could end every spawn.
    pub fn service_turn(&self) -> io::Result<ShimLock> {
        let path = self.run("service.lock");
        loop {
            if let Some(turn) = ShimLock::try_acquire(&path)? {
                return Ok(turn);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Returns once a daemon answers. Not every system says so when it couldn't run the service's program.
    pub async fn start_service(&self, until: Instant) -> io::Result<()> {
        // Longer each time, as one that keeps failing is started each time too.
        const PAUSES_MS: [u64; 6] = [50, 100, 200, 400, 800, 1600];
        let words = DaemonLog::from_here(self);
        for pause in PAUSES_MS.map(Duration::from_millis) {
            // Again each time: the first does nothing while the last daemon is still leaving.
            let home = self.clone();
            let start = move || {
                let _turn = home.service_turn()?;
                if !home.has_service() {
                    let problem = "the service was removed just now";
                    return Err(error(io::ErrorKind::NotFound, problem));
                }
                platform::service::start(&home.service_name())
            };
            blocking(start).await?;
            let (asked, name) = (Instant::now(), self.service_name());
            let runs =
                move || Ok(asked.elapsed() < pause || platform::service::has_process(&name)?);
            if self.comes(until, runs).await? {
                return Ok(());
            }
        }
        let problem = match words.last_words() {
            Some(words) => format!("its daemon can't run: {words}"),
            None => "the system started it, and no daemon came".to_owned(),
        };
        Err(error(io::ErrorKind::TimedOut, problem))
    }

    pub async fn connect_or_start(&self, image: &Path) -> io::Result<Connection<ClientStream>> {
        const LIMIT: Duration = Duration::from_secs(5);
        const START_AGAIN: Duration = Duration::from_secs(2);
        let begun = Instant::now();
        let until = begun + START_LIMIT;
        let mut next_start = begun;
        // No daemon has come since then. However long a start took that brought none, it counts.
        let mut nobody_since = begun;
        let log = DaemonLog::from_here(self);
        loop {
            let refused = match self.connect().await {
                Ok(connection) => return Ok(connection),
                Err(refused) => refused,
            };
            let is_late = Instant::now() > until;
            if is_late || nobody_since.elapsed() > LIMIT {
                let is_held = |lock| matches!(ShimLock::is_free(&self.run(lock)), Ok(false));
                // By whoever is starting one just now.
                if !is_late && is_held("start.lock") {
                    sleep(ASK_AGAIN).await;
                    continue;
                }
                // Whoever started the one that holds it may be gone.
                if !is_late && is_held("daemon.lock") {
                    // It may have been another client, which takes the lock for an instant to look.
                    sleep(ASK_AGAIN).await;
                    if is_held("daemon.lock") {
                        nobody_since = Instant::now();
                    }
                    continue;
                }
                let why = match log.last_words() {
                    Some(words) => format!("the daemon can't run: {words}"),
                    None => format!("no daemon answers ({refused}); see {}", log.path.display()),
                };
                return Err(error(refused.kind(), why));
            }
            if Instant::now() >= next_start {
                if self.start_daemon(image, until).await? {
                    nobody_since = Instant::now();
                }
                next_start = Instant::now() + START_AGAIN;
            }
            sleep(ASK_AGAIN).await;
        }
    }
}

/// What daemons write from now on. One that can't start says why there, as nobody is connected to it.
pub struct DaemonLog {
    pub path: PathBuf,
    from: u64,
}

impl DaemonLog {
    pub fn from_here(home: &Home) -> Self {
        let path = home.run("daemon.log");
        let from = fs::metadata(&path).map_or(0, |it| it.len());
        Self { path, from }
    }

    /// Why the last one ended, if one did.
    pub fn last_words(&self) -> Option<String> {
        const MOST: u64 = 16 << 10;
        let mut log = fs::File::open(&self.path).ok()?;
        let length = log.metadata().ok()?.len();
        // It may have been set aside since.
        let from = if self.from > length { 0 } else { self.from };
        log.seek(io::SeekFrom::Start(from.max(length.saturating_sub(MOST))))
            .ok()?;
        let mut text = Vec::new();
        log.read_to_end(&mut text).ok()?;
        let text = String::from_utf8_lossy(&text);
        let (_, words) = text.rsplit_once(FAILED)?;
        Some(words.trim_end().to_owned())
    }
}

/// How this program begins to say what it failed of.
pub const FAILED: &str = "meridian-next: ";

/// A shell leaves the `~` in a quoted value, and Python Meridian means the same directory by it.
fn from_tilde(path: PathBuf) -> PathBuf {
    match (path.strip_prefix("~"), std::env::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path,
    }
}

/// Where Python Meridian keeps its state, as this program's environment says.
pub fn python_home() -> Option<PathBuf> {
    let named = std::env::var_os(SHARED_HOME_VARIABLE).filter(|it| !it.is_empty());
    named.map(|it| from_tilde(it.into())).or_else(usual_home)
}

/// Where Python Meridian keeps its state unless `MERIDIAN_HOME` says otherwise. It needn't be there.
pub fn usual_home() -> Option<PathBuf> {
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA").filter(|it| !it.is_empty());
        let local = local.map(PathBuf::from);
        let local = local.or_else(|| Some(std::env::home_dir()?.join("AppData/Local")));
        return Some(local?.join("meridian"));
    }
    Some(std::env::home_dir()?.join(".meridian"))
}

/// The real path of a directory that may not exist yet, without creating it.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut existing = path.ancestors();
    let (parent, real) = existing
        .find_map(|parent| Some((parent, fs::canonicalize(parent).ok()?)))
        .ok_or_else(|| error(io::ErrorKind::NotFound, path.display().to_string()))?;
    let rest = path.strip_prefix(parent).expect("it is an ancestor");
    Ok(real.join(rest))
}

/// None where there is no such directory. A name that isn't Unicode is left out, as Meridian makes none.
pub fn names_in(directory: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let name = |entry: io::Result<fs::DirEntry>| entry.map(|it| it.file_name().into_string().ok());
    let names: io::Result<Vec<_>> = entries.map(name).collect();
    Ok(names?.into_iter().flatten().collect())
}

/// Put a file only this user can read in place, whole and to stay, whatever is cut off or crashes meanwhile. It is one
/// of Meridian's own, in a directory of Meridian's own, and has one writer at a time.
pub fn replace_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let temporary = beside(path, ".tmp");
    // One may be left from a program that was killed right here.
    let _ = fs::remove_file(&temporary);
    write_first(&temporary, path, contents, None, |it| {
        platform::rename(it, path)
    })
}

/// The same with these permissions, for a file that is the person's own.
pub fn replace(
    path: &Path,
    contents: &[u8],
    permissions: Option<fs::Permissions>,
) -> io::Result<()> {
    write_beside(path, contents, permissions, |it| platform::rename(it, path))
}

/// Write a whole file beside this one, and have it put in its place. Its name is only this call's: any other could be a
/// file of the person's, or another writer's. So one is left when this program is killed right here.
pub fn write_beside(
    path: &Path,
    contents: &[u8],
    permissions: Option<fs::Permissions>,
    put: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let temporary = beside(path, &format!(".{}.tmp", random_id()?));
    write_first(&temporary, path, contents, permissions, put)
}

fn beside(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

fn write_first(
    temporary: &Path,
    path: &Path,
    contents: &[u8],
    permissions: Option<fs::Permissions>,
    put: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut file = platform::create_private(temporary)?;
    let write = || {
        file.write_all(contents)?;
        if let Some(permissions) = permissions {
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        drop(file);
        put(temporary)
    };
    let written = write();
    // Once it has been renamed it isn't there.
    let _ = fs::remove_file(temporary);
    written?;
    platform::sync_directory(path.parent().expect("a file is in a directory"))
}

/// The daemon's own secret, from which it makes the keys it hands out, so that none has to be stored.
pub struct DaemonKey(Vec<u8>);

impl DaemonKey {
    /// Only for the holder of the daemon's lock. A missing one is made, but not while threads are open: their
    /// shims and tokens go by the old one, and a new one would lock them all out.
    pub fn load(home: &Home, open_threads: &[String]) -> io::Result<Self> {
        const LENGTH: usize = 32;
        let secrets = home.root.join("secrets");
        platform::private_directory(&secrets, &home.root)?;
        let path = secrets.join("daemon.key");
        if !path.try_exists()? {
            if !open_threads.is_empty() {
                let problem = format!(
                    "{} is missing, and without it Meridian can't tell what still runs in {} from other \
                     programs. Put the file back",
                    path.display(),
                    open_threads.join(", ")
                );
                return Err(error(io::ErrorKind::NotFound, problem));
            }
            let mut key = [0; LENGTH];
            getrandom::fill(&mut key)?;
            replace_private(&path, &key)?;
        }
        let key = fs::read(&path)?;
        if key.len() != LENGTH {
            let problem = format!("{} isn't a key", path.display());
            return Err(error(io::ErrorKind::InvalidData, problem));
        }
        Ok(Self(key))
    }

    /// What proves that its holder is this process's shim.
    pub fn shim_key(&self, thread_handle: &str, proc_num: u32) -> String {
        self.sign(&format!("shim/{thread_handle}/{proc_num}"))
    }

    pub fn is_shim_key(&self, given: &str, thread_handle: &str, proc_num: u32) -> bool {
        is_same(given, &self.shim_key(thread_handle, proc_num))
    }

    /// What lets a TUI into the server behind it. Never the token: every program in the process has that.
    pub fn proxy_secret(&self, thread_handle: &str, proc_num: u32) -> String {
        self.sign(&format!("tui/{thread_handle}/{proc_num}"))
    }

    /// What proves that its holder runs inside this process. It names the process, too.
    pub fn token(&self, thread_handle: &str, proc_num: u32) -> String {
        let key = self.sign(&format!("thread/{thread_handle}/{proc_num}"));
        format!("{thread_handle}.{proc_num}.{key}")
    }

    /// The process a token names. `None` for one that this home's daemon never made.
    pub fn read_token(&self, token: &str) -> Option<(String, u32)> {
        let mut parts = token.split('.');
        let (handle, number) = (parts.next()?, parts.next()?.parse().ok()?);
        is_same(token, &self.token(handle, number)).then(|| (handle.to_owned(), number))
    }

    fn sign(&self, what: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("any length is a key");
        mac.update(what.as_bytes());
        hex(mac.finalize().into_bytes())
    }
}

/// How long it takes doesn't say where they differ.
fn is_same(given: &str, expected: &str) -> bool {
    let differences = expected.bytes().zip(given.bytes());
    given.len() == expected.len() && differences.fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

/// JSON lines, both ways.
pub struct Connection<S> {
    stream: BufReader<S>,
    partial: Vec<u8>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Connection<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream: BufReader::new(stream),
            partial: Vec::new(),
        }
    }

    pub fn stream(&self) -> &S {
        self.stream.get_ref()
    }

    pub async fn send(&mut self, message: &impl Serialize) -> io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        if line.len() > LONGEST_LINE {
            return Err(error(io::ErrorKind::InvalidInput, TOO_LONG));
        }
        self.stream.write_all(&line).await?;
        self.stream.flush().await
    }

    /// Say that nothing more comes, and return once the other side has said so too. Whoever leaves before that can take
    /// from it what it hasn't read yet.
    pub async fn finish(mut self) -> io::Result<()> {
        self.stream.shutdown().await?;
        let mut rest = tokio::io::sink();
        tokio::io::copy(&mut self.stream, &mut rest).await.map(drop)
    }

    /// `None` once the other side is gone. Safe in a `select!`: what was read of a line is kept.
    pub async fn receive<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        let room = LONGEST_LINE - self.partial.len();
        let mut limited = (&mut self.stream).take(room as u64);
        limited.read_until(b'\n', &mut self.partial).await?;
        if self.partial.last() == Some(&b'\n') {
            let message = serde_json::from_slice(&self.partial);
            self.partial.clear();
            return Ok(Some(message?));
        }
        if self.partial.len() == LONGEST_LINE {
            return Err(error(io::ErrorKind::InvalidData, TOO_LONG));
        }
        Ok(None)
    }
}
