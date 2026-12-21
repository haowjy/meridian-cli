use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use meridian_harness::HolderAction;
use tokio::{io::AsyncWriteExt, net::UnixStream};

use crate::{
    Identity, Lock, Version, encode_action_body, encode_warm_deadline_body, parse_admission_line,
    read_line_capped, write_frame,
};

pub struct Launch {
    pub child: Child,
    pub _lock: File,
}

pub fn start(
    holder: &Path,
    log: &Path,
    socket: &Path,
    cwd: &Path,
    argv: &[String],
    env: BTreeMap<String, OsString>,
) -> Result<Launch> {
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(log)?;
    file.lock()?;
    let fd = file.as_raw_fd();
    let mut command = Command::new(holder);
    command
        .arg(fd.to_string())
        .arg(socket)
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
                .mode(0o600)
                .open(log.with_extension("holder.stderr"))?,
        );
    unsafe {
        command.pre_exec(move || {
            // Make only the child's copy of the lock fd inheritable across exec.
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let child = command
        .spawn()
        .with_context(|| format!("starting {}", holder.display()))?;
    Ok(Launch { child, _lock: file })
}

pub fn lock_status(log: &Path) -> Result<Lock> {
    let f = match File::open(log) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Lock::Missing),
        Err(e) => return Err(e.into()),
    };
    match f.try_lock() {
        Ok(()) => Ok(Lock::Free),
        Err(std::fs::TryLockError::WouldBlock) => Ok(Lock::Held),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

pub struct Admission {
    pub writer: Writer,
    pub seq: u64,
    pub end: u64,
    pub identity: Identity,
}

pub async fn admit(path: &Path) -> Result<Option<Admission>> {
    match tokio::time::timeout(Duration::from_millis(100), admission(path)).await {
        Ok(Ok(admission)) => Ok(admission),
        Ok(Err(err))
            if err.downcast_ref::<io::Error>().is_some_and(|e| {
                matches!(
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

async fn admission(path: &Path) -> Result<Option<Admission>> {
    let sock = UnixStream::connect(path).await?;
    let mut reader = tokio::io::BufReader::new(sock);
    let Some(reply) = read_line_capped(&mut reader, 512).await? else {
        return Ok(None);
    };
    let line = std::str::from_utf8(&reply)?;
    let Some((version, seq, end, identity)) = parse_admission_line(line)? else {
        return Ok(None);
    };
    let peer = reader.get_ref().peer_cred()?;
    ensure!(
        peer.uid() == unsafe { libc::geteuid() } && peer.pid() == Some(identity.holder as i32),
        "admission does not match holder socket peer"
    );
    Ok(Some(Admission {
        writer: Writer {
            socket: reader.into_inner(),
            version,
        },
        seq,
        end,
        identity,
    }))
}

pub struct Writer {
    socket: UnixStream,
    version: Version,
}

impl Writer {
    pub fn version(&self) -> Version {
        self.version
    }

    pub async fn frame(&mut self, action: HolderAction) -> Result<()> {
        let body = encode_action_body(action)?;
        write_frame(&mut self.socket, &body).await
    }

    pub async fn warm_deadline(&mut self, deadline_ms: u64) -> Result<()> {
        if self.version != Version::V2 {
            return Ok(());
        }
        warm_deadline(&mut self.socket, deadline_ms).await
    }
}

pub async fn warm_deadline(socket: &mut UnixStream, deadline_ms: u64) -> Result<()> {
    let body = encode_warm_deadline_body(deadline_ms);
    if let Err(err) = write_frame(socket, &body).await {
        let _ = socket.shutdown().await;
        return Err(err);
    }
    Ok(())
}
