use crate::log::{Lines, Log, Spool};
use std::ffi::{OsStr, OsString, c_void};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Handle = *mut c_void;
type Bool = i32;

const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_LOCK_VIOLATION: i32 = 33;
const ERROR_BROKEN_PIPE: i32 = 109;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const ERROR_NO_DATA: i32 = 232;
const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
const ERROR_PIPE_CONNECTED: i32 = 535;
const ERROR_OPERATION_ABORTED: i32 = 995;
const ERROR_IO_INCOMPLETE: i32 = 996;
const ERROR_IO_PENDING: i32 = 997;

const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;

const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const OPEN_EXISTING: u32 = 3;

const PIPE_ACCESS_INBOUND: u32 = 0x0000_0001;
const PIPE_ACCESS_OUTBOUND: u32 = 0x0000_0002;
const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
const PIPE_WAIT: u32 = 0x0000_0000;
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;

const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;

const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS: u32 = 1;
const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
const JOB_OBJECT_LIMIT_BREAKAWAY_OK: u32 = 0x0000_0800;

const CTRL_BREAK_EVENT: u32 = 1;

const WAIT_OBJECT_0: u32 = 0x0000_0000;
const WAIT_TIMEOUT: u32 = 0x0000_0102;
const WAIT_FAILED: u32 = 0xFFFF_FFFF;

/// Fixed high byte offsets past any log data used for the two-byte `LockFileEx` handoff.
/// The launcher holds byte A until receiving `OK 2 ...` (or observing holder exit);
/// the holder holds byte B for its entire lifetime.
pub const LOCK_LAUNCHER_OFFSET: u64 = u64::MAX - 2;
pub const LOCK_HOLDER_OFFSET: u64 = u64::MAX - 1;

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    h_event: Handle,
}

#[repr(C)]
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: Bool,
}

#[repr(C)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[repr(C)]
struct JobObjectBasicAccountingInformation {
    total_user_time: i64,
    total_kernel_time: i64,
    this_period_total_user_time: i64,
    this_period_total_kernel_time: i64,
    total_page_fault_count: u32,
    total_processes: u32,
    active_processes: u32,
    total_terminated_processes: u32,
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: Handle,
    h_std_output: Handle,
    h_std_error: Handle,
}

#[repr(C)]
struct StartupInfoExW {
    startup_info: StartupInfoW,
    lp_attribute_list: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    h_process: Handle,
    h_thread: Handle,
    dw_process_id: u32,
    dw_thread_id: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CloseHandle(h_object: Handle) -> Bool;
    fn GetCurrentProcess() -> Handle;
    fn GetProcessTimes(
        h_process: Handle,
        lp_creation_time: *mut FileTime,
        lp_exit_time: *mut FileTime,
        lp_kernel_time: *mut FileTime,
        lp_user_time: *mut FileTime,
    ) -> Bool;
    fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut u32) -> Bool;
    fn TerminateProcess(h_process: Handle, u_exit_code: u32) -> Bool;
    fn ResumeThread(h_thread: Handle) -> u32;
    fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> Handle;
    fn SetInformationJobObject(
        h_job: Handle,
        job_object_information_class: u32,
        lp_job_object_information: *const c_void,
        cb_job_object_information_length: u32,
    ) -> Bool;
    fn QueryInformationJobObject(
        h_job: Handle,
        job_object_information_class: u32,
        lp_job_object_information: *mut c_void,
        cb_job_object_information_length: u32,
        lp_return_length: *mut u32,
    ) -> Bool;
    fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> Bool;
    fn TerminateJobObject(h_job: Handle, u_exit_code: u32) -> Bool;
    fn InitializeProcThreadAttributeList(
        lp_attribute_list: *mut c_void,
        dw_attribute_count: u32,
        dw_flags: u32,
        lp_size: *mut usize,
    ) -> Bool;
    fn UpdateProcThreadAttribute(
        lp_attribute_list: *mut c_void,
        dw_flags: u32,
        attribute: usize,
        lp_value: *mut c_void,
        cb_size: usize,
        lp_previous_value: *mut c_void,
        lp_return_size: *mut usize,
    ) -> Bool;
    fn DeleteProcThreadAttributeList(lp_attribute_list: *mut c_void);
    fn CreateProcessW(
        lp_application_name: *const u16,
        lp_command_line: *mut u16,
        lp_process_attributes: *const c_void,
        lp_thread_attributes: *const c_void,
        b_inherit_handles: Bool,
        dw_creation_flags: u32,
        lp_environment: *const c_void,
        lp_current_directory: *const u16,
        lp_startup_info: *const StartupInfoW,
        lp_process_information: *mut ProcessInformation,
    ) -> Bool;
    fn GenerateConsoleCtrlEvent(dw_ctrl_event: u32, dw_process_group_id: u32) -> Bool;
    fn CreateNamedPipeW(
        lp_name: *const u16,
        dw_open_mode: u32,
        dw_pipe_mode: u32,
        n_max_instances: u32,
        n_out_buffer_size: u32,
        n_in_buffer_size: u32,
        n_default_time_out: u32,
        lp_security_attributes: *const SecurityAttributes,
    ) -> Handle;
    fn ConnectNamedPipe(h_named_pipe: Handle, lp_overlapped: *mut Overlapped) -> Bool;
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: u32,
        dw_share_mode: u32,
        lp_security_attributes: *const SecurityAttributes,
        dw_creation_disposition: u32,
        dw_flags_and_attributes: u32,
        h_template_file: Handle,
    ) -> Handle;
    fn ReadFile(
        h_file: Handle,
        lp_buffer: *mut c_void,
        n_number_of_bytes_to_read: u32,
        lp_number_of_bytes_read: *mut u32,
        lp_overlapped: *mut Overlapped,
    ) -> Bool;
    fn WriteFile(
        h_file: Handle,
        lp_buffer: *const c_void,
        n_number_of_bytes_to_write: u32,
        lp_number_of_bytes_written: *mut u32,
        lp_overlapped: *mut Overlapped,
    ) -> Bool;
    fn PeekNamedPipe(
        h_named_pipe: Handle,
        lp_buffer: *mut c_void,
        n_buffer_size: u32,
        lp_bytes_read: *mut u32,
        lp_total_bytes_avail: *mut u32,
        lp_bytes_left_this_message: *mut u32,
    ) -> Bool;
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    fn CancelIoEx(h_file: Handle, lp_overlapped: *const Overlapped) -> Bool;
    fn GetOverlappedResult(
        h_file: Handle,
        lp_overlapped: *const Overlapped,
        lp_number_of_bytes_transferred: *mut u32,
        b_wait: Bool,
    ) -> Bool;
    fn CreateEventW(
        lp_event_attributes: *const c_void,
        b_manual_reset: Bool,
        b_initial_state: Bool,
        lp_name: *const u16,
    ) -> Handle;
    fn ResetEvent(h_event: Handle) -> Bool;
    fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: u32) -> u32;
    fn WaitForMultipleObjects(
        n_count: u32,
        lp_handles: *const Handle,
        b_wait_all: Bool,
        dw_milliseconds: u32,
    ) -> u32;
    fn LockFileEx(
        h_file: Handle,
        dw_flags: u32,
        dw_reserved: u32,
        n_number_of_bytes_to_lock_low: u32,
        n_number_of_bytes_to_lock_high: u32,
        lp_overlapped: *mut Overlapped,
    ) -> Bool;
    fn UnlockFileEx(
        h_file: Handle,
        dw_reserved: u32,
        n_number_of_bytes_to_unlock_low: u32,
        n_number_of_bytes_to_unlock_high: u32,
        lp_overlapped: *mut Overlapped,
    ) -> Bool;
}

fn last_err() -> io::Error {
    io::Error::last_os_error()
}

fn check_bool(ok: Bool) -> io::Result<()> {
    if ok == 0 { Err(last_err()) } else { Ok(()) }
}

fn to_wide_nul(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = s.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "argument contains NUL",
        ));
    }
    wide.push(0);
    Ok(wide)
}

struct WinHandle(Handle);

impl WinHandle {
    fn from_raw_checked(handle: Handle) -> io::Result<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(last_err())
        } else {
            Ok(Self(handle))
        }
    }

    fn as_raw(&self) -> Handle {
        self.0
    }
}

impl Drop for WinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn create_manual_event() -> io::Result<WinHandle> {
    WinHandle::from_raw_checked(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })
}

fn overlapped_at(offset: u64, event: Handle) -> Overlapped {
    Overlapped {
        internal: 0,
        internal_high: 0,
        offset: offset as u32,
        offset_high: (offset >> 32) as u32,
        h_event: event,
    }
}

fn try_lock_byte(handle: Handle, offset: u64) -> io::Result<bool> {
    let mut ov = overlapped_at(offset, ptr::null_mut());
    let ok = unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut ov,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let err = last_err();
    if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
        Ok(false)
    } else {
        Err(err)
    }
}

fn unlock_byte(handle: Handle, offset: u64) {
    let mut ov = overlapped_at(offset, ptr::null_mut());
    unsafe {
        UnlockFileEx(handle, 0, 1, 0, &mut ov);
    }
}

fn process_birth(handle: Handle) -> io::Result<String> {
    let mut creation = FileTime {
        dw_low_date_time: 0,
        dw_high_date_time: 0,
    };
    let mut exit = FileTime {
        dw_low_date_time: 0,
        dw_high_date_time: 0,
    };
    let mut kernel = FileTime {
        dw_low_date_time: 0,
        dw_high_date_time: 0,
    };
    let mut user = FileTime {
        dw_low_date_time: 0,
        dw_high_date_time: 0,
    };
    check_bool(unsafe {
        GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
    })?;
    let ft = (u64::from(creation.dw_high_date_time) << 32) | u64::from(creation.dw_low_date_time);
    Ok(format!("ft:{ft}"))
}

struct JobObject(WinHandle);

impl JobObject {
    fn new() -> io::Result<Self> {
        let handle =
            WinHandle::from_raw_checked(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })?;
        let mut info: JobObjectExtendedLimitInformation = unsafe { std::mem::zeroed() };
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        check_bool(unsafe {
            SetInformationJobObject(
                handle.as_raw(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&raw const info).cast(),
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        })?;
        Ok(Self(handle))
    }

    fn assign(&self, process: Handle) -> io::Result<()> {
        check_bool(unsafe { AssignProcessToJobObject(self.0.as_raw(), process) })
    }

    fn terminate(&self, exit_code: u32) -> io::Result<()> {
        check_bool(unsafe { TerminateJobObject(self.0.as_raw(), exit_code) })
    }

    fn active_processes(&self) -> io::Result<u32> {
        let mut info: JobObjectBasicAccountingInformation = unsafe { std::mem::zeroed() };
        check_bool(unsafe {
            QueryInformationJobObject(
                self.0.as_raw(),
                JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION_CLASS,
                (&raw mut info).cast(),
                size_of::<JobObjectBasicAccountingInformation>() as u32,
                ptr::null_mut(),
            )
        })?;
        Ok(info.active_processes)
    }

    fn finish(&self) -> io::Result<bool> {
        let _ = self.terminate(1);
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            if self.active_processes()? == 0 {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

struct AttrList {
    buf: Vec<usize>,
}

impl AttrList {
    fn with_handle_list(handles: &mut [Handle]) -> io::Result<Self> {
        let mut size = 0usize;
        unsafe {
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size);
        }
        let err = last_err();
        if size == 0 && err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
            return Err(err);
        }
        let words = size.div_ceil(size_of::<usize>());
        let mut buf = vec![0usize; words];
        check_bool(unsafe {
            InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), 1, 0, &mut size)
        })?;
        let mut list = Self { buf };
        check_bool(unsafe {
            UpdateProcThreadAttribute(
                list.as_mut_ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles.as_mut_ptr().cast(),
                size_of_val(handles),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })?;
        Ok(list)
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.buf.as_mut_ptr().cast()
    }
}

impl Drop for AttrList {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.buf.as_mut_ptr().cast());
        }
    }
}

fn push_quoted_arg(out: &mut Vec<u16>, arg: &[u16], is_program: bool) {
    let needs_quotes = arg.is_empty()
        || arg.iter().any(|&c| {
            c == u16::from(b' ') || c == u16::from(b'\t') || (!is_program && c == u16::from(b'"'))
        });
    if !needs_quotes {
        out.extend_from_slice(arg);
        return;
    }
    out.push(u16::from(b'"'));
    if is_program {
        out.extend_from_slice(arg);
    } else {
        let mut backslashes = 0usize;
        for &c in arg {
            if c == u16::from(b'\\') {
                backslashes += 1;
            } else if c == u16::from(b'"') {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push(u16::from(b'\\'));
                }
                backslashes = 0;
                out.push(u16::from(b'"'));
            } else {
                for _ in 0..backslashes {
                    out.push(u16::from(b'\\'));
                }
                backslashes = 0;
                out.push(c);
            }
        }
        for _ in 0..(backslashes * 2) {
            out.push(u16::from(b'\\'));
        }
    }
    out.push(u16::from(b'"'));
}

fn build_command_line(args: &[OsString]) -> io::Result<Vec<u16>> {
    let mut cmdline = Vec::new();
    for (idx, arg) in args.iter().enumerate() {
        let wide: Vec<u16> = arg.encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "command argument contains NUL",
            ));
        }
        if idx > 0 {
            cmdline.push(u16::from(b' '));
        }
        push_quoted_arg(&mut cmdline, &wide, idx == 0);
    }
    cmdline.push(0);
    Ok(cmdline)
}

const SDDL_REVISION_1: u32 = 1;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: u32,
        security_descriptor: *mut *mut c_void,
        security_descriptor_size: *mut u32,
    ) -> Bool;
}

/// Protected DACL granting Generic All only to the object owner and LocalSystem,
/// blocking other local users from connecting to or squatting our named pipes.
struct OwnerOnlySd(*mut c_void);

impl OwnerOnlySd {
    fn new() -> io::Result<Self> {
        let sddl = to_wide_nul(OsStr::new("D:P(A;;GA;;;OW)(A;;GA;;;SY)"))?;
        let mut sd: *mut c_void = ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(last_err());
        }
        Ok(Self(sd))
    }

    fn security_attributes(&self) -> SecurityAttributes {
        SecurityAttributes {
            n_length: size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: self.0,
            b_inherit_handle: 0,
        }
    }
}

impl Drop for OwnerOnlySd {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

fn create_stdio_pipe(inbound: bool) -> io::Result<(WinHandle, WinHandle)> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let open_mode = if inbound {
        PIPE_ACCESS_INBOUND
    } else {
        PIPE_ACCESS_OUTBOUND
    } | FILE_FLAG_OVERLAPPED
        | FILE_FLAG_FIRST_PIPE_INSTANCE;
    let client_access = if inbound { GENERIC_WRITE } else { GENERIC_READ };
    let sa_inherit = SecurityAttributes {
        n_length: size_of::<SecurityAttributes>() as u32,
        lp_security_descriptor: ptr::null_mut(),
        b_inherit_handle: 1,
    };
    let sd = OwnerOnlySd::new()?;
    let sa_pipe = sd.security_attributes();
    loop {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = OsString::from(format!(r"\\.\pipe\meridian-hold-stdio-{pid}-{id}"));
        let wide = to_wide_nul(&name)?;
        let server = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                &sa_pipe,
            )
        };
        if server == INVALID_HANDLE_VALUE {
            let err = last_err();
            if err.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
                continue;
            }
            return Err(err);
        }
        let server = WinHandle(server);
        let client = WinHandle::from_raw_checked(unsafe {
            CreateFileW(
                wide.as_ptr(),
                client_access,
                0,
                &sa_inherit,
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        })?;
        return Ok((server, client));
    }
}

struct AsyncPipeReader {
    handle: WinHandle,
    event: WinHandle,
    ov: Box<Overlapped>,
    buf: Box<[u8; 16384]>,
    pending: bool,
    eof: bool,
}

impl AsyncPipeReader {
    fn new(handle: WinHandle) -> io::Result<Self> {
        let event = create_manual_event()?;
        let ov = Box::new(overlapped_at(0, event.as_raw()));
        Ok(Self {
            handle,
            event,
            ov,
            buf: Box::new([0u8; 16384]),
            pending: false,
            eof: false,
        })
    }

    fn wait_handle(&self) -> Option<Handle> {
        self.pending.then_some(self.event.as_raw())
    }

    fn start_read(&mut self, max_bytes: usize) -> io::Result<Option<usize>> {
        if self.eof || self.pending {
            return Ok(None);
        }
        let to_read = max_bytes.min(self.buf.len()) as u32;
        unsafe {
            ResetEvent(self.event.as_raw());
        }
        *self.ov = overlapped_at(0, self.event.as_raw());
        let mut read = 0u32;
        let ok = unsafe {
            ReadFile(
                self.handle.as_raw(),
                self.buf.as_mut_ptr().cast(),
                to_read,
                &mut read,
                &mut *self.ov,
            )
        };
        if ok != 0 {
            if read == 0 {
                self.eof = true;
            }
            return Ok(Some(read as usize));
        }
        let err = last_err();
        match err.raw_os_error() {
            Some(ERROR_IO_PENDING) => {
                self.pending = true;
                Ok(None)
            }
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => {
                self.eof = true;
                Ok(Some(0))
            }
            _ => Err(err),
        }
    }

    fn try_complete(&mut self) -> io::Result<Option<usize>> {
        if !self.pending {
            return Ok(None);
        }
        let mut read = 0u32;
        let ok = unsafe { GetOverlappedResult(self.handle.as_raw(), &*self.ov, &mut read, 0) };
        if ok != 0 {
            self.pending = false;
            if read == 0 {
                self.eof = true;
            }
            return Ok(Some(read as usize));
        }
        let err = last_err();
        match err.raw_os_error() {
            Some(ERROR_IO_INCOMPLETE) => Ok(None),
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => {
                self.pending = false;
                self.eof = true;
                Ok(Some(0))
            }
            _ => {
                self.pending = false;
                Err(err)
            }
        }
    }

    fn cancel_and_harvest(&mut self) -> io::Result<usize> {
        if !self.pending {
            return Ok(0);
        }
        unsafe {
            CancelIoEx(self.handle.as_raw(), &*self.ov);
        }
        let mut read = 0u32;
        let ok = unsafe { GetOverlappedResult(self.handle.as_raw(), &*self.ov, &mut read, 1) };
        self.pending = false;
        if ok != 0 {
            return Ok(read as usize);
        }
        let err = last_err();
        match err.raw_os_error() {
            Some(ERROR_OPERATION_ABORTED | ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            _ => Err(err),
        }
    }

    fn drain_queued(&mut self, lines: &mut Lines, kind: &str, log: &mut Log) -> io::Result<()> {
        let harvested = self.cancel_and_harvest()?;
        if harvested > 0 {
            lines.push_bytes(&self.buf[..harvested], kind, log)?;
        }
        // Only drain bytes already buffered in the pipe; do not wait for descendants.
        let mut avail = 0u32;
        let ok = unsafe {
            PeekNamedPipe(
                self.handle.as_raw(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut avail,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = last_err();
            if matches!(
                err.raw_os_error(),
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
            ) {
                return Ok(());
            }
            return Err(err);
        }
        while avail > 0 {
            let to_read = (avail as usize).min(self.buf.len()) as u32;
            unsafe {
                ResetEvent(self.event.as_raw());
            }
            *self.ov = overlapped_at(0, self.event.as_raw());
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    self.handle.as_raw(),
                    self.buf.as_mut_ptr().cast(),
                    to_read,
                    &mut read,
                    &mut *self.ov,
                )
            };
            let count = if ok != 0 {
                read as usize
            } else {
                let err = last_err();
                match err.raw_os_error() {
                    Some(ERROR_IO_PENDING) => {
                        let ok2 = unsafe {
                            GetOverlappedResult(self.handle.as_raw(), &*self.ov, &mut read, 1)
                        };
                        if ok2 != 0 {
                            read as usize
                        } else {
                            break;
                        }
                    }
                    Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => break,
                    _ => return Err(err),
                }
            };
            if count == 0 {
                break;
            }
            lines.push_bytes(&self.buf[..count], kind, log)?;
            avail = avail.saturating_sub(count as u32);
        }
        Ok(())
    }
}

impl Drop for AsyncPipeReader {
    fn drop(&mut self) {
        if self.pending {
            unsafe {
                CancelIoEx(self.handle.as_raw(), &*self.ov);
                let mut dummy = 0u32;
                GetOverlappedResult(self.handle.as_raw(), &*self.ov, &mut dummy, 1);
            }
            self.pending = false;
        }
    }
}

struct AsyncStdin {
    handle: Option<WinHandle>,
    event: WinHandle,
    ov: Box<Overlapped>,
    buf: Box<[u8; 16384]>,
    pending: bool,
    spool: Spool,
}

impl AsyncStdin {
    fn new(handle: WinHandle) -> io::Result<Self> {
        let event = create_manual_event()?;
        let ov = Box::new(overlapped_at(0, event.as_raw()));
        Ok(Self {
            handle: Some(handle),
            event,
            ov,
            buf: Box::new([0u8; 16384]),
            pending: false,
            spool: Spool::default(),
        })
    }

    fn wait_handle(&self) -> Option<Handle> {
        self.pending.then_some(self.event.as_raw())
    }

    fn has_more_sync_work(&self) -> bool {
        !self.pending && self.handle.is_some() && self.spool.has_pending()
    }

    fn open(&self) -> bool {
        self.handle.is_some() && !self.spool.is_closing()
    }

    fn enqueue(&mut self, log: &mut Log, data: &[u8]) -> io::Result<()> {
        self.spool.enqueue(log, data)
    }

    fn close(&mut self) {
        self.spool.mark_closing();
        if !self.pending && self.spool.should_close_pipe() {
            self.handle.take();
        }
    }

    fn pump(&mut self, log: &Log) -> io::Result<()> {
        for _ in 0..16 {
            if self.pending {
                return Ok(());
            }
            let Some(h) = self.handle.as_ref().map(WinHandle::as_raw) else {
                return Ok(());
            };
            let Some(n) = self.spool.next_chunk(log, &mut *self.buf)? else {
                if self.spool.should_close_pipe() {
                    self.handle.take();
                }
                return Ok(());
            };
            unsafe {
                ResetEvent(self.event.as_raw());
            }
            *self.ov = overlapped_at(0, self.event.as_raw());
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    h,
                    self.buf.as_ptr().cast(),
                    n as u32,
                    &mut written,
                    &mut *self.ov,
                )
            };
            if ok != 0 {
                self.spool.consume(written as usize);
                if self.spool.should_close_pipe() {
                    self.handle.take();
                }
                continue;
            }
            let err = last_err();
            match err.raw_os_error() {
                Some(ERROR_IO_PENDING) => {
                    self.pending = true;
                    return Ok(());
                }
                Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED) => {
                    self.handle.take();
                    self.spool.clear();
                    return Ok(());
                }
                _ => return Err(err),
            }
        }
        Ok(())
    }

    fn try_complete(&mut self) -> io::Result<()> {
        if !self.pending {
            return Ok(());
        }
        let Some(h) = self.handle.as_ref().map(WinHandle::as_raw) else {
            self.pending = false;
            return Ok(());
        };
        let mut written = 0u32;
        let ok = unsafe { GetOverlappedResult(h, &*self.ov, &mut written, 0) };
        if ok != 0 {
            self.pending = false;
            self.spool.consume(written as usize);
            if self.spool.should_close_pipe() {
                self.handle.take();
            }
            return Ok(());
        }
        let err = last_err();
        match err.raw_os_error() {
            Some(ERROR_IO_INCOMPLETE) => Ok(()),
            Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED) => {
                self.pending = false;
                self.handle.take();
                self.spool.clear();
                Ok(())
            }
            _ => {
                self.pending = false;
                Err(err)
            }
        }
    }
}

impl Drop for AsyncStdin {
    fn drop(&mut self) {
        if self.pending
            && let Some(h) = &self.handle
        {
            unsafe {
                CancelIoEx(h.as_raw(), &*self.ov);
                let mut dummy = 0u32;
                GetOverlappedResult(h.as_raw(), &*self.ov, &mut dummy, 1);
            }
            self.pending = false;
        }
    }
}

fn write_nonblocking(handle: Handle, event: Handle, data: &[u8]) -> bool {
    unsafe {
        ResetEvent(event);
    }
    let mut ov = overlapped_at(0, event);
    let mut written = 0u32;
    let ok = unsafe {
        WriteFile(
            handle,
            data.as_ptr().cast(),
            data.len() as u32,
            &mut written,
            &mut ov,
        )
    };
    if ok != 0 {
        return written as usize == data.len();
    }
    let err = last_err();
    if err.raw_os_error() != Some(ERROR_IO_PENDING) {
        return false;
    }
    let waited = unsafe { WaitForSingleObject(event, 50) };
    if waited == WAIT_OBJECT_0 {
        let ok2 = unsafe { GetOverlappedResult(handle, &ov, &mut written, 0) };
        return ok2 != 0 && written as usize == data.len();
    }
    unsafe {
        CancelIoEx(handle, &ov);
        let mut dummy = 0u32;
        GetOverlappedResult(handle, &ov, &mut dummy, 1);
    }
    false
}

struct PipeServer {
    wide_name: Vec<u16>,
    handle: WinHandle,
    event: WinHandle,
    ov: Box<Overlapped>,
    pending: bool,
    ready: bool,
}

impl PipeServer {
    fn create_instance(wide_name: &[u16], first: bool) -> io::Result<WinHandle> {
        let sd = OwnerOnlySd::new()?;
        let sa = sd.security_attributes();
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        WinHandle::from_raw_checked(unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                65536,
                65536,
                0,
                &sa,
            )
        })
    }

    fn bind(name: &OsStr) -> io::Result<Self> {
        let wide_name = to_wide_nul(name)?;
        let handle = Self::create_instance(&wide_name, true)?;
        let event = create_manual_event()?;
        let ov = Box::new(overlapped_at(0, event.as_raw()));
        let mut server = Self {
            wide_name,
            handle,
            event,
            ov,
            pending: false,
            ready: false,
        };
        server.arm()?;
        Ok(server)
    }

    fn arm(&mut self) -> io::Result<()> {
        unsafe {
            ResetEvent(self.event.as_raw());
        }
        *self.ov = overlapped_at(0, self.event.as_raw());
        let ok = unsafe { ConnectNamedPipe(self.handle.as_raw(), &mut *self.ov) };
        if ok != 0 {
            self.pending = false;
            self.ready = true;
            return Ok(());
        }
        let err = last_err();
        match err.raw_os_error() {
            Some(ERROR_IO_PENDING) => {
                self.pending = true;
                self.ready = false;
                Ok(())
            }
            Some(ERROR_PIPE_CONNECTED) => {
                self.pending = false;
                self.ready = true;
                Ok(())
            }
            _ => Err(err),
        }
    }

    fn wait_handle(&self) -> Option<Handle> {
        self.pending.then_some(self.event.as_raw())
    }

    fn take_connected(&mut self) -> io::Result<Option<WinHandle>> {
        if !self.ready {
            if !self.pending {
                return Ok(None);
            }
            let mut dummy = 0u32;
            let ok = unsafe { GetOverlappedResult(self.handle.as_raw(), &*self.ov, &mut dummy, 0) };
            if ok != 0 {
                self.pending = false;
                self.ready = true;
            } else {
                let err = last_err();
                match err.raw_os_error() {
                    Some(ERROR_IO_INCOMPLETE) => return Ok(None),
                    Some(ERROR_NO_DATA | ERROR_BROKEN_PIPE) => {
                        self.pending = false;
                        self.ready = false;
                        self.handle = Self::create_instance(&self.wide_name, false)?;
                        self.arm()?;
                        return Ok(None);
                    }
                    _ => {
                        self.pending = false;
                        return Err(err);
                    }
                }
            }
        }
        self.ready = false;
        let next = Self::create_instance(&self.wide_name, false)?;
        let client = std::mem::replace(&mut self.handle, next);
        self.arm()?;
        Ok(Some(client))
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        if self.pending {
            unsafe {
                CancelIoEx(self.handle.as_raw(), &*self.ov);
                let mut dummy = 0u32;
                GetOverlappedResult(self.handle.as_raw(), &*self.ov, &mut dummy, 1);
            }
            self.pending = false;
        }
    }
}

enum Received {
    Eof,
    Frame(Vec<u8>),
}

struct Writer {
    reader: AsyncPipeReader,
    reply_event: WinHandle,
    requested_stop: bool,
    header: [u8; 4],
    body: Vec<u8>,
    pos: usize,
}

impl Writer {
    fn new(handle: WinHandle) -> io::Result<Self> {
        Ok(Self {
            reader: AsyncPipeReader::new(handle)?,
            reply_event: create_manual_event()?,
            requested_stop: false,
            header: [0; 4],
            body: Vec::new(),
            pos: 0,
        })
    }

    fn wait_handle(&self) -> Option<Handle> {
        self.reader.wait_handle()
    }

    fn refuse(&mut self, msg: &[u8]) -> bool {
        write_nonblocking(self.reader.handle.as_raw(), self.reply_event.as_raw(), msg)
    }

    fn consume_bytes(&mut self, n: usize) -> Option<Received> {
        if n == 0 {
            return Some(Received::Eof);
        }
        if self.body.is_empty() {
            let take = n.min(4 - self.pos);
            self.header[self.pos..self.pos + take].copy_from_slice(&self.reader.buf[..take]);
            self.pos += take;
            if self.pos == 4 {
                let len = u32::from_be_bytes(self.header) as usize;
                if !(1..=(16 << 20)).contains(&len) {
                    let _ = self.refuse(b"ERR length\n");
                    return Some(Received::Eof);
                }
                self.body.resize(len, 0);
                self.pos = 0;
            }
        } else {
            let take = n.min(self.body.len() - self.pos);
            self.body[self.pos..self.pos + take].copy_from_slice(&self.reader.buf[..take]);
            self.pos += take;
            if self.pos == self.body.len() {
                self.pos = 0;
                return Some(Received::Frame(std::mem::take(&mut self.body)));
            }
        }
        None
    }

    fn pump_read(&mut self) -> io::Result<Option<Received>> {
        if let Some(n) = self.reader.try_complete()?
            && let Some(ev) = self.consume_bytes(n)
        {
            return Ok(Some(ev));
        }
        while !self.reader.pending && !self.reader.eof {
            let need = if self.body.is_empty() {
                4 - self.pos
            } else {
                self.body.len() - self.pos
            };
            match self.reader.start_read(need)? {
                None => return Ok(None),
                Some(n) => {
                    if let Some(ev) = self.consume_bytes(n) {
                        return Ok(Some(ev));
                    }
                }
            }
        }
        if self.reader.eof {
            Ok(Some(Received::Eof))
        } else {
            Ok(None)
        }
    }
}

struct ChildProcess {
    job: JobObject,
    process: WinHandle,
    pid: u32,
    stdin: AsyncStdin,
    stdout: AsyncPipeReader,
    stderr: AsyncPipeReader,
}

impl ChildProcess {
    fn exited(&self) -> io::Result<Option<u32>> {
        let rc = unsafe { WaitForSingleObject(self.process.as_raw(), 0) };
        if rc == WAIT_OBJECT_0 {
            let mut code = 0u32;
            check_bool(unsafe { GetExitCodeProcess(self.process.as_raw(), &mut code) })?;
            Ok(Some(code))
        } else if rc == WAIT_TIMEOUT {
            Ok(None)
        } else {
            Err(last_err())
        }
    }

    fn signal(&self, sig: u8) -> io::Result<bool> {
        if self.exited()?.is_some() {
            return Ok(false);
        }
        match sig {
            9 => {
                self.job.terminate(1)?;
                Ok(true)
            }
            2 | 15 => {
                // Best-effort graceful stop when a console group exists; `T` escalates
                // to TerminateJobObject after the grace period.
                unsafe {
                    GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, self.pid);
                }
                Ok(true)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsupported Windows signal {sig}"),
            )),
        }
    }
}

fn close_stdin(stdin: &mut AsyncStdin, log: &mut Log) -> io::Result<()> {
    if stdin.open() {
        log.event("close", b"")?;
        stdin.close();
    }
    Ok(())
}

fn spawn_suspended(cmd: &[OsString], log: &mut Log) -> io::Result<(ChildProcess, String)> {
    let job = JobObject::new()?;
    let (stdin_server, stdin_child) = create_stdio_pipe(false)?;
    let (stdout_server, stdout_child) = create_stdio_pipe(true)?;
    let (stderr_server, stderr_child) = create_stdio_pipe(true)?;

    let mut inherit_handles = [
        stdin_child.as_raw(),
        stdout_child.as_raw(),
        stderr_child.as_raw(),
    ];
    let mut attr_list = AttrList::with_handle_list(&mut inherit_handles)?;
    let mut si: StartupInfoExW = unsafe { std::mem::zeroed() };
    si.startup_info.cb = size_of::<StartupInfoExW>() as u32;
    si.startup_info.dw_flags = STARTF_USESTDHANDLES;
    si.startup_info.h_std_input = stdin_child.as_raw();
    si.startup_info.h_std_output = stdout_child.as_raw();
    si.startup_info.h_std_error = stderr_child.as_raw();
    si.lp_attribute_list = attr_list.as_mut_ptr();

    let mut cmdline = build_command_line(cmd)?;
    let mut pi: ProcessInformation = unsafe { std::mem::zeroed() };
    check_bool(unsafe {
        CreateProcessW(
            ptr::null(),
            cmdline.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            CREATE_SUSPENDED
                | EXTENDED_STARTUPINFO_PRESENT
                | CREATE_NO_WINDOW
                | CREATE_NEW_PROCESS_GROUP,
            ptr::null(),
            ptr::null(),
            &si.startup_info,
            &mut pi,
        )
    })?;
    drop(attr_list);
    drop(stdin_child);
    drop(stdout_child);
    drop(stderr_child);

    let process = WinHandle(pi.h_process);
    let thread = WinHandle(pi.h_thread);
    let pid = pi.dw_process_id;

    let setup = (|| -> io::Result<String> {
        job.assign(process.as_raw())?;
        let holder_pid = std::process::id();
        let holder_birth = process_birth(unsafe { GetCurrentProcess() })?;
        let harness_birth = process_birth(process.as_raw())?;
        let facts = format!("{holder_pid} {holder_birth} {pid} {harness_birth} {pid}");
        log.event("start", facts.as_bytes())?;
        if unsafe { ResumeThread(thread.as_raw()) } == u32::MAX {
            return Err(last_err());
        }
        Ok(facts)
    })();

    let facts = match setup {
        Ok(facts) => facts,
        Err(err) => {
            unsafe {
                TerminateProcess(process.as_raw(), 1);
            }
            return Err(err);
        }
    };
    drop(thread);

    let child = ChildProcess {
        job,
        process,
        pid,
        stdin: AsyncStdin::new(stdin_server)?,
        stdout: AsyncPipeReader::new(stdout_server)?,
        stderr: AsyncPipeReader::new(stderr_server)?,
    };
    Ok((child, facts))
}

fn pump_output(
    reader: &mut AsyncPipeReader,
    lines: &mut Lines,
    kind: &str,
    log: &mut Log,
) -> io::Result<()> {
    if let Some(n) = reader.try_complete()?
        && n > 0
    {
        lines.push_bytes(&reader.buf[..n], kind, log)?;
    }
    for _ in 0..16 {
        if reader.pending || reader.eof {
            break;
        }
        match reader.start_read(usize::MAX)? {
            None => break,
            Some(0) => break,
            Some(n) => lines.push_bytes(&reader.buf[..n], kind, log)?,
        }
    }
    lines.eof = reader.eof;
    Ok(())
}

fn serve(
    server: &mut PipeServer,
    child: &mut ChildProcess,
    facts: &str,
    log: &mut Log,
) -> io::Result<()> {
    let (mut out_lines, mut err_lines) = (Lines::default(), Lines::default());
    let mut writer: Option<Writer> = None;
    let reply_event = create_manual_event()?;
    let mut kill_at: Option<Instant> = None;
    let mut cache_deadline_ms: Option<u64> = None;

    loop {
        if let Some(code) = child.exited()? {
            child.stdout.drain_queued(&mut out_lines, "out", log)?;
            child.stderr.drain_queued(&mut err_lines, "err", log)?;
            let outcome = match child.job.finish() {
                Ok(true) => "clean",
                Ok(false) => "left",
                Err(e) => {
                    eprintln!("job cleanup: {e}");
                    "left"
                }
            };
            log.event("exit", format!("code {code} group {outcome}").as_bytes())?;
            return Ok(());
        }

        if kill_at.is_some_and(|deadline| Instant::now() >= deadline) {
            if let Err(e) = child.signal(9) {
                eprintln!("stop escalation: {e}");
                if writer
                    .as_mut()
                    .is_some_and(|w| w.requested_stop && !w.refuse(b"ERR signal\n"))
                {
                    writer = None;
                }
            }
            kill_at = None;
        }

        if cache_deadline_ms.is_some_and(|deadline| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                >= u128::from(deadline)
        }) {
            cache_deadline_ms = None;
            close_stdin(&mut child.stdin, log)?;
        }

        // Accept any waiting client connection(s).
        while let Some(client) = server.take_connected()? {
            if writer.is_some() {
                let _ = write_nonblocking(client.as_raw(), reply_event.as_raw(), b"BUSY\n");
                drop(client);
            } else {
                let msg = format!("OK 2 {} {} {facts}\n", log.seq, log.end);
                if write_nonblocking(client.as_raw(), reply_event.as_raw(), msg.as_bytes()) {
                    writer = Some(Writer::new(client)?);
                }
            }
        }

        // Drain stdout/stderr and arm overlapped reads.
        pump_output(&mut child.stdout, &mut out_lines, "out", log)?;
        pump_output(&mut child.stderr, &mut err_lines, "err", log)?;

        // Process at most 16 synchronous frames per turn so exit/timers stay responsive.
        // Each frame is logged before the next frame is read (handoff fence).
        for _ in 0..16 {
            let Some(w) = writer.as_mut() else {
                break;
            };
            match w.pump_read() {
                Ok(None) => break,
                Ok(Some(Received::Eof)) | Err(_) => {
                    writer = None;
                    break;
                }
                Ok(Some(Received::Frame(frame))) => {
                    let data = &frame[1..];
                    let failure = match frame[0] {
                        b'I' if !data.contains(&b'\n') && child.stdin.open() => {
                            child.stdin.enqueue(log, data)?;
                            None
                        }
                        b'C' if data.is_empty() => {
                            cache_deadline_ms = None;
                            close_stdin(&mut child.stdin, log)?;
                            None
                        }
                        b'D' if let Ok(bytes) = data.try_into() => {
                            let deadline = u64::from_be_bytes(bytes);
                            cache_deadline_ms =
                                Some(cache_deadline_ms.map_or(deadline, |old| old.min(deadline)));
                            None
                        }
                        b'S' if data.len() == 1 && data[0] > 0 => {
                            log.event("signal", data[0].to_string().as_bytes())?;
                            child
                                .signal(data[0])
                                .err()
                                .map(|_| b"ERR signal\n".as_slice())
                        }
                        b'T' if let Ok(bytes) = data.try_into() => {
                            let grace = Duration::from_millis(u32::from_be_bytes(bytes).into());
                            log.event("stop", b"")?;
                            match child.signal(15) {
                                Ok(true) => {
                                    kill_at.get_or_insert_with(|| Instant::now() + grace);
                                    w.requested_stop = true;
                                    None
                                }
                                Ok(false) => None,
                                Err(_) => Some(b"ERR signal\n".as_slice()),
                            }
                        }
                        _ => Some(b"ERR request\n".as_slice()),
                    };
                    if failure.is_some_and(|msg| !w.refuse(msg)) {
                        writer = None;
                        break;
                    }
                }
            }
        }

        // Complete or start stdin writes from the log spool.
        child.stdin.try_complete()?;
        child.stdin.pump(log)?;

        // If any synchronous work remains (e.g. a queued client or more frames), loop immediately.
        if server.ready
            || writer.as_ref().is_some_and(|w| !w.reader.pending)
            || (!child.stdout.pending && !child.stdout.eof)
            || (!child.stderr.pending && !child.stderr.eof)
            || child.stdin.has_more_sync_work()
        {
            continue;
        }

        let mut handles = [ptr::null_mut(); 6];
        let mut count = 0usize;
        handles[count] = child.process.as_raw();
        count += 1;
        if let Some(h) = server.wait_handle() {
            handles[count] = h;
            count += 1;
        }
        if let Some(w) = &writer
            && let Some(h) = w.wait_handle()
        {
            handles[count] = h;
            count += 1;
        }
        if let Some(h) = child.stdout.wait_handle() {
            handles[count] = h;
            count += 1;
        }
        if let Some(h) = child.stderr.wait_handle() {
            handles[count] = h;
            count += 1;
        }
        if let Some(h) = child.stdin.wait_handle() {
            handles[count] = h;
            count += 1;
        }

        let mut timeout_ms = 100u32;
        if let Some(deadline) = kill_at {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(100) as u32;
            timeout_ms = timeout_ms.min(rem);
        }
        if let Some(deadline) = cache_deadline_ms {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let rem = u128::from(deadline).saturating_sub(now_ms).min(100) as u32;
            timeout_ms = timeout_ms.min(rem);
        }

        let rc = unsafe { WaitForMultipleObjects(count as u32, handles.as_ptr(), 0, timeout_ms) };
        if rc == WAIT_FAILED {
            return Err(last_err());
        }
    }
}

pub fn run() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let usage = || io::Error::other("usage: meridian-hold LOG_PATH PIPE_NAME -- COMMAND [ARG...]");
    let log_path = PathBuf::from(args.next().ok_or_else(usage)?);
    let pipe_name = args.next().ok_or_else(usage)?;
    if args.next().as_deref() != Some(OsStr::new("--")) {
        return Err(usage());
    }
    let cmd: Vec<_> = args.collect();
    if cmd.is_empty() {
        return Err(usage());
    }

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&log_path)?;
    let log_handle = file.as_raw_handle();

    if !try_lock_byte(log_handle, LOCK_HOLDER_OFFSET)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "holder lock already held",
        ));
    }
    if try_lock_byte(log_handle, LOCK_LAUNCHER_OFFSET)? {
        unlock_byte(log_handle, LOCK_LAUNCHER_OFFSET);
        unlock_byte(log_handle, LOCK_HOLDER_OFFSET);
        return Err(io::Error::other(
            "launcher lock missing: launcher died before handoff",
        ));
    }

    let mut server = PipeServer::bind(&pipe_name)?;
    let mut log = Log::new(file)?;
    let (mut child, facts) = spawn_suspended(&cmd, &mut log)?;
    let res = serve(&mut server, &mut child, &facts, &mut log);
    if res.is_ok() {
        log.sync()?;
    }
    drop(log);
    drop(server);
    res
}
