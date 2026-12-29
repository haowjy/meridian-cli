use std::ffi::CStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// `PROC_PIDFDVNODEPATHINFO` with what it fills, from `<sys/proc_info.h>`; the libc crate doesn't have them.
const PATH_OF_FILE: i32 = 2;

#[repr(C)]
struct OpenFile {
    flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard_flags: u32,
    file: libc::vnode_info_path,
}

/// The files directly in this directory that a process of this user has open.
pub fn open_in(pid: u32, directory: &Path) -> io::Result<Vec<PathBuf>> {
    let directory = directory.canonicalize()?;
    let pid = pid as i32;
    let ask = |flavor, buffer, size| {
        // SAFETY: the kernel writes at most the size that it is given, and only plain data. Null asks for the size.
        match unsafe { libc::proc_pidinfo(pid, flavor, 0, buffer, size) } {
            size if size <= 0 => Err(io::Error::last_os_error()),
            size => Ok(size as usize / size_of::<libc::proc_fdinfo>()),
        }
    };
    let list = libc::PROC_PIDLISTFDS;
    // SAFETY: zeros are such an entry.
    let empty: libc::proc_fdinfo = unsafe { std::mem::zeroed() };
    // Room for some that are opened meanwhile.
    let mut open = vec![empty; ask(list, std::ptr::null_mut(), 0)? + 32];
    let size = size_of_val(open.as_slice()) as i32;
    let count = ask(list, open.as_mut_ptr().cast(), size)?;
    let files = open[..count.min(open.len())].iter();
    let files = files.filter(|it| it.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32);
    let paths = files.filter_map(|it| path_of(pid, it.proc_fd));
    Ok(paths.filter(|it| it.parent() == Some(&directory)).collect())
}

/// `None` for one that is closed by now.
fn path_of(pid: i32, file: i32) -> Option<PathBuf> {
    // SAFETY: zeros are such a file, the kernel writes at most the size it is given, and it ends the path with a NUL.
    unsafe {
        let mut about: OpenFile = std::mem::zeroed();
        let size = size_of_val(&about) as i32;
        let pointer = (&raw mut about).cast();
        if libc::proc_pidfdinfo(pid, file, PATH_OF_FILE, pointer, size) != size {
            return None;
        }
        let path = CStr::from_ptr(about.file.vip_path.as_ptr().cast());
        Some(std::ffi::OsStr::from_bytes(path.to_bytes()).into())
    }
}
