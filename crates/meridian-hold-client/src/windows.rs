use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::windows::io::AsRawHandle,
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use meridian_harness::HolderAction;
use tokio::{
    io::AsyncWriteExt,
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
};
use windows_sys::Win32::{
    Foundation::{ERROR_LOCK_VIOLATION, ERROR_PIPE_BUSY, HANDLE},
    Storage::FileSystem::{
        LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx, UnlockFileEx,
    },
    System::{IO::OVERLAPPED, Pipes::GetNamedPipeServerProcessId},
};

use crate::{
    Identity, Lock, Version, encode_action_body, encode_warm_deadline_body, parse_admission_line,
    read_line_capped, write_frame,
};

/// Two-byte lock handoff offsets shared with Windows `meridian-hold`.
const LOCK_BYTE_LAUNCHER: u64 = u64::MAX - 2;
const LOCK_BYTE_HOLDER: u64 = u64::MAX - 1;

pub struct Launch {
    pub child: Child,
    pub _lock: File,
}

fn lock_byte(file: &File, offset: u64) -> io::Result<()> {
    let handle = file.as_raw_handle() as HANDLE;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.Anonymous.Anonymous.Offset = offset as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    let ok = unsafe {
        LockFileEx(
            handle,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn unlock_byte(file: &File, offset: u64) -> io::Result<()> {
    let handle = file.as_raw_handle() as HANDLE;
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.Anonymous.Anonymous.Offset = offset as u32;
    overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
    let ok = unsafe { UnlockFileEx(handle, 0, 1, 0, &mut overlapped) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn create_locked_log(log: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(log)?;
    lock_byte(&file, LOCK_BYTE_LAUNCHER).context("locking launcher handoff byte")?;
    Ok(file)
}

pub fn spawn_holder(
    holder: &Path,
    log: &Path,
    file: File,
    pipe_name: &Path,
    cwd: &Path,
    argv: &[String],
    env: BTreeMap<String, OsString>,
) -> Result<Launch> {
    let mut command = Command::new(holder);
    command
        .arg(log)
        .arg(pipe_name)
        .arg("--")
        .args(argv)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(log.with_extension("holder.stderr"))?,
        );
    let child = command
        .spawn()
        .with_context(|| format!("starting {}", holder.display()))?;
    Ok(Launch { child, _lock: file })
}

pub fn start(
    holder: &Path,
    log: &Path,
    pipe_name: &Path,
    cwd: &Path,
    argv: &[String],
    env: BTreeMap<String, OsString>,
) -> Result<Launch> {
    let file = create_locked_log(log)?;
    spawn_holder(holder, log, file, pipe_name, cwd, argv, env)
}

pub fn lock_status(log: &Path) -> Result<Lock> {
    let f = match OpenOptions::new().read(true).write(true).open(log) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Lock::Missing),
        Err(e) => return Err(e.into()),
    };
    for offset in [LOCK_BYTE_LAUNCHER, LOCK_BYTE_HOLDER] {
        match lock_byte(&f, offset) {
            Ok(()) => {
                let _ = unlock_byte(&f, offset);
            }
            Err(e) if e.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) => {
                return Ok(Lock::Held);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Lock::Free)
}

pub struct Admission {
    pub writer: Writer,
    pub seq: u64,
    pub end: u64,
    pub identity: Identity,
}

pub async fn admit(pipe_name: &Path) -> Result<Option<Admission>> {
    match tokio::time::timeout(Duration::from_millis(100), admission(pipe_name)).await {
        Ok(Ok(admission)) => Ok(admission),
        Ok(Err(err))
            if err.downcast_ref::<io::Error>().is_some_and(|e| {
                e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
                    || matches!(
                        e.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::NotConnected
                    )
            }) =>
        {
            Ok(None)
        }
        Ok(Err(err)) => Err(err),
        Err(_) => Ok(None),
    }
}

async fn admission(pipe_name: &Path) -> Result<Option<Admission>> {
    let pipe = ClientOptions::new().open(pipe_name)?;
    let mut reader = tokio::io::BufReader::new(pipe);
    let Some(reply) = read_line_capped(&mut reader, 512).await? else {
        return Ok(None);
    };
    let line = std::str::from_utf8(&reply)?;
    let Some((version, seq, end, identity)) = parse_admission_line(line)? else {
        return Ok(None);
    };
    let mut server_pid: u32 = 0;
    let ok = unsafe {
        GetNamedPipeServerProcessId(reader.get_ref().as_raw_handle() as HANDLE, &mut server_pid)
    };
    ensure!(
        ok != 0 && server_pid == identity.holder,
        "admission does not match holder pipe server pid"
    );
    Ok(Some(Admission {
        writer: Writer {
            pipe: reader.into_inner(),
            version,
        },
        seq,
        end,
        identity,
    }))
}

pub struct Writer {
    pipe: NamedPipeClient,
    version: Version,
}

impl Writer {
    pub fn version(&self) -> Version {
        self.version
    }

    pub async fn frame(&mut self, action: HolderAction) -> Result<()> {
        let body = encode_action_body(action)?;
        write_frame(&mut self.pipe, &body).await
    }

    pub async fn warm_deadline(&mut self, deadline_ms: u64) -> Result<()> {
        if self.version != Version::V2 {
            return Ok(());
        }
        warm_deadline(&mut self.pipe, deadline_ms).await
    }
}

pub async fn warm_deadline(pipe: &mut NamedPipeClient, deadline_ms: u64) -> Result<()> {
    let body = encode_warm_deadline_body(deadline_ms);
    if let Err(err) = write_frame(pipe, &body).await {
        let _ = pipe.shutdown().await;
        return Err(err);
    }
    Ok(())
}
