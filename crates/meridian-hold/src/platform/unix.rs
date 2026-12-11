use crate::{log::Log, serve};
use std::ffi::{CString, OsString, c_char, c_int, c_void};
use std::fs::{self, File};
use std::io::{self, PipeReader, PipeWriter, Write, pipe};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{DirBuilderExt, FileTypeExt, MetadataExt},
    net::UnixListener,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn setsid() -> c_int;
    fn fork() -> c_int;
    fn setpgid(pid: c_int, pgid: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn dup2(from: c_int, to: c_int) -> c_int;
    fn execvp(file: *const c_char, argv: *const *const c_char) -> c_int;
    fn read(fd: c_int, data: *mut c_void, len: usize) -> isize;
    fn _exit(status: c_int) -> !;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn signal(sig: c_int, handler: usize) -> usize;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn waitid(kind: c_int, id: u32, info: *mut c_void, options: c_int) -> c_int;
    fn poll(fds: *mut PollFd, n: PollCount, timeout: c_int) -> c_int;
    #[cfg(target_os = "linux")]
    fn prctl(option: c_int, ...) -> c_int;
    #[cfg(target_os = "macos")]
    fn proc_listpids(kind: u32, group: u32, out: *mut c_void, size: c_int) -> c_int;
    #[cfg(target_os = "macos")]
    fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, out: *mut c_void, size: c_int) -> c_int;
}
#[cfg(target_os = "macos")]
type PollCount = u32;
#[cfg(target_os = "linux")]
type PollCount = usize;

fn checked(rc: i32) -> io::Result<i32> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

pub fn nonblocking(fd: RawFd) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let flag = 4;
    #[cfg(target_os = "linux")]
    let flag = 0o4000;
    unsafe {
        checked(fcntl(fd, 4, checked(fcntl(fd, 3))? | flag))?;
    }
    Ok(())
}
#[repr(C)]
pub struct PollFd {
    fd: RawFd,
    events: i16,
    revents: i16,
}
impl PollFd {
    pub fn read(fd: RawFd) -> Self {
        Self {
            fd,
            events: 1,
            revents: 0,
        }
    }
    pub fn write(fd: RawFd) -> Self {
        Self {
            fd,
            events: 4,
            revents: 0,
        }
    }
    pub fn ready(&self) -> bool {
        self.revents != 0
    }
}
pub fn wait(fds: &mut [PollFd]) -> io::Result<()> {
    match checked(unsafe { poll(fds.as_mut_ptr(), fds.len() as PollCount, 100) }) {
        Err(e) if e.kind() != io::ErrorKind::Interrupted => Err(e),
        _ => Ok(()),
    }
}

#[cfg(target_os = "linux")]
fn birth(pid: i32) -> io::Result<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let ticks = stat
        .rsplit_once(')')
        .and_then(|(_, s)| s.split_whitespace().nth(19))
        .ok_or_else(|| io::Error::other("missing proc starttime"))?;
    Ok(format!(
        "{}:{ticks}",
        fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim()
    ))
}
#[cfg(target_os = "macos")]
fn birth(pid: i32) -> io::Result<String> {
    #[repr(C)]
    struct BsdInfo {
        fields: [u32; 12],
        names: [u8; 48],
        group: [u32; 6],
        sec: u64,
        usec: u64,
    }
    let mut info = std::mem::MaybeUninit::<BsdInfo>::uninit();
    let size = size_of::<BsdInfo>() as i32;
    if unsafe { proc_pidinfo(pid, 3, 0, info.as_mut_ptr().cast(), size) } != size {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(format!("{}:{:06}", info.sec, info.usec))
}

pub struct Group {
    pub pid: i32,
}
pub struct Harness {
    pub group: Group,
    pub input: PipeWriter,
    pub out: PipeReader,
    pub err: PipeReader,
}
// waitid(WNOWAIT) keeps the group leader's PID reserved until the last group signal.
impl Group {
    pub fn exited(&self) -> io::Result<Option<String>> {
        #[cfg(target_os = "linux")]
        const WNOWAIT: i32 = 0x1000000;
        #[cfg(target_os = "macos")]
        const WNOWAIT: i32 = 0x20;
        const WEXITED: i32 = 4;
        const WNOHANG: i32 = 1;
        #[repr(C, align(16))]
        struct SigInfo {
            signo: i32,
            errno: i32,
            code: i32,
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            union_alignment: i32,
            pid: i32,
            uid: u32,
            status: i32,
            rest: [u8; 128],
        }
        let mut info: SigInfo = unsafe { std::mem::zeroed() };
        checked(unsafe {
            waitid(
                1,
                self.pid as u32,
                (&raw mut info).cast(),
                WNOWAIT | WEXITED | WNOHANG,
            )
        })?;
        Ok((info.signo != 0).then(|| {
            format!(
                "{} {}",
                if info.code == 1 { "code" } else { "signal" },
                info.status
            )
        }))
    }
    pub fn signal(&self, sig: u8) -> io::Result<bool> {
        match checked(unsafe { kill(-self.pid, i32::from(sig)) }) {
            #[cfg(target_os = "macos")]
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                // Darwin killpg reports EPERM even for the sole zombie leader.
                // Don't suppress a genuine denial for another group member.
                let mut members = [0i32; 2];
                let n = unsafe {
                    proc_listpids(
                        2,
                        self.pid as u32,
                        members.as_mut_ptr().cast(),
                        size_of_val(&members) as i32,
                    )
                };
                if n == size_of::<i32>() as i32
                    && members[0] == self.pid
                    && self.exited()?.is_some()
                {
                    Ok(false)
                } else {
                    Err(e)
                }
            }
            Err(e) if e.raw_os_error() == Some(3) => Ok(false),
            result => result.map(|_| true),
        }
    }
    pub fn finish(self) -> io::Result<bool> {
        if self.signal(15).unwrap_or(true) {
            std::thread::sleep(Duration::from_millis(200));
            let _ = self.signal(9);
        }
        reap(self.pid)?;
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            reap_exited()?;
            // After reap the ID may be reused. Only probe it; reuse can yield
            // a conservative "left", never permission to send another signal.
            if checked(unsafe { kill(-self.pid, 0) }).is_err_and(|e| e.raw_os_error() == Some(3)) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
fn reap_exited() -> io::Result<()> {
    loop {
        match checked(unsafe { waitpid(-1, std::ptr::null_mut(), 1) }) {
            Ok(0) => return Ok(()),
            Ok(_) => continue,
            Err(e) if e.raw_os_error() == Some(10) => return Ok(()), // ECHILD
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}
fn reap(pid: i32) -> io::Result<()> {
    loop {
        match checked(unsafe { waitpid(pid, std::ptr::null_mut(), 0) }) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => return result.map(|_| ()),
        }
    }
}
fn fork_held(args: Vec<OsString>, log_fd: RawFd) -> io::Result<(Harness, PipeWriter)> {
    let args = args
        .iter()
        .map(|s| CString::new(s.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let argv: Vec<_> = args
        .iter()
        .map(|s| s.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect();
    let (gate, release) = pipe()?;
    let (stdin, input) = pipe()?;
    let (out, stdout) = pipe()?;
    let (err, stderr) = pipe()?;
    for fd in [input.as_raw_fd(), out.as_raw_fd(), err.as_raw_fd()] {
        nonblocking(fd)?;
    }
    let pid = checked(unsafe { fork() })?;
    if pid == 0 {
        unsafe {
            close(release.as_raw_fd());
            close(log_fd);
            let mut go = 0u8;
            if read(gate.as_raw_fd(), (&raw mut go).cast(), 1) != 1 || go != 1 {
                _exit(125)
            }
            if dup2(stdin.as_raw_fd(), 0) < 0
                || dup2(stdout.as_raw_fd(), 1) < 0
                || dup2(stderr.as_raw_fd(), 2) < 0
            {
                _exit(126)
            }
            signal(13, 0);
            execvp(argv[0], argv.as_ptr());
            _exit(127);
        }
    }
    checked(unsafe { setpgid(pid, pid) })?;
    Ok((
        Harness {
            group: Group { pid },
            input,
            out,
            err,
        },
        release,
    ))
}

pub struct Socket {
    pub listener: UnixListener,
    path: PathBuf,
    inode: (u64, u64),
}

fn inode(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn socket_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn check_socket_dir(dir: &Path) -> io::Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != unsafe { geteuid() } || meta.mode() & 0o7777 != 0o700 {
        return Err(io::Error::other(format!(
            "unsafe socket directory: {}",
            dir.display()
        )));
    }
    Ok(())
}

impl Socket {
    fn bind(path: PathBuf) -> io::Result<Self> {
        let dir = socket_dir(&path);
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        check_socket_dir(dir)?;
        let listener = UnixListener::bind(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("bind {}: {e}", path.display())))?;
        let socket = Self {
            listener,
            inode: inode(&fs::symlink_metadata(&path)?),
            path,
        };
        socket.listener.set_nonblocking(true)?;
        Ok(socket)
    }

    pub fn refresh(&mut self) -> io::Result<()> {
        match fs::symlink_metadata(&self.path) {
            Ok(meta) if inode(&meta) == self.inode => return Ok(()),
            Ok(meta) => {
                check_socket_dir(socket_dir(&self.path))?;
                // A cleaner can replace the name while the
                // original listener is still open. Never unlink a listener or a non-socket.
                if !meta.file_type().is_socket() || !refused(&self.path)? {
                    return Err(io::Error::other(format!(
                        "socket path was replaced: {}",
                        self.path.display()
                    )));
                }
                fs::remove_file(&self.path)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        *self = Self::bind(self.path.clone())?;
        Ok(())
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if check_socket_dir(socket_dir(&self.path)).is_ok()
            && fs::symlink_metadata(&self.path).is_ok_and(|meta| inode(&meta) == self.inode)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn refused(path: &Path) -> io::Result<bool> {
    unsafe extern "C" {
        fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
        fn connect(fd: c_int, address: *const c_void, len: u32) -> c_int;
    }
    #[repr(C)]
    struct Address {
        #[cfg(target_os = "linux")]
        family: u16,
        #[cfg(target_os = "macos")]
        len: u8,
        #[cfg(target_os = "macos")]
        family: u8,
        #[cfg(target_os = "linux")]
        path: [u8; 108],
        #[cfg(target_os = "macos")]
        path: [u8; 104],
    }
    let bytes = path.as_os_str().as_bytes();
    let len = 2 + bytes.len() + 1;
    let mut addr: Address = unsafe { std::mem::zeroed() };
    if bytes.len() >= addr.path.len() || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid socket path",
        ));
    }
    addr.family = 1; // AF_UNIX
    #[cfg(target_os = "macos")]
    {
        addr.len = len as u8;
    }
    addr.path[..bytes.len()].copy_from_slice(bytes);
    // A blocking connect can hang on a live listener with a full backlog.
    let fd = unsafe { OwnedFd::from_raw_fd(checked(socket(1, 1, 0))?) };
    nonblocking(fd.as_raw_fd())?;
    Ok(
        checked(unsafe { connect(fd.as_raw_fd(), (&raw const addr).cast(), len as u32) })
            .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused),
    )
}
pub fn run() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let usage = || io::Error::other("usage: meridian-hold LOG_FD SOCKET -- COMMAND [ARG...]");
    let fd = args
        .next()
        .and_then(|s| s.to_str()?.parse::<i32>().ok())
        .filter(|&fd| fd >= 3)
        .ok_or_else(usage)?;
    let path = PathBuf::from(args.next().ok_or_else(usage)?);
    if args.next().as_deref() != Some("--".as_ref()) {
        return Err(usage());
    }
    let cmd: Vec<_> = args.collect();
    if cmd.is_empty() {
        return Err(usage());
    }
    checked(unsafe { setsid() })?;
    #[cfg(target_os = "linux")]
    checked(unsafe { prctl(36, 1usize, 0usize, 0usize, 0usize) })?;
    checked(unsafe { fcntl(fd, 2, 1) })?;
    let flags = checked(unsafe { fcntl(fd, 3) })?;
    if flags & 3 != 2 {
        return Err(io::Error::other("log fd must be read/write"));
    }
    #[cfg(target_os = "macos")]
    let append = 8;
    #[cfg(target_os = "linux")]
    let append = 0o2000;
    checked(unsafe { fcntl(fd, 4, flags | append) })?;
    #[cfg(target_os = "linux")]
    let sigchld = 17;
    #[cfg(target_os = "macos")]
    let sigchld = 20;
    unsafe {
        signal(sigchld, 0);
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let mut socket = Socket::bind(path)?;
    let (child, mut release) = fork_held(cmd, fd)?;
    let mut log = Log::new(file)?;
    let pid = std::process::id() as i32;
    let facts = format!(
        "{pid} {} {} {} {}",
        birth(pid)?,
        child.group.pid,
        birth(child.group.pid)?,
        child.group.pid
    );
    log.event("start", facts.as_bytes())?;
    release.write_all(&[1])?;
    drop(release);
    serve::run(&mut socket, child, &facts, &mut log)?;
    log.sync()?;
    drop(log);
    drop(socket);
    Ok(())
}

pub fn queued(fd: RawFd) -> io::Result<usize> {
    unsafe extern "C" {
        fn ioctl(fd: c_int, request: std::ffi::c_ulong, ...) -> c_int;
    }
    #[cfg(target_os = "linux")]
    let request = 0x541b;
    #[cfg(target_os = "macos")]
    let request = 0x4004667f;
    let mut bytes = 0i32;
    checked(unsafe { ioctl(fd, request, &mut bytes) })?;
    Ok(bytes as usize)
}
