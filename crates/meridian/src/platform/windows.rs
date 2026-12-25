use meridian_engine::windows_process::{Creation, null_stream};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::time::Duration;
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Foundation::{ERROR_LOCK_VIOLATION, ERROR_PIPE_BUSY, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, LOCKFILE_EXCLUSIVE_LOCK,
    LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
};
use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS, TerminateProcess,
    WaitForSingleObject,
};

pub fn open_shared(path: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(create)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
}

pub fn open_for_check(path: &Path) -> io::Result<File> {
    open_shared(path, false)
}

/// Locks one byte far past any content, because Windows keeps others from reading a locked range.
pub fn try_lock(file: &File) -> io::Result<bool> {
    const OFFSET: u64 = u64::MAX - 2;
    let mut overlapped = OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: OFFSET as u32,
                OffsetHigh: (OFFSET >> 32) as u32,
            },
        },
        hEvent: null_mut(),
    };
    let flags = LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY;
    // SAFETY: the handle is open for synchronous I/O, so `overlapped` isn't used after the call.
    let locked = unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &mut overlapped) };
    if locked != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
        return Ok(false);
    }
    Err(error)
}

/// Without asking to leave the caller's job: a worker may be inside one that nothing may leave,
/// which isn't a spawn's and doesn't end with it.
pub fn detach(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    log: Option<&Path>,
) -> io::Result<()> {
    let log = match log {
        Some(log) => open_shared(log, true)?.into(),
        None => null_stream()?,
    };
    start_apart(image, args, env, null_stream()?, log).map(drop)
}

/// Without this program's console, and not holding its directory open.
fn start_apart(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    stdin: OwnedHandle,
    stderr: OwnedHandle,
) -> io::Result<OwnedHandle> {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\"));
    let creation = Creation {
        program: image,
        args,
        env,
        cwd: Some(&root),
        stdio: [stdin, null_stream()?, stderr],
        job: None,
        flags: DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
    };
    Ok(creation.create()?.process)
}

pub fn create_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Private as far as the user's profile, where it is by default, is.
pub fn private_directory(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

pub type ServerStream = NamedPipeServer;
pub type ClientStream = NamedPipeClient;

fn pipe(id: &str) -> String {
    format!(r"\\.\pipe\meridian-next-{id}")
}

pub struct Listener {
    name: String,
    /// The instance the next client gets. There is always one, or clients would find no daemon.
    next: NamedPipeServer,
}

impl Listener {
    pub fn bind(_home: &Path, id: &str) -> io::Result<Self> {
        let name = pipe(id);
        // Fails when another program already serves this name.
        let next = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)?;
        Ok(Self { name, next })
    }

    pub async fn accept(&mut self) -> io::Result<ServerStream> {
        self.next.connect().await?;
        let next = ServerOptions::new().create(&self.name)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}

pub async fn connect(_home: &Path, id: &str) -> io::Result<ClientStream> {
    loop {
        match ClientOptions::new().open(pipe(id)) {
            // The daemon is between two instances.
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            opened => return opened,
        }
    }
}

/// A worker this program started.
pub struct WorkerProcess(OwnedHandle);

impl WorkerProcess {
    /// With `input` as its whole stdin.
    pub fn start(
        image: &Path,
        env: &[(OsString, OsString)],
        stderr: File,
        input: &[u8],
    ) -> io::Result<Self> {
        let (reader, mut writer) = io::pipe()?;
        let args = ["worker".into()];
        let process = start_apart(image, &args, env, reader.into(), stderr.into())?;
        // It fails only when the worker has died, which `exited` shows.
        let _ = writer.write_all(input);
        Ok(Self(process))
    }

    pub fn exited(&mut self) -> bool {
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }

    /// Kill it if it still runs.
    pub fn end(self) {
        // SAFETY: the handle is open.
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
    }
}
