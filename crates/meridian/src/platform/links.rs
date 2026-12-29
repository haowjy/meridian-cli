//! Links that need no right of an administrator's, unlike a symlink, and who has a file open.

use super::{check, wide};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use windows_sys::Wdk::Storage::FileSystem::{
    FileProcessIdsUsingFileInformation, NtQueryInformationFile,
};
use windows_sys::Win32::Foundation::{RtlNtStatusToDosError, STATUS_INFO_LENGTH_MISMATCH};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;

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
    let target: PathBuf = meridian_engine::plain_path(target).components().collect();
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

/// The files directly in this directory that a process of this user has open.
pub fn open_in(pid: u32, directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        // One that is gone meanwhile isn't open.
        if users(&path).is_ok_and(|it| it.contains(&(pid as usize))) {
            found.push(path);
        }
    }
    Ok(found)
}

/// The processes that have this file open. Looking takes no lock and keeps nobody else out.
fn users(path: &Path) -> io::Result<Vec<usize>> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .open(path)?;
    // Their number, and then each. The last fields are padded to a whole one.
    let mut found = vec![0_usize; 64];
    loop {
        // SAFETY: the handle is open, the status is plain data, and the system writes at most as much as there is room for.
        let status = unsafe {
            let mut about: IO_STATUS_BLOCK = std::mem::zeroed();
            NtQueryInformationFile(
                file.as_raw_handle(),
                &mut about,
                found.as_mut_ptr().cast(),
                size_of_val(&found[..]) as u32,
                FileProcessIdsUsingFileInformation,
            )
        };
        match status {
            STATUS_INFO_LENGTH_MISMATCH => found = vec![0; found.len() * 4],
            0.. => break,
            // SAFETY: it only looks the number up.
            _ => {
                return Err(io::Error::from_raw_os_error(
                    unsafe { RtlNtStatusToDosError(status) } as i32,
                ));
            }
        }
    }
    let count = found[0] as u32 as usize;
    Ok(found[1..].iter().take(count).copied().collect())
}
