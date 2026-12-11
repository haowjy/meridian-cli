use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, BufRead as _, BufReader, Read as _},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream as StdStream,
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use meridian_harness::{Control, Exit, HolderAction, LogRecord};
use tokio::{io::AsyncWriteExt, net::UnixStream};

use crate::{platform, state::End, wire};

// Matches Python's default timeouts.kill_grace_minutes.
pub const KILL_GRACE: Duration = Duration::from_secs(2);

const CAP: usize = 16 * 1024 * 1024;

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
    super::crash("after_log_created");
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
            // Never make the daemon's own descriptor inheritable.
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
    super::crash("before_holder_answer");
    Ok(Launch { child, _lock: file })
}

pub enum Lock {
    Missing,
    Held,
    Free,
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
    let Some(reply) = wire::read_line(&mut reader, 512).await? else {
        return Ok(None);
    };
    let line = std::str::from_utf8(&reply)?.trim_end();
    if line == "BUSY" {
        return Ok(None);
    }
    let mut fields = line.split_whitespace();
    ensure!(fields.next() == Some("OK"), "unsupported holder admission");
    let version = match fields.next() {
        Some("1") => Version::V1,
        Some("2") => Version::V2,
        _ => bail!("unsupported holder admission"),
    };
    let seq = fields.next().context("missing sequence")?.parse()?;
    let end = fields.next().context("missing byte offset")?.parse()?;
    let identity = Identity::parse(fields)?;
    let peer = reader.get_ref().peer_cred()?;
    ensure!(
        peer.uid() == unsafe { libc::geteuid() } && peer.pid() == Some(identity.holder),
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

#[derive(Clone, Copy)]
enum Version {
    V1,
    V2,
}

pub struct Writer {
    socket: UnixStream,
    version: Version,
}

impl Writer {
    pub fn warm_socket(&self) -> Result<Option<UnixStream>> {
        match self.version {
            Version::V1 => Ok(None),
            Version::V2 => Ok(Some(UnixStream::from_std(StdStream::from(
                self.socket.as_fd().try_clone_to_owned()?,
            ))?)),
        }
    }

    pub async fn frame(&mut self, action: HolderAction) -> Result<()> {
        let body = match action {
            HolderAction::WriteLine(line) => {
                ensure!(
                    !line.contains('\n') && line.len() < CAP,
                    "invalid stdin frame"
                );
                let mut body = Vec::with_capacity(line.len() + 1);
                body.push(b'I');
                body.extend(line.into_bytes());
                body
            }
            HolderAction::Control(Control::CloseStdin) => vec![b'C'],
            HolderAction::Control(Control::Stop) => [
                b"T".as_slice(),
                &(KILL_GRACE.as_millis() as u32).to_be_bytes(),
            ]
            .concat(),
            HolderAction::Control(Control::Signal { signal }) => vec![b'S', u8::try_from(signal)?],
        };
        write_frame(&mut self.socket, &body).await
    }
}

pub async fn warm_deadline(socket: &mut UnixStream, deadline_ms: u64) -> Result<()> {
    let mut body = [b'D'; 9];
    body[1..].copy_from_slice(&deadline_ms.to_be_bytes());
    if let Err(err) = write_frame(socket, &body).await {
        // A timed-out write may have left a partial frame on the shared connection.
        let _ = socket.shutdown().await;
        return Err(err);
    }
    Ok(())
}

async fn write_frame(socket: &mut UnixStream, body: &[u8]) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(2), async {
        socket.write_all(&(body.len() as u32).to_be_bytes()).await?;
        socket.write_all(body).await
    })
    .await??;
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    holder: i32,
    holder_birth: String,
    harness: i32,
    harness_birth: String,
    pgid: i32,
}
impl Identity {
    fn parse(mut fields: std::str::SplitWhitespace<'_>) -> Result<Self> {
        let mut next = || fields.next().context("incomplete process identity");
        let s = Self {
            holder: next()?.parse()?,
            holder_birth: next()?.into(),
            harness: next()?.parse()?,
            harness_birth: next()?.into(),
            pgid: next()?.parse()?,
        };
        ensure!(
            fields.next().is_none() && s.holder > 0 && s.harness > 0 && s.harness == s.pgid,
            "invalid process identity"
        );
        Ok(s)
    }
    pub fn sweep(&self) -> Result<bool> {
        platform::sweep(self.harness, &self.harness_birth)
    }
}

// Called only after the writer lock is free. A damaged record cannot certify exit.
pub fn fault_exit(log: PathBuf, mut identity: Option<Identity>) -> Result<End> {
    let mut incomplete_cleanup = true;
    if let Ok(mut reader) = Reader::open(log) {
        loop {
            match reader.next() {
                Ok(Some(Record {
                    seq: 1,
                    body: Body::Start(start),
                    ..
                })) => {
                    identity.get_or_insert(start);
                }
                Ok(Some(Record {
                    body: Body::Log(LogRecord::Exit(exit)),
                    ..
                })) => {
                    return Ok(End {
                        code: exit.code,
                        signal: exit.signal,
                        incomplete_cleanup: exit.incomplete_cleanup,
                        reason: None,
                    });
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    // A holder cannot release the harness before logging start.
                    incomplete_cleanup = reader.seq != 0 || identity.is_some();
                    break;
                }
                Err(_) => break,
            }
        }
        if let Some(identity) = identity {
            incomplete_cleanup = !identity.sweep()?;
        }
    }
    Ok(End {
        code: None,
        signal: None,
        incomplete_cleanup,
        reason: Some("holder exit could not be replayed".into()),
    })
}

pub struct Record {
    pub seq: u64,
    pub end: u64,
    pub body: Body,
}
pub enum Body {
    Start(Identity),
    Log(LogRecord),
}

pub struct Reader {
    pub path: PathBuf,
    reader: BufReader<File>,
    buf: Vec<u8>,
    pub seq: u64,
    pub end: u64,
}

impl Reader {
    pub fn open(path: PathBuf) -> Result<Self> {
        let reader = BufReader::new(File::open(&path)?);
        Ok(Self {
            path,
            reader,
            buf: Vec::new(),
            seq: 0,
            end: 0,
        })
    }
    pub fn next(&mut self) -> Result<Option<Record>> {
        let max = CAP + 64;
        (&mut self.reader)
            .take(max.saturating_sub(self.buf.len()) as u64)
            .read_until(b'\n', &mut self.buf)?;
        ensure!(self.buf.len() < max, "oversized holder log record");
        if self.buf.last() != Some(&b'\n') {
            return Ok(None);
        }
        let n = self.buf.len();
        let result = parse(&self.buf);
        self.buf.clear();
        let (seq, body) =
            result.with_context(|| format!("{} at byte {}", self.path.display(), self.end))?;
        ensure!(seq == self.seq + 1, "non-contiguous holder log");
        self.seq = seq;
        self.end += n as u64;
        Ok(Some(Record {
            seq,
            end: self.end,
            body,
        }))
    }
}

fn parse(line: &[u8]) -> Result<(u64, Body)> {
    let tab = line
        .iter()
        .position(|b| *b == b'\t')
        .context("missing log header")?;
    let head = std::str::from_utf8(&line[..tab])?;
    let mut it = head.split(' ');
    let seq = it.next().context("missing sequence")?.parse()?;
    let kind = it.next().context("missing kind")?;
    let len: usize = it.next().context("missing length")?.parse()?;
    let bytes = line[tab + 1..]
        .strip_suffix(b"\t!\n")
        .context("uncommitted log line")?;
    let stored = if matches!(kind, "out" | "err") {
        len.min(1024 * 1024)
    } else {
        len
    };
    ensure!(
        it.next().is_none() && bytes.len() == stored,
        "invalid log length"
    );
    let text = || String::from_utf8_lossy(bytes).into_owned();
    let body = match kind {
        "start" => {
            return Ok((
                seq,
                Body::Start(Identity::parse(
                    std::str::from_utf8(bytes)?.split_whitespace(),
                )?),
            ));
        }
        "in" => LogRecord::Input(text()),
        "out" if len > stored => LogRecord::TruncatedStdout {
            original_bytes: len,
        },
        "out" => LogRecord::Stdout(text()),
        "err" => LogRecord::Stderr(text()),
        "close" => LogRecord::Control(Control::CloseStdin),
        "stop" => LogRecord::Control(Control::Stop),
        "signal" => LogRecord::Control(Control::Signal {
            signal: text().parse()?,
        }),
        "exit" => {
            let mut fields = std::str::from_utf8(bytes)?.split_whitespace();
            let kind = fields.next().context("invalid exit")?;
            let n = fields.next().context("missing exit status")?.parse()?;
            let incomplete_cleanup = match (fields.next(), fields.next(), fields.next()) {
                (Some("group"), Some("clean"), None) => false,
                // An old exit record proves the leader status, not group cleanup.
                (Some("group"), Some("left"), None) | (None, None, None) => true,
                _ => bail!("invalid group cleanup status"),
            };
            let (code, signal) = match kind {
                "code" => (Some(n), None),
                "signal" => (None, Some(n)),
                _ => bail!("invalid exit kind"),
            };
            LogRecord::Exit(Exit {
                code,
                signal,
                incomplete_cleanup,
            })
        }
        _ => bail!("unsupported holder record {kind}"),
    };
    Ok((seq, Body::Log(body)))
}
