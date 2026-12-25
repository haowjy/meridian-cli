use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io,
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::UnixStream as StdStream,
            process::CommandExt,
        },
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

pub fn create_locked_log(log: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(log)?;
    file.lock()?;
    Ok(file)
}

pub fn spawn_holder(
    holder: &Path,
    log: &Path,
    file: File,
    socket: &Path,
    cwd: &Path,
    argv: &[String],
    env: BTreeMap<String, OsString>,
) -> Result<Launch> {
    prepare_socket_dir(socket)?;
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

pub fn start(
    holder: &Path,
    log: &Path,
    socket: &Path,
    cwd: &Path,
    argv: &[String],
    env: BTreeMap<String, OsString>,
) -> Result<Launch> {
    let file = create_locked_log(log)?;
    spawn_holder(holder, log, file, socket, cwd, argv, env)
}

/// The holder refuses to bind unless the socket's directory is owned by this user with
/// mode exactly 0700, so the launcher creates it that way (and repairs an older 0755 one).
fn prepare_socket_dir(socket: &Path) -> Result<()> {
    let dir = socket
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .context("holder socket path has no directory")?;
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).with_context(|| format!("creating {}", dir.display())),
    }
    let meta = fs::symlink_metadata(dir)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() },
        "holder socket directory {} is not a directory owned by this user",
        dir.display()
    );
    if meta.mode() & 0o7777 != 0o700 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    Ok(())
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

    pub fn warm_socket(&self) -> Result<Option<UnixStream>> {
        match self.version {
            Version::V1 => Ok(None),
            Version::V2 => Ok(Some(UnixStream::from_std(StdStream::from(
                self.socket.as_fd().try_clone_to_owned()?,
            ))?)),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_dir_is_created_or_repaired_to_0700() {
        let tmp = tempfile::tempdir().unwrap();
        let fresh = tmp.path().join("run/hold");
        prepare_socket_dir(&fresh.join("x.sock")).unwrap();
        assert_eq!(fs::metadata(&fresh).unwrap().mode() & 0o7777, 0o700);

        let loose = tmp.path().join("loose");
        fs::create_dir(&loose).unwrap();
        fs::set_permissions(&loose, Permissions::from_mode(0o755)).unwrap();
        prepare_socket_dir(&loose.join("x.sock")).unwrap();
        assert_eq!(fs::metadata(&loose).unwrap().mode() & 0o7777, 0o700);
    }
}
