use std::{
    ffi::OsStr,
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};

use crate::state::hash;

pub fn check_owned_path(path: &Path, mode: u32, directory: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let expected_kind = if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    };
    ensure!(
        expected_kind && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o7777 == mode,
        "unsafe state path: {}",
        path.display()
    );
    Ok(())
}

pub fn socket_path(path: &Path) -> Result<PathBuf> {
    let uid = unsafe { libc::geteuid() };
    let root = PathBuf::from(format!("/tmp/meridian-next-{uid}"));
    let socket = root.join(format!(
        "{}.sock",
        &hash(path.as_os_str().as_encoded_bytes())[..32]
    ));
    prepare_socket_dir(&socket)?;
    Ok(socket)
}

pub fn prepare_socket_dir(socket: &Path) -> Result<()> {
    let root = socket.parent().context("missing socket directory")?;
    match fs::DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    check_owned_path(root, 0o700, true)
}

pub fn remove_socket(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn image_stamp(path: &Path) -> io::Result<(u64, u64, i64, i64)> {
    let m = fs::metadata(path)?;
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

pub fn executable_on_path(name: &OsStr, path: &OsStr, cwd: &Path) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|entry| cwd.join(entry).join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0))
}

pub fn invoked_image() -> Result<PathBuf> {
    let arg = std::env::args_os()
        .next()
        .context("missing executable name")?;
    let cwd = std::env::current_dir()?;
    let path = Path::new(&arg);
    if path.components().count() > 1 || path.is_absolute() || arg.as_encoded_bytes().contains(&b'/')
    {
        Ok(cwd.join(path))
    } else {
        executable_on_path(&arg, &std::env::var_os("PATH").unwrap_or_default(), &cwd)
            .or_else(|| std::env::current_exe().ok())
            .context("cannot determine executable path")
    }
}

pub fn check_start_boundary() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        // Linux reserves this inode for the initial PID namespace. Reading PID 1's link
        // requires ptrace access, and PID 1 in a sandbox's own procfs is not the host init.
        let own = namespace().context("cannot verify PID namespace")?;
        ensure!(
            own == "pid:[4026531836]",
            "cannot start a daemon inside a different PID namespace"
        );
    }
    #[cfg(target_os = "macos")]
    ensure!(
        namespace().as_deref() == Some("seatbelt:0"),
        "cannot start a daemon from a sandbox"
    );
    Ok(())
}

pub fn namespace() -> Option<String> {
    #[cfg(target_os = "linux")]
    return fs::read_link("/proc/self/ns/pid")
        .ok()?
        .into_os_string()
        .into_string()
        .ok();
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn sandbox_check(
                pid: libc::pid_t,
                operation: *const libc::c_char,
                kind: libc::c_int,
                ...
            ) -> libc::c_int;
        }
        let confined = unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) };
        return matches!(confined, 0 | 1).then(|| format!("seatbelt:{confined}"));
    }
    #[allow(unreachable_code)]
    None
}

pub fn detach(image: &Path, home: &Path) -> Result<()> {
    check_start_boundary()?;
    let args = [OsStr::new("daemon"), OsStr::new("--home"), home.as_os_str()];
    #[cfg(not(feature = "crash-points"))]
    let env: [(&str, std::ffi::OsString); 0] = [];
    #[cfg(feature = "crash-points")]
    let env: Vec<_> = [
        "MERIDIAN_NEXT_CRASH_POINT",
        "MERIDIAN_NEXT_TEST_CLAUDE",
        "MERIDIAN_NEXT_TEST_MARS",
        "MERIDIAN_NEXT_TEST_HOLDER_DELAY_MS",
        "MERIDIAN_NEXT_TEST_CACHE_SECS",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key, value)))
    .collect();
    let diagnostics = home.join("run/daemon.stderr");
    // The service manager, not the requesting holder, must be the daemon's parent.
    #[cfg(target_os = "linux")]
    {
        let unit = format!("meridian-next-{}.service", uuid::Uuid::new_v4());
        let result = Command::new("/usr/bin/systemd-run")
            .env_clear()
            .envs(
                ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"]
                    .into_iter()
                    .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
            )
            .args([
                "--user",
                "--quiet",
                "--collect",
                "--property=Type=exec",
                "--property=KillMode=process",
                "--unit",
                &unit,
            ])
            .arg(format!(
                "--property=StandardError=append:{}",
                diagnostics.display()
            ))
            .args(["--working-directory=/", "/usr/bin/env", "-i"])
            .args(env.iter().map(|(key, value)| {
                let mut pair = std::ffi::OsString::from(format!("{key}="));
                pair.push(value);
                pair
            }))
            .arg(image)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if result.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }
    let mut command = Command::new(image);
    command
        .args(args)
        .current_dir("/")
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&diagnostics)?,
        );
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => Err(io::Error::last_os_error()),
                0 => Ok(()),
                _ => libc::_exit(0),
            }
        });
    }
    ensure!(command.status()?.success(), "could not detach daemon");
    Ok(())
}

pub fn sweep(pid: i32, birth: &str) -> Result<bool> {
    #[cfg(target_os = "linux")]
    {
        if !sweep_leader(pid, birth)? {
            return Ok(false);
        }
        // Signal 0 checks for members without signalling any process. EPERM is not proof of absence.
        // pidfd readiness precedes adoption/reaping of a zombie leader.
        for _ in 0..20 {
            if unsafe { libc::kill(-pid, 0) } < 0 {
                return Ok(io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(false)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (pid, birth);
        Ok(false)
    }
}

#[cfg(target_os = "linux")]
fn sweep_leader(pid: i32, birth: &str) -> Result<bool> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    ensure!(pid > 0, "invalid harness PID");
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return match io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Ok(true),
            Some(libc::ENOSYS | libc::EPERM) => Ok(false),
            _ => Err(io::Error::last_os_error().into()),
        };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
    };
    let ticks = stat
        .rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .context("invalid process stat")?;
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    if birth != format!("{}:{ticks}", boot.trim()) {
        return Ok(true);
    }
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        return Ok(error.raw_os_error() == Some(libc::ESRCH));
    }
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    Ok(unsafe { libc::poll(&mut poll, 1, 1000) } > 0)
}
