use meridian_engine::windows_process::{Creation, null_stream};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_LOCK_VIOLATION, ERROR_PIPE_BUSY, LocalFree,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileInformationByHandle, LOCKFILE_EXCLUSIVE_LOCK,
    LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
};
use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, DETACHED_PROCESS,
    GetCurrentProcess, OpenProcessToken, QueryFullProcessImageNameW, TerminateProcess,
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

/// Without this program's console, not holding its directory open, and outside its job: that of an ssh
/// session or a terminal kills everything in it when it closes. A job may forbid leaving it, and then
/// the program runs inside.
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
    let mut creation = Creation {
        program: image,
        args,
        env,
        cwd: Some(&root),
        stdio: [stdin, null_stream()?, stderr],
        job: None,
        flags: DETACHED_PROCESS
            | CREATE_NEW_PROCESS_GROUP
            | CREATE_NO_WINDOW
            | CREATE_BREAKAWAY_FROM_JOB,
    };
    let created = match creation.create() {
        Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            creation.flags &= !CREATE_BREAKAWAY_FROM_JOB;
            creation.create()?
        }
        created => created?,
    };
    Ok(created.process)
}

pub fn create_private(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Open to this user alone, with everything made in it, when it is this that creates it.
pub fn private_directory(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let access = OwnAccess::new()?;
    let name = wide(path);
    // SAFETY: the name ends with a NUL, and the attributes live through the call.
    let created = unsafe { CreateDirectoryW(name.as_ptr(), &access.attributes()) };
    let error = io::Error::last_os_error();
    if created == 0 && error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
        return Err(error);
    }
    Ok(())
}

fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

fn check(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

fn check_code(code: u32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// Something Windows allocated for its caller to free.
struct Allocated<T>(*mut T);

impl<T> Drop for Allocated<T> {
    fn drop(&mut self) {
        // SAFETY: the function that filled it in says to free it this way.
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// `S-1-5-…`
fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = Allocated(null_mut());
    // SAFETY: the caller's SID is valid, and the text ends with a NUL.
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut text.0))?;
        let length = (0..).take_while(|at| *text.0.add(*at) != 0).count();
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
            text.0, length,
        )))
    }
}

/// This process's user.
fn own_sid() -> io::Result<String> {
    // The SID follows the structure that points to it, and is at most 68 bytes. Aligned as that is.
    let mut user = [0_usize; 32];
    let mut token = null_mut();
    // SAFETY: the token is open while it is asked, and `user` is as long as is said.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut 0,
        ))?;
        sid_text((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// Owned by this user, and open to nobody else.
struct OwnAccess(Allocated<std::ffi::c_void>);

impl OwnAccess {
    fn new() -> io::Result<Self> {
        let user = own_sid()?;
        // An elevated process would otherwise make things that the administrators own.
        let access = wide(format!("O:{user}D:P(A;OICI;GA;;;{user})"));
        let mut descriptor = Allocated(null_mut());
        // SAFETY: the text ends with a NUL.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                access.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor.0,
                null_mut(),
            )
        })?;
        Ok(Self(descriptor))
    }

    /// Good while `self` is.
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: 0,
        }
    }
}

/// Tells a program file from another that takes its place. Not by its times: a file renamed to a name
/// that was just freed gets the old one's.
pub type Identity = (u64, u64);

pub fn identity(path: &Path) -> io::Result<Identity> {
    let file = File::open(path)?;
    // SAFETY: `found` is plain data that the call fills in, and the handle is open.
    let found = unsafe {
        let mut found: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        check(GetFileInformationByHandle(file.as_raw_handle(), &mut found))?;
        found
    };
    let index = u64::from(found.nFileIndexHigh) << 32 | u64::from(found.nFileIndexLow);
    Ok((found.dwVolumeSerialNumber.into(), index))
}

/// Where the file this process runs is by now: an install moves it aside.
pub fn running_image() -> io::Result<PathBuf> {
    let mut name = vec![0_u16; 32 << 10];
    let mut length = name.len() as u32;
    // SAFETY: the handle always names this process, and the buffer is as long as is said.
    check(unsafe {
        QueryFullProcessImageNameW(GetCurrentProcess(), 0, name.as_mut_ptr(), &mut length)
    })?;
    Ok(OsString::from_wide(&name[..length as usize]).into())
}

/// Windows has no such limit that a daemon would reach.
pub fn raise_file_limit() -> io::Result<()> {
    Ok(())
}

/// Make `name` in the directory mean this program. One that runs can't be replaced: it stays.
pub fn link_program(image: &Path, directory: &Path, name: &str) -> io::Result<()> {
    let link = directory.join(format!("{name}.exe"));
    let temporary = directory.join(format!("{name}.tmp"));
    let _ = std::fs::remove_file(&temporary);
    if std::fs::hard_link(image, &temporary).is_err() {
        std::fs::copy(image, &temporary)?;
    }
    match std::fs::rename(&temporary, &link) {
        Err(_) if link.exists() => Ok(()),
        renamed => renamed,
    }
}

/// Windows has no name for a boot, so this keeps one where only memory holds it.
pub fn boot_id() -> Option<String> {
    let (key_name, value_name) = (wide(r"Software\meridian-next-boot"), wide("id"));
    let mut key: HKEY = null_mut();
    // SAFETY: the names end with a NUL, the key is open until it is closed here, and each buffer is
    // as long as is said.
    unsafe {
        let access = KEY_READ | KEY_WRITE;
        let (options, name) = (REG_OPTION_VOLATILE, key_name.as_ptr());
        let made = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            name,
            0,
            null(),
            options,
            access,
            null(),
            &mut key,
            null_mut(),
        );
        check_code(made).ok()?;
        let mut id = [0_u16; 64];
        let mut size = size_of_val(&id) as u32;
        let (value, buffer) = (value_name.as_ptr(), id.as_mut_ptr().cast());
        let none = null_mut();
        let found = RegGetValueW(key, null(), value, RRF_RT_REG_SZ, none, buffer, &mut size);
        let id = if found == 0 {
            let length = id.iter().take_while(|unit| **unit != 0).count();
            Some(String::from_utf16_lossy(&id[..length]))
        } else {
            crate::transport::random_id().ok().filter(|id| {
                let text = wide(id);
                let size = size_of_val(&text[..]) as u32;
                RegSetValueExW(key, value, 0, REG_SZ, text.as_ptr().cast(), size) == 0
            })
        };
        RegCloseKey(key);
        id
    }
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
        let next = serve_pipe(&name, true)?;
        Ok(Self { name, next })
    }

    pub async fn accept(&mut self) -> io::Result<ServerStream> {
        self.next.connect().await?;
        let next = serve_pipe(&self.name, false)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}

fn serve_pipe(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let access = OwnAccess::new()?;
    let mut attributes = access.attributes();
    let mut options = ServerOptions::new();
    options.first_pipe_instance(first);
    let attributes = (&raw mut attributes).cast();
    // SAFETY: the attributes and what they point to live through the call.
    unsafe { options.create_with_security_attributes_raw(name, attributes) }
}

/// Pipe names are anyone's to take, so a client says nothing before it knows whose this one is.
fn must_be_own(pipe: &NamedPipeClient) -> io::Result<()> {
    let mut owner = null_mut();
    let mut descriptor = Allocated(null_mut());
    // SAFETY: the pipe is open, and `owner` points into the descriptor, which outlives its use.
    let owner = unsafe {
        check_code(GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor.0,
        ))?;
        sid_text(owner)?
    };
    if owner == own_sid()? {
        return Ok(());
    }
    let problem = "another user serves this home's pipe";
    Err(io::Error::new(io::ErrorKind::PermissionDenied, problem))
}

pub async fn connect(_home: &Path, id: &str) -> io::Result<ClientStream> {
    loop {
        match ClientOptions::new().open(pipe(id)) {
            // The daemon is between two instances.
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            opened => {
                let pipe = opened?;
                must_be_own(&pipe)?;
                return Ok(pipe);
            }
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

    /// Kill it if it still runs, and wait until it is gone, its lock included.
    pub fn end(self) {
        const LIMIT_MS: u32 = 5000;
        // SAFETY: the handle is open.
        unsafe {
            TerminateProcess(self.0.as_raw_handle(), 1);
            WaitForSingleObject(self.0.as_raw_handle(), LIMIT_MS);
        }
    }
}
