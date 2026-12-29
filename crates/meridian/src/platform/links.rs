//! Links that need no right of an administrator's, unlike a symlink, and who has a file open.

use super::{check, identity, path_of, wide};
use meridian_engine::plain_path;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessHandleInformation};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, RtlNtStatusToDosError, STATUS_INFO_LENGTH_MISMATCH,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_DATA, FILE_TYPE_DISK,
    FILE_WRITE_DATA, GetFileType,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION,
};

/// Make `link` mean what is at `target`, a whole path: a junction to a directory, and another name for a file, which has to be
/// on the same drive. Whoever deletes the link, or the directory that it is in, leaves the target as it is.
pub fn link(target: &Path, link: &Path) -> io::Result<()> {
    match fs::metadata(target)?.is_dir() {
        true => junction(target, link),
        false => fs::hard_link(target, link),
    }
}

fn junction(target: &Path, link: &Path) -> io::Result<()> {
    // The system takes only its own separator there.
    let target: PathBuf = plain_path(target).components().collect();
    let name = wide(&target);
    let mut names = wide(r"\??\");
    names.pop();
    names.extend(&name);
    let (length, whole) = (names.len() * 2, (names.len() + name.len()) * 2);
    names.extend(&name);
    let too_long = |_| io::Error::from(io::ErrorKind::InvalidFilename);
    let size = |bytes: usize| u16::try_from(bytes).map_err(too_long);
    let mut data = Vec::new();
    data.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    // Where the two names are, without the NUL at the end of each: the one that counts, and the one to show.
    let shown = size(name.len() * 2 - 2)?;
    let head = [
        size(whole + 8)?,
        0,
        0,
        size(length)? - 2,
        size(length)?,
        shown,
    ];
    data.extend(head.iter().flat_map(|it| it.to_le_bytes()));
    data.extend(names.iter().flat_map(|it| it.to_le_bytes()));
    fs::create_dir(link)?;
    let made = || {
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
        let directory = OpenOptions::new()
            .write(true)
            .custom_flags(flags)
            .open(link)?;
        let mut written = 0;
        // SAFETY: the handle is open, and the system reads as much as there is.
        check(unsafe {
            DeviceIoControl(
                directory.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                data.len() as u32,
                null_mut(),
                0,
                &mut written,
                null_mut(),
            )
        })
    };
    let made = made();
    if made.is_err() {
        let _ = fs::remove_dir(link);
    }
    made
}

/// Whether that link is still there and means what is at `target` now. A file that was replaced since, on either side, is another one.
pub fn is_link(target: &Path, link: &Path) -> bool {
    match fs::read_link(link) {
        Ok(to) => plain_path(&to) == plain_path(target).components().collect::<PathBuf>(),
        Err(_) => identity(link).is_ok_and(|it| identity(target).is_ok_and(|other| it == other)),
    }
}

/// The files directly in this directory that a process of this user has open, by what that process has open: to ask each file
/// in the directory who uses it takes milliseconds of each.
///
/// **It may hang**, as the system waits with some questions about a pipe until a read of it is over. So don't ask it where
/// somebody waits. It asks only of what was opened to read and to write, which no end of a plain pipe is.
pub fn open_in(pid: u32, directory: &Path) -> io::Result<Vec<PathBuf>> {
    const BOTH: u32 = FILE_READ_DATA | FILE_WRITE_DATA;
    let directory = directory.canonicalize()?;
    // SAFETY: it only opens the process, and what comes back is owned here.
    let process = unsafe {
        let access = PROCESS_QUERY_INFORMATION | PROCESS_DUP_HANDLE;
        let process = OpenProcess(access, 0, pid);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(process)
    };
    let mut found = Vec::new();
    for it in handles(&process)?
        .iter()
        .filter(|it| it.access & BOTH == BOTH)
    {
        // One that is closed meanwhile isn't open.
        if let Some(file) = its_file(&process, it.handle)
            && let Ok(Some(path)) = path_of(&file)
            && path.parent() == Some(&directory)
        {
            found.push(path);
        }
    }
    Ok(found)
}

/// `PROCESS_HANDLE_TABLE_ENTRY_INFO`, which `windows-sys` leaves out.
#[repr(C)]
#[derive(Clone, Copy)]
struct Open {
    handle: usize,
    handles: usize,
    pointers: usize,
    access: u32,
    kind: u32,
    attributes: u32,
    reserved: u32,
}

fn handles(process: &OwnedHandle) -> io::Result<Vec<Open>> {
    // Their number, a word that means nothing, and then each. Room for as many as a usual process has.
    const HEAD: usize = 2;
    const EACH: usize = size_of::<Open>() / size_of::<usize>();
    let mut found = vec![0_usize; HEAD + 1024 * EACH];
    loop {
        let mut needed = 0;
        // SAFETY: the handle is open, and the system writes at most as much as there is room for.
        let status = unsafe {
            NtQueryInformationProcess(
                process.as_raw_handle(),
                ProcessHandleInformation,
                found.as_mut_ptr().cast(),
                size_of_val(&found[..]) as u32,
                &mut needed,
            )
        };
        match status {
            STATUS_INFO_LENGTH_MISMATCH => found = vec![0; found.len() * 2],
            0.. => break,
            // SAFETY: it only looks the number up.
            _ => {
                return Err(io::Error::from_raw_os_error(
                    unsafe { RtlNtStatusToDosError(status) } as i32,
                ));
            }
        }
    }
    let each = found[HEAD..].as_chunks::<EACH>().0.iter().take(found[0]);
    // SAFETY: the system wrote one there, all of whose bits are plain data.
    Ok(each
        .map(|it| unsafe { it.as_ptr().cast::<Open>().read_unaligned() })
        .collect())
}

/// What the process has open by this handle, if it is a file on a disk.
fn its_file(process: &OwnedHandle, handle: usize) -> Option<File> {
    // SAFETY: both processes are open, and what comes back is owned here.
    unsafe {
        let mut file = null_mut();
        let made = DuplicateHandle(
            process.as_raw_handle(),
            handle as _,
            GetCurrentProcess(),
            &mut file,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        );
        let file = (made != 0).then(|| File::from_raw_handle(file))?;
        (GetFileType(file.as_raw_handle()) == FILE_TYPE_DISK).then_some(file)
    }
}
