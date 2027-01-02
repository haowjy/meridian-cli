#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod linux;
#[path = "login.rs"]
mod login;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod macos;
#[path = "no_directory.rs"]
mod no_directory;
#[cfg(target_os = "linux")]
#[path = "systemd.rs"]
pub mod service;
#[cfg(target_os = "macos")]
#[path = "launchd.rs"]
pub mod service;

#[cfg(target_os = "linux")]
pub use linux::{listens_on, open_in};
pub use login::LoginShell;
#[cfg(target_os = "macos")]
pub use macos::open_in;
use no_directory::no_directory;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::signal::unix::{Signal, SignalKind, signal};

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

pub fn try_lock_first(file: &File) -> io::Result<bool> {
    try_lock(file)
}

pub fn detach(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> io::Result<Detached> {
    #[cfg(target_os = "linux")]
    if let Some(unit) = linux::start_service(image, args, env, log) {
        return Ok(Detached::Unit(unit));
    }
    #[cfg(target_os = "linux")]
    if linux::is_walled_in() {
        return Ok(Detached::Nothing);
    }
    let (stdin, held) = io::pipe()?;
    let mut command = Command::new(image);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir("/")
        .stdin(stdin)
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
    command.spawn()?.wait()?;
    Ok(Detached::Process(held))
}

/// A daemon that this program started, and whose parent it isn't.
pub enum Detached {
    #[cfg(target_os = "linux")]
    Unit(String),
    /// It isn't to run where this program is. The spawn's shim, which is outside, starts one.
    #[cfg(target_os = "linux")]
    Nothing,
    /// The other end of its stdin, on which nothing ever comes.
    Process(io::PipeWriter),
}

impl Detached {
    pub fn runs(&self) -> io::Result<bool> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Unit(name) => service::has_process(name),
            #[cfg(target_os = "linux")]
            Self::Nothing => Ok(false),
            Self::Process(held) => {
                let mut ask = libc::pollfd {
                    fd: held.as_raw_fd(),
                    // macOS says that the other end is closed only to whoever wants to write.
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: `ask` is one entry and outlives the call, which doesn't wait.
                check(unsafe { libc::poll(&mut ask, 1, 0) })?;
                Ok(ask.revents & (libc::POLLERR | libc::POLLHUP) == 0)
            }
        }
    }
}

/// Become the service's daemon, with this environment and no other: launchd adds what the person has set
/// for every program. Returns only when it can't.
pub fn run_as_service(
    _name: &str,
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: &Path,
) -> io::Result<()> {
    let mut command = Command::new(image);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(open_shared(log, true)?);
    Err(command.exec())
}

/// The system asking this program to end, as at a shutdown.
pub struct Termination(Signal);

impl Termination {
    pub fn new() -> io::Result<Self> {
        signal(SignalKind::terminate()).map(Self)
    }

    pub async fn asked(&mut self) {
        self.0.recv().await;
    }
}

/// A new file only this user can read.
pub fn create_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600).open(path)
}

pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Create the directory if needed, and refuse one that another user could read or put things in. `whole` is the
/// directory of Meridian's that it is in, or itself: what was copied together is repaired together.
pub fn private_directory(path: &Path, whole: &Path) -> io::Result<()> {
    match DirBuilder::new().recursive(true).mode(0o700).create(path) {
        // Something else is there, or a link that leads nowhere.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        created => created?,
    }
    let found = fs::symlink_metadata(path)?;
    // SAFETY: it only reads this process's user.
    let user = unsafe { libc::geteuid() };
    let whole = whole.to_string_lossy().replace('\'', r"'\''");
    let (why, repair) = if !found.is_dir() {
        no_directory(path, found.file_type())
    } else if found.uid() != user {
        let repair = format!("sudo chown -R {user} '{whole}'");
        let why = "it belongs to another user. To make it yours, run:";
        (why.to_owned(), repair)
    } else if found.mode() & 0o077 != 0 {
        let repair = format!("chmod -R go= '{whole}'");
        let why =
            "other users have access to it, as after it was copied or restored. To repair it, run:";
        (why.to_owned(), repair)
    } else {
        return Ok(());
    };
    let problem = format!(
        "{} must be this user's alone (mode 0700), and {why}\n{repair}",
        path.display()
    );
    Err(io::Error::new(io::ErrorKind::PermissionDenied, problem))
}

/// A variable for a CLI's environment, by which what it runs can tell whether it still sees the CLI's processes. macOS
/// hides none.
pub fn pid_namespace() -> Option<(String, String)> {
    #[cfg(target_os = "linux")]
    return linux::pid_namespace().map(|it| (linux::PID_NAMESPACE_VARIABLE.to_owned(), it));
    #[cfg(not(target_os = "linux"))]
    None
}

/// Why agents that the daemon started end when the person logs out, and how to prevent it. `None` when they don't.
/// `supervised` says that the daemon is the home's service.
#[cfg(target_os = "linux")]
pub fn ends_at_logout(_supervised: bool) -> Option<(&'static str, &'static str)> {
    linux::ends_at_logout()
}

/// An agent of launchd's is in the session of whoever is logged in at the screen. At its end `loginwindow` kills all
/// that is in it, also what has a session of its own by then. A daemon that was started over ssh isn't in it, and
/// nothing says which one this is unless it is the service.
#[cfg(target_os = "macos")]
pub fn ends_at_logout(supervised: bool) -> Option<(&'static str, &'static str)> {
    supervised.then_some((
        "logging out at this Mac's screen ends Meridian's daemon and every agent it runs",
        "Lock the screen or switch to another user instead of logging out, while agents run.",
    ))
}

/// Opening a pipe would wait for whoever writes to it.
pub fn open_without_waiting(path: &Path) -> io::Result<File> {
    let flags = libc::O_NONBLOCK | libc::O_NOCTTY;
    OpenOptions::new().read(true).custom_flags(flags).open(path)
}

/// Where an open file really is. `None` once another one has its name, or none has.
#[cfg(target_os = "linux")]
pub fn path_of(file: &File) -> io::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStrExt;
    let path = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    // The system adds this then.
    let is_gone = path.as_os_str().as_bytes().ends_with(b" (deleted)");
    Ok((!is_gone).then_some(path))
}

#[cfg(target_os = "macos")]
pub fn path_of(file: &File) -> io::Result<Option<PathBuf>> {
    use std::os::unix::ffi::OsStringExt;
    let mut path = vec![0_u8; libc::PATH_MAX as usize];
    // SAFETY: it writes at most `PATH_MAX` bytes to `path`, and the descriptor is open.
    check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) })?;
    path.truncate(path.iter().position(|it| *it == 0).unwrap_or(path.len()));
    Ok(Some(OsString::from_vec(path).into()))
}

/// Make a rename in it last through a power cut.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

/// Of the user this program runs as, whatever its environment says or leaves out.
pub fn login_name() -> String {
    // SAFETY: `getpwuid` gives nothing or an entry that is good until the next such call. The daemon calls it on its one
    // thread, and a command on its own.
    let name = unsafe {
        let entry = libc::getpwuid(libc::geteuid());
        if entry.is_null() {
            return "user".to_owned();
        }
        std::ffi::CStr::from_ptr((*entry).pw_name)
    };
    name.to_string_lossy().into_owned()
}

/// What the machine calls itself. Empty when it can't say.
pub fn host_name() -> String {
    let mut name = [0_u8; 256];
    // SAFETY: it writes at most as many bytes as is said.
    let got = check(unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) });
    let name = std::ffi::CStr::from_bytes_until_nul(&name);
    match (got, name) {
        (Ok(_), Ok(name)) => name.to_string_lossy().into_owned(),
        _ => String::new(),
    }
}

/// Tells a program file from another that takes its place.
pub type Identity = (u64, u64);

pub fn identity(path: &Path) -> io::Result<Identity> {
    let found = fs::metadata(path)?;
    Ok((found.dev(), found.ino()))
}

/// Leads to the file this process runs, on Linux even when it is no longer where it was.
pub fn running_image() -> io::Result<PathBuf> {
    match cfg!(target_os = "linux") {
        true => Ok("/proc/self/exe".into()),
        false => std::env::current_exe(),
    }
}

/// The daemon has a file open for every shim and client, and macOS allows 256 by default.
pub fn raise_file_limit() -> io::Result<()> {
    const WANTED: libc::rlim_t = 8192;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` outlives both calls.
    unsafe {
        check(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit))?;
        let wanted = limit.rlim_max.min(WANTED);
        if limit.rlim_cur < wanted {
            limit.rlim_cur = wanted;
            check(libc::setrlimit(libc::RLIMIT_NOFILE, &limit))?;
        }
    }
    Ok(())
}

/// While a CLI has the terminal, what is typed to interrupt it reaches this program too. A CLI that is
/// started meanwhile isn't affected: the engine resets its signals.
pub fn ignore_interrupts(ignored: bool) -> io::Result<()> {
    let action = if ignored {
        libc::SIG_IGN
    } else {
        libc::SIG_DFL
    };
    for signal in [libc::SIGINT, libc::SIGQUIT] {
        // SAFETY: no handler of this program's is set, so none runs.
        if unsafe { libc::signal(signal, action) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Have another program take the place of this one. It returns only if that can't start.
pub fn run_instead(mut command: Command) -> io::Error {
    command.exec()
}

/// Of a directory whether names in it can be looked up, and of a file whether it can be run: the system asks both alike, and so
/// does git where it looks for a directory.
pub fn can_enter(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes());
    // SAFETY: the text lives until the call is over.
    path.is_ok_and(|it| unsafe { libc::access(it.as_ptr(), libc::X_OK) } == 0)
}

/// Make `name` in the directory mean this program.
pub fn link_program(image: &Path, directory: &Path, name: &str) -> io::Result<()> {
    let temporary = directory.join(format!("{name}.tmp"));
    let _ = fs::remove_file(&temporary);
    std::os::unix::fs::symlink(image, &temporary)?;
    fs::rename(&temporary, directory.join(name))
}

/// Make `link` mean what is at `target`, a whole path. Whoever deletes the link, or the directory that it is in, leaves the
/// target as it is.
pub fn link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// Make a claim (`ids`), which says `target`. Of those who do it at once one alone succeeds.
pub fn claim(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// Whether that link is still there. What is at the target may have changed.
pub fn is_link(target: &Path, link: &Path) -> bool {
    fs::read_link(link).is_ok_and(|it| it == target)
}

/// Have the connection say that it is full once a little waits to be sent. By itself the system takes megabytes, and
/// what must go first can't pass those: on a slow link a ping would be answered too late.
#[cfg(target_os = "linux")]
pub fn limit_unsent(tcp: &TcpStream) -> io::Result<()> {
    socket2::SockRef::from(tcp).set_tcp_notsent_lowat(32 << 10)
}

/// macOS goes by that limit only when it wakes a writer, and not when one writes, so here it is all that isn't
/// acknowledged yet.
#[cfg(target_os = "macos")]
pub fn limit_unsent(tcp: &TcpStream) -> io::Result<()> {
    socket2::SockRef::from(tcp).set_send_buffer_size(128 << 10)
}

/// Names this boot of the machine.
#[cfg(target_os = "linux")]
pub fn boot_id() -> Option<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_owned())
}

/// Not the boot time, which moves when the clock is set.
#[cfg(target_os = "macos")]
pub fn boot_id() -> Option<String> {
    let mut id = [0_u8; 64];
    let mut length = id.len();
    let name = c"kern.bootsessionuuid".as_ptr();
    let (value, none) = (id.as_mut_ptr().cast(), std::ptr::null_mut());
    // SAFETY: it writes at most `length` bytes to `id`.
    check(unsafe { libc::sysctlbyname(name, value, &mut length, none, 0) }).ok()?;
    let text = std::ffi::CStr::from_bytes_until_nul(&id).ok()?;
    Some(text.to_str().ok()?.to_owned())
}

/// Where this user's throwaway files go, for good: `TMPDIR` is another directory in some sandboxes, and one that they don't share.
pub fn temporary_directory() -> PathBuf {
    // SAFETY: it only reads this process's user.
    system_temporary().join(format!("meridian-{}", unsafe { libc::geteuid() }))
}

#[cfg(not(target_os = "macos"))]
fn system_temporary() -> PathBuf {
    "/tmp".into()
}

#[cfg(target_os = "macos")]
fn system_temporary() -> PathBuf {
    let mut path = [0_u8; libc::PATH_MAX as usize];
    let name = libc::_CS_DARWIN_USER_TEMP_DIR;
    // SAFETY: it writes at most that many bytes to `path`, and a closing NUL.
    let length = unsafe { libc::confstr(name, path.as_mut_ptr().cast(), path.len()) };
    let found = std::ffi::CStr::from_bytes_until_nul(&path).ok();
    let found = found.and_then(|it| it.to_str().ok());
    let found = found.filter(|it| length > 0 && !it.is_empty());
    found.unwrap_or("/tmp").into()
}

pub type ServerStream = UnixStream;
pub type ClientStream = UnixStream;

/// macOS allows a socket's path 104 bytes, its closing NUL included.
const LONGEST_SOCKET_PATH: usize = 100;

fn socket(home: &Path, id: &str) -> io::Result<PathBuf> {
    let name = format!("{id}.sock");
    Ok(socket_directory(home, id)?.join(name))
}

/// Where the daemon's socket is. It is made if it isn't there.
fn socket_directory(home: &Path, id: &str) -> io::Result<PathBuf> {
    let mut directory = home.join("s");
    if directory.join(format!("{id}.sock")).as_os_str().len() > LONGEST_SOCKET_PATH {
        // SAFETY: it only reads this process's user.
        directory = format!("/tmp/meridian-next-{}", unsafe { libc::geteuid() }).into();
    }
    let is_in_home = directory.starts_with(home);
    private_directory(&directory, if is_in_home { home } else { &directory })?;
    Ok(directory)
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

/// The program at the other end.
pub fn client_pid(stream: &ServerStream) -> io::Result<u32> {
    let pid = stream.peer_cred()?.pid();
    let pid = pid.and_then(|pid| u32::try_from(pid).ok());
    pid.ok_or_else(|| io::Error::other("the system doesn't say who is asking"))
}

pub async fn connect(home: &Path, id: &str) -> io::Result<ClientStream> {
    UnixStream::connect(socket(home, id)?).await
}

/// A shim this program started.
pub struct ShimProcess(Child);

impl ShimProcess {
    /// In a session of its own, with `input` as its whole stdin.
    pub fn start(
        image: &Path,
        env: &[(OsString, OsString)],
        stderr: File,
        input: &[u8],
    ) -> io::Result<Self> {
        let mut command = Command::new(image);
        // In a list of processes, `/proc/self/exe` would say nothing.
        let name = std::env::args_os().next().unwrap_or_default();
        command
            .arg0(name)
            .arg("shim")
            .env_clear()
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(stderr);
        // SAFETY: `setsid` is async-signal-safe.
        unsafe { command.pre_exec(|| check(libc::setsid()).map(drop)) };
        let mut child = command.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // It fails only when the shim has died, which `exited` shows.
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

/// Memory that was needed only once goes back to the system. By itself the allocator keeps it.
pub fn give_memory_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: it changes nothing that is in use.
    unsafe {
        libc::malloc_trim(0);
    }
}
