//! Creates a process that inherits only the handles it is given. `std::process::Command` lets a child
//! inherit every handle that is inheritable at that moment, another launch's pipes among them.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
};

/// Turn a Win32 `BOOL` into a result. Call it before anything else can change the last error.
pub(crate) fn check(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// # Safety
/// The handle, when it isn't null, is new and nothing else owns it.
pub(crate) unsafe fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as this function's.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wide(text: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.as_ref().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in text"));
    }
    wide.push(0);
    Ok(wide)
}

/// Quoted the way the C runtime takes a command line apart again.
fn command_line(program: &Path, args: &[OsString]) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let mut line = OsString::from("\"");
    line.push(program);
    line.push("\"");
    let mut line: Vec<u16> = line.encode_wide().collect();
    for arg in args {
        line.extend([b' ' as u16, QUOTE]);
        let mut backslashes = 0;
        for unit in arg.encode_wide() {
            if unit == QUOTE {
                // Those before a quote count double, and one more keeps the quote itself.
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = if unit == BACKSLASH {
                backslashes + 1
            } else {
                0
            };
            line.push(unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
    if line.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in an argument",
        ));
    }
    line.push(0);
    Ok(line)
}

fn environment_block(env: &[(OsString, OsString)]) -> io::Result<Vec<u16>> {
    // Windows wants it sorted by name, ignoring case.
    let mut sorted: Vec<_> = env.iter().collect();
    sorted.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in sorted {
        let mut entry = name.clone();
        entry.push("=");
        entry.push(value);
        block.extend(wide(entry)?);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

pub struct Created {
    pub process: OwnedHandle,
    pub thread: OwnedHandle,
    pub pid: u32,
}

pub struct Creation<'a> {
    pub program: &'a Path,
    pub args: &'a [OsString],
    pub env: &'a [(OsString, OsString)],
    pub cwd: Option<&'a Path>,
    /// The only handles the process inherits. All different: Windows refuses one listed twice.
    /// They are marked inheritable, so give copies of this program's own streams.
    pub stdio: [OwnedHandle; 3],
    /// The job the process is in from the moment it exists, besides this program's own.
    pub job: Option<BorrowedHandle<'a>>,
    pub flags: PROCESS_CREATION_FLAGS,
}

impl Creation<'_> {
    pub fn create(&self) -> io::Result<Created> {
        let program = wide(self.program)?;
        let mut line = command_line(self.program, self.args)?;
        let env = environment_block(self.env)?;
        let cwd = self.cwd.map(wide).transpose()?;
        let stdio = self.stdio.each_ref().map(|it| it.as_raw_handle());
        let job = self.job.map(|it| it.as_raw_handle());
        // SAFETY: every pointer handed over (the attribute buffer, the handle values, the strings)
        // outlives `CreateProcessW` and the attribute list. The returned handles are new.
        unsafe {
            for handle in stdio {
                let inherit = HANDLE_FLAG_INHERIT;
                check(SetHandleInformation(handle, inherit, inherit))?;
            }
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
            let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
            let attributes = buffer.as_mut_ptr().cast();
            check(InitializeProcThreadAttributeList(
                attributes, 2, 0, &mut size,
            ))?;
            let set = |attribute: u32, value: *const c_void, size: usize| {
                let attribute = attribute as usize;
                let (previous, returned) = (null_mut(), null());
                check(UpdateProcThreadAttribute(
                    attributes, 0, attribute, value, size, previous, returned,
                ))
            };
            let mut created: PROCESS_INFORMATION = std::mem::zeroed();
            let result = (|| {
                let handles = PROC_THREAD_ATTRIBUTE_HANDLE_LIST;
                set(handles, stdio.as_ptr().cast(), size_of_val(&stdio))?;
                if let Some(job) = &job {
                    let jobs = PROC_THREAD_ATTRIBUTE_JOB_LIST;
                    set(jobs, (&raw const *job).cast(), size_of_val(job))?;
                }
                let mut startup: STARTUPINFOEXW = std::mem::zeroed();
                startup.StartupInfo.cb = size_of_val(&startup) as u32;
                startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                startup.StartupInfo.hStdInput = stdio[0];
                startup.StartupInfo.hStdOutput = stdio[1];
                startup.StartupInfo.hStdError = stdio[2];
                startup.lpAttributeList = attributes;
                check(CreateProcessW(
                    program.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    self.flags | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    env.as_ptr().cast(),
                    cwd.as_ref().map_or(null(), |cwd| cwd.as_ptr()),
                    (&raw const startup).cast(),
                    &mut created,
                ))
            })();
            DeleteProcThreadAttributeList(attributes);
            result?;
            Ok(Created {
                process: own(created.hProcess)?,
                thread: own(created.hThread)?,
                pid: created.dwProcessId,
            })
        }
    }
}

/// Reads as empty and swallows what is written.
pub fn null_stream() -> io::Result<OwnedHandle> {
    let null = OpenOptions::new().read(true).write(true).open("NUL")?;
    Ok(null.into())
}
