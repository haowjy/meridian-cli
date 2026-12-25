#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod linux;

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use tokio::net::{UnixListener, UnixStream};

fn check(result: i32) -> io::Result<i32> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        result => Ok(result),
    }
}

pub fn open_shared(path: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new().append(true).create(create).open(path)
}

pub fn open_for_check(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub fn detach(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if linux::start_service(image, args, env, log) {
        return Ok(());
    }
    let mut command = Command::new(image);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(match log {
            Some(log) => Stdio::from(open_shared(log, true)?),
            None => Stdio::null(),
        });
    // SAFETY: only async-signal-safe calls. The first child leaves at once, and the second goes on
    // to exec; its failure still reaches `spawn` through the pipe both inherited.
    unsafe {
        command.pre_exec(|| {
            check(libc::setsid())?;
            if check(libc::fork())? > 0 {
                libc::_exit(0);
            }
            Ok(())
        });
    }
    command.spawn()?.wait().map(drop)
}

/// A new file only this user can read.
pub fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600).open(path)
}

/// Create the directory if needed, and refuse one that another user could read or put things in.
pub fn private_directory(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let found = fs::symlink_metadata(path)?;
    // SAFETY: it only reads this process's user.
    let user = unsafe { libc::geteuid() };
    if found.is_dir() && found.uid() == user && found.mode() & 0o077 == 0 {
        return Ok(());
    }
    let problem = format!("{} must be this user's alone (mode 0700)", path.display());
    Err(io::Error::new(io::ErrorKind::PermissionDenied, problem))
}

pub type ServerStream = UnixStream;
pub type ClientStream = UnixStream;

/// macOS allows a socket's path 104 bytes, its closing NUL included.
const LONGEST_SOCKET_PATH: usize = 100;

fn socket(home: &Path, id: &str) -> io::Result<PathBuf> {
    let mut directory = home.join("s");
    let name = format!("{id}.sock");
    if directory.join(&name).as_os_str().len() > LONGEST_SOCKET_PATH {
        // SAFETY: it only reads this process's user.
        directory = format!("/tmp/meridian-next-{}", unsafe { libc::geteuid() }).into();
    }
    private_directory(&directory)?;
    Ok(directory.join(name))
}

pub struct Listener {
    listener: UnixListener,
    path: PathBuf,
}

impl Listener {
    /// Only for the holder of the daemon's lock: a socket that is there already is a dead daemon's.
    pub fn bind(home: &Path, id: &str) -> io::Result<Self> {
        let path = socket(home, id)?;
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        Ok(Self { listener, path })
    }

    pub async fn accept(&mut self) -> io::Result<ServerStream> {
        Ok(self.listener.accept().await?.0)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub async fn connect(home: &Path, id: &str) -> io::Result<ClientStream> {
    UnixStream::connect(socket(home, id)?).await
}

/// A worker this program started.
pub struct WorkerProcess(Child);

impl WorkerProcess {
    /// In a session of its own, with `input` as its whole stdin.
    pub fn start(
        image: &Path,
        env: &[(OsString, OsString)],
        stderr: File,
        input: &[u8],
    ) -> io::Result<Self> {
        let mut command = Command::new(image);
        command
            .arg("worker")
            .env_clear()
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(stderr);
        // SAFETY: `setsid` is async-signal-safe.
        unsafe { command.pre_exec(|| check(libc::setsid()).map(drop)) };
        let mut child = command.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // It fails only when the worker has died, which `exited` shows.
            let _ = stdin.write_all(input);
        }
        Ok(Self(child))
    }

    pub fn exited(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(Some(_)))
    }

    /// Kill it if it still runs, and collect it.
    pub fn end(mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
