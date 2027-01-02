//! **A directory that others can open is refused with the command that repairs the whole home**
//! (`platform::private_directory`), never repaired silently. After a change to that command run it on a copied home,
//! and then Meridian: on Windows one that looks right can leave the files with no access for anyone. Put links to a
//! directory outside in that home, and compare its rights before and after: `icacls /T` goes through links, also with
//! `/L`. Run it as another administrator too, for which a task that runs as SYSTEM will do, and look at the owner of
//! the home itself afterwards: Meridian checks that of the directories in it, and wouldn't tell you.

#[path = "links.rs"]
mod links;
#[path = "no_directory.rs"]
mod no_directory;
#[path = "tasks.rs"]
pub mod service;

pub use links::{is_link, link, open_in};
pub use service::run_as_service;

use meridian_engine::ATTEMPT_VARIABLE;
use meridian_engine::windows_process::{Creation, null_stream};
use no_directory::no_directory;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::time::Duration;
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_LOCK_VIOLATION, ERROR_PIPE_BUSY,
    ERROR_SHARING_VIOLATION, LocalFree, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, GetAce, GetTokenInformation,
    OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_DUPLICATE, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, READ_CONTROL,
};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::SystemInformation::{
    ComputerNamePhysicalDnsHostname, GetComputerNameExW,
};
use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, GetCurrentProcess,
    OpenProcessToken, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::GetUserNameW;

/// The metadata of a pipe can't be read, so whoever asks for it is told.
pub fn open_without_waiting(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Where an open file really is, as `canonicalize` has it. `None` once another one has its name, or none has: until it is
/// closed the system keeps it in a directory of its own, `$Extend\$Deleted`.
pub fn path_of(file: &File) -> io::Result<Option<PathBuf>> {
    let mut path = vec![0_u16; 32 << 10];
    let (handle, room) = (file.as_raw_handle(), path.len() as u32);
    // SAFETY: it writes at most as much as there is room for, and the handle is open.
    let length = unsafe { GetFinalPathNameByHandleW(handle, path.as_mut_ptr(), room, 0) } as usize;
    match length {
        0 => Err(io::Error::last_os_error()),
        length if length >= path.len() => Err(io::ErrorKind::InvalidFilename.into()),
        length => {
            let path = PathBuf::from(OsString::from_wide(&path[..length]));
            let is_gone = path
                .components()
                .nth(2)
                .is_some_and(|it| it.as_os_str() == "$Extend");
            Ok((!is_gone).then_some(path))
        }
    }
}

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
    try_lock_at(file, u64::MAX - 2)
}

/// Locks byte 0, matching Python Meridian's lock on shared lock files.
pub fn try_lock_first(file: &File) -> io::Result<bool> {
    try_lock_at(file, 0)
}

fn try_lock_at(file: &File, offset: u64) -> io::Result<bool> {
    let mut overlapped = OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: offset as u32,
                OffsetHigh: (offset >> 32) as u32,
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
) -> io::Result<Detached> {
    let log = match log {
        Some(log) => open_shared(log, true)?.into(),
        None => null_stream()?,
    };
    // The job of a spawn's CLI forbids leaving it, and would take a daemon along when the CLI ends. The
    // spawn's shim, which is outside, starts one. A chat's lets a daemon out.
    let may_stay = std::env::var_os(ATTEMPT_VARIABLE).is_none();
    match start_apart(image, args, env, null_stream()?, log, may_stay) {
        Err(error) if !may_stay && is_refused(&error) => Ok(Detached(None)),
        started => started.map(|it| Detached(Some(it))),
    }
}

/// A daemon that this program started, or none if it isn't allowed to.
pub struct Detached(Option<OwnedHandle>);

impl Detached {
    pub fn runs(&self) -> io::Result<bool> {
        Ok(self.0.as_ref().is_some_and(|it| !has_ended(it)))
    }
}

fn has_ended(process: &OwnedHandle) -> bool {
    // SAFETY: the handle is open.
    unsafe { WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_OBJECT_0 }
}

fn is_refused(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32)
}

/// Without this program's console, not holding its directory open, and outside its job: that of an ssh
/// session or a terminal kills everything in it when it closes. A job may forbid leaving it, and then
/// the program runs inside, if it may.
fn start_apart(
    image: &Path,
    args: &[OsString],
    env: &[(OsString, OsString)],
    stdin: OwnedHandle,
    stderr: OwnedHandle,
    may_stay: bool,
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
        flags: DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB,
    };
    let created = match creation.create() {
        Err(error) if may_stay && is_refused(&error) => {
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

/// A virus scanner may hold a new file, or the one in its place, for a moment.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    const RETRIES: usize = 5;
    const PAUSE: Duration = Duration::from_millis(20);
    for _ in 0..RETRIES {
        match std::fs::rename(from, to) {
            Err(error) if is_held(&error) => std::thread::sleep(PAUSE),
            renamed => return renamed,
        }
    }
    std::fs::rename(from, to)
}

fn is_held(error: &io::Error) -> bool {
    let held = [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION];
    held.iter()
        .any(|code| error.raw_os_error() == Some(*code as i32))
}

/// Where this user's throwaway files go. The system has one place for each user.
pub fn temporary_directory() -> std::path::PathBuf {
    std::env::temp_dir().join("meridian")
}

/// Create the directory if needed, open to nobody but this user, and refuse one that another account owns or may use.
/// `whole` is the directory of Meridian's that it is in, or itself: what was copied together is repaired together.
pub fn private_directory(path: &Path, whole: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let access = OwnAccess::new()?;
    let name = wide(path);
    // SAFETY: the name ends with a NUL, and the attributes live through the call.
    let created = unsafe { CreateDirectoryW(name.as_ptr(), &access.attributes()) };
    if created != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
        return Err(error);
    }
    let found = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        // The first is needed to open a directory, and with the second a link is no directory.
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let plain = |path: &Path| {
        let text = path.display().to_string();
        text.strip_prefix(r"\\?\")
            .map_or(text.clone(), str::to_owned)
    };
    let kind = found.metadata()?.file_type();
    let (why, repair) = if !kind.is_dir() {
        no_directory(path, kind)
    } else {
        let Access {
            is_owner,
            is_shared,
        } = access_to(&found, SE_FILE_OBJECT)?;
        let (whole, own) = (plain(whole), own_sid()?);
        // All below takes its access from the top, which is put right last: cut off before, others still have access
        // and it is refused again. `/T` would go through links and change what they lead to, also with `/L`, so
        // PowerShell looks for the directories. No `$`, which PowerShell would replace where this is pasted, and
        // quoted, as it takes a `(` for its own. Without `*` a SID would be a name.
        let mut changes = vec!["icacls {} /reset /L /C /Q".to_owned()];
        let mut give_top = String::new();
        if !is_owner {
            // Without the first, icacls may do nothing to it. The administrator may be another account than this one.
            changes.insert(0, "takeown /F {}".to_owned());
            changes.push(format!("icacls {{}} /setowner '*{own}' /L /C /Q"));
            // Before the last line, which can end the refusal: nobody would look at the top's owner after that.
            give_top = format!("icacls \"{whole}\" /setowner \"*{own}\" /Q\n");
        }
        let changes = changes.join("; ");
        let change_in = |directory: &str| changes.replace("{}", &format!("({directory} + '\\*')"));
        let quoted = format!("'{}'", whole.replace('\'', "''"));
        let repair = format!(
            "icacls \"{whole}\" /reset /Q\n\
             powershell -NoProfile -Command \"& {{ {}; Get-ChildItem -LiteralPath {quoted} -Recurse -Force -Attributes \
             Directory+!ReparsePoint | ForEach-Object {{ {} }} }} | Out-Null\"\n\
             {give_top}icacls \"{whole}\" /inheritance:r /grant:r \"*{own}:(OI)(CI)F\" /Q",
            change_in(&quoted),
            change_in("(Get-Variable _ -ValueOnly).FullName"),
        );
        match (is_owner, is_shared) {
            (true, false) => return Ok(()),
            (true, true) => (
                "other accounts have access to it, as after it was copied or restored. To repair it, run:"
                    .to_owned(),
                repair,
            ),
            (false, _) => (
                "it belongs to another account, as after it was copied or restored. To repair it, run this in a \
                 terminal opened as administrator:"
                    .to_owned(),
                format!("takeown /F \"{whole}\"\n{repair}"),
            ),
        }
    };
    let problem = format!(
        "{} must be this user's alone, and {why}\n{repair}",
        plain(path)
    );
    Err(io::Error::new(io::ErrorKind::PermissionDenied, problem))
}

/// Who may do anything with something.
struct Access {
    is_owner: bool,
    /// Others are let in too.
    is_shared: bool,
}

fn access_to(object: &impl AsRawHandle, kind: SE_OBJECT_TYPE) -> io::Result<Access> {
    let own = own_sid()?;
    let (mut owner, mut list) = (null_mut(), null_mut());
    let mut descriptor = Allocated(null_mut());
    // Without a list everyone is let in.
    let mut is_shared = false;
    // SAFETY: the object is open. What is filled in points into the descriptor, which outlives its use,
    // and an entry that allows something has the SID it allows it to at its end.
    unsafe {
        check_code(GetSecurityInfo(
            object.as_raw_handle(),
            kind,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut list,
            null_mut(),
            &mut descriptor.0,
        ))?;
        if list.is_null() {
            is_shared = true;
        } else {
            for at in 0..(*list).AceCount.into() {
                let mut entry = null_mut();
                check(GetAce(list, at, &mut entry))?;
                let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
                is_shared |= match u32::from((*entry).Header.AceType) {
                    ACCESS_DENIED_ACE_TYPE => continue,
                    ACCESS_ALLOWED_ACE_TYPE => {
                        sid_text((&raw mut (*entry).SidStart).cast())? != own
                    }
                    // Of a kind that nothing of Meridian's has.
                    _ => true,
                };
            }
        }
        let is_owner = sid_text(owner)? == own;
        Ok(Access {
            is_owner,
            is_shared,
        })
    }
}

/// Windows hides no process of this user's.
pub fn pid_namespace() -> Option<(String, String)> {
    None
}

/// Agents of a daemon in a desktop's session end with that session, whatever they do. Over ssh there is none.
pub fn ends_at_logout(_supervised: bool) -> Option<(&'static str, &'static str)> {
    let mut session = 0;
    // SAFETY: `session` outlives the call.
    let known = unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } != 0;
    (known && session != 0).then_some((
        "signing out of this PC's desktop ends Meridian's daemon and every agent it runs",
        "Lock the PC or switch to another user instead of signing out, while agents run.",
    ))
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

/// NTFS writes down a rename by itself, and has no way to wait for that.
pub fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Of the user this program runs as, whatever its environment says or leaves out.
pub fn login_name() -> String {
    let mut name = [0_u16; 257];
    let mut length = name.len() as u32;
    // SAFETY: the buffer is as long as is said, and what is written ends with a NUL that `length` counts.
    match unsafe { GetUserNameW(name.as_mut_ptr(), &mut length) } {
        0 => "user".to_owned(),
        _ => String::from_utf16_lossy(&name[..(length as usize).saturating_sub(1)]),
    }
}

/// Where the environment comes from of something that nobody at this machine starts: the one that the system gives the
/// user's programs, as the registry has it now. This program's own is of whoever started it.
pub struct LoginShell;

impl LoginShell {
    pub fn of_user() -> io::Result<Self> {
        Ok(Self)
    }

    /// For whoever misses a program on the `PATH` that it gives.
    pub fn about_path(&self) -> String {
        "this user's environment variables, as Windows has them. The directory belongs in the `Path` there, and not in a \
         PowerShell profile"
            .to_owned()
    }

    /// It runs nothing, so it needs no limit.
    pub fn environment(&self, _limit: Duration) -> io::Result<Vec<(String, String)>> {
        let mut token = null_mut();
        // SAFETY: the handle that this makes is owned from the next line on.
        let opened = unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                &mut token,
            )
        };
        if opened == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: it was just opened, and nobody else has it.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let mut block = null_mut();
        // SAFETY: the token is open. Zero: nothing of this program's own environment.
        if unsafe { CreateEnvironmentBlock(&mut block, token.as_raw_handle(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut env = Vec::new();
        let mut at = block.cast::<u16>().cast_const();
        // SAFETY: the block is texts that each end with a NUL, and after the last there is one more.
        unsafe {
            while *at != 0 {
                let length = (0..).take_while(|it| *at.add(*it) != 0).count();
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(at, length));
                // `=C:=C:\\` and the like say where a shell was on each drive.
                if let Some((name, value)) = text.split_once('=').filter(|(it, _)| !it.is_empty()) {
                    env.push((name.to_owned(), value.to_owned()));
                }
                at = at.add(length + 1);
            }
            DestroyEnvironmentBlock(block);
        }
        Ok(env)
    }
}

/// What the machine calls itself. Empty when it can't say.
pub fn host_name() -> String {
    let mut name = [0_u16; 256];
    let mut length = name.len() as u32;
    // SAFETY: the buffer is as long as is said. `length` becomes that of the name, without its NUL.
    let got = unsafe {
        GetComputerNameExW(
            ComputerNamePhysicalDnsHostname,
            name.as_mut_ptr(),
            &mut length,
        )
    };
    match got {
        0 => String::new(),
        _ => String::from_utf16_lossy(&name[..length as usize]),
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

/// A program without a console isn't asked: it is ended.
pub struct Termination;

impl Termination {
    pub fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub async fn asked(&mut self) {
        std::future::pending().await
    }
}

/// Windows has no such limit that a daemon would reach.
pub fn raise_file_limit() -> io::Result<()> {
    Ok(())
}

/// While a CLI has the console, what is typed to interrupt it reaches this program too. This is a
/// handler, since a program told to ignore Ctrl-C hands that on to what it starts.
pub fn ignore_interrupts(ignored: bool) -> io::Result<()> {
    unsafe extern "system" fn swallow(event: u32) -> i32 {
        i32::from(matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT))
    }
    // SAFETY: the handler is a function that touches nothing.
    check(unsafe { SetConsoleCtrlHandler(Some(swallow), i32::from(ignored)) })
}

/// Have another program take the place of this one, as far as Windows has that: this one waits, and ends with its code. It
/// returns only if that can't start.
pub fn run_instead(mut command: Command) -> io::Error {
    let ended = ignore_interrupts(true).and_then(|()| command.status());
    match ended {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(error) => error,
    }
}

/// Git asks for no more there, of a file either.
pub fn can_enter(path: &Path) -> bool {
    path.exists()
}

/// Make `name` in the directory mean this program. One that runs can't be replaced: it stays, and finds in
/// `<name>.target` what it should be by now.
pub fn link_program(image: &Path, directory: &Path, name: &str) -> io::Result<()> {
    // As it is named, since an install may change where a link in it leads.
    let image_name = image.to_str().ok_or_else(|| {
        let problem = format!("{} isn't Unicode", image.display());
        io::Error::new(io::ErrorKind::InvalidInput, problem)
    })?;
    let written = directory.join(format!("{name}.target.tmp"));
    std::fs::write(&written, image_name)?;
    rename(&written, &directory.join(format!("{name}.target")))?;
    let link = directory.join(format!("{name}.exe"));
    let temporary = directory.join(format!("{name}.tmp"));
    let _ = std::fs::remove_file(&temporary);
    if std::fs::hard_link(image, &temporary).is_err() {
        std::fs::copy(image, &temporary)?;
    }
    match std::fs::rename(&temporary, &link) {
        Err(problem) => {
            let _ = std::fs::remove_file(&temporary);
            if link.exists() { Ok(()) } else { Err(problem) }
        }
        Ok(()) => Ok(()),
    }
}

/// Make a claim (`ids`), which says `target`. Of those who do it at once one alone succeeds.
pub fn claim(target: &Path, path: &Path) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    io::Write::write_all(&mut file, target.as_os_str().as_encoded_bytes())
}

/// Of all that isn't acknowledged yet, so that what must go first waits for little.
pub fn limit_unsent(tcp: &tokio::net::TcpStream) -> io::Result<()> {
    socket2::SockRef::from(tcp).set_send_buffer_size(128 << 10)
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

/// The program at the other end.
pub fn client_pid(stream: &ServerStream) -> io::Result<u32> {
    let mut pid = 0;
    // SAFETY: the pipe is open and `pid` outlives the call.
    check(unsafe { GetNamedPipeClientProcessId(stream.as_raw_handle(), &mut pid) })?;
    Ok(pid)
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
    let Access {
        is_owner,
        is_shared,
    } = access_to(pipe, SE_KERNEL_OBJECT)?;
    if is_owner && !is_shared {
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

/// A shim this program started.
pub struct ShimProcess(OwnedHandle);

impl ShimProcess {
    /// With `input` as its whole stdin.
    pub fn start(
        image: &Path,
        env: &[(OsString, OsString)],
        stderr: File,
        input: &[u8],
    ) -> io::Result<Self> {
        let (reader, mut writer) = io::pipe()?;
        let args = ["shim".into()];
        let process = start_apart(image, &args, env, reader.into(), stderr.into(), true)?;
        // It fails only when the shim has died, which `exited` shows.
        let _ = writer.write_all(input);
        Ok(Self(process))
    }

    pub fn exited(&mut self) -> bool {
        has_ended(&self.0)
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

/// Windows' allocator does it by itself.
pub fn give_memory_back() {}
