//! Whether a process runs.

#[cfg(unix)]
pub fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// A stopped daemon still has its executable mapped until Windows finishes ending it.
#[cfg(windows)]
#[allow(dead_code, reason = "only Home waits for a real daemon at teardown")]
pub async fn watch_daemon(
    root: &std::path::Path,
) -> std::io::Result<Option<std::os::windows::io::OwnedHandle>> {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::OpenProcess;

    let home = meridian::transport::Home::find(root)?;
    let daemon = match home.connect().await {
        Ok(daemon) => daemon,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut pid = 0;
    // SAFETY: the pipe is open, and pid outlives the call.
    if unsafe { GetNamedPipeServerProcessId(daemon.stream().as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this opens a new handle, not inherited by any child.
    let process = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(None);
        }
        return Err(error);
    }
    // SAFETY: the new handle is owned by this process.
    Ok(Some(unsafe { OwnedHandle::from_raw_handle(process) }))
}

#[cfg(windows)]
#[allow(dead_code, reason = "only Home waits for a real daemon at teardown")]
pub fn wait_for_daemon(
    process: std::os::windows::io::OwnedHandle,
    limit: std::time::Duration,
) -> std::io::Result<()> {
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    // SAFETY: the process handle is open.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), limit.as_millis() as u32) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the daemon still runs",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(windows)]
pub fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    // SAFETY: a handle that was opened is used and closed here only.
    unsafe {
        let process = OpenProcess(SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let running = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        running
    }
}
