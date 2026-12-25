#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::{
    Admission, Launch, Writer, admit, create_locked_log, lock_status, spawn_holder, start,
    warm_deadline,
};
#[cfg(windows)]
pub use windows::{
    Admission, Launch, Writer, admit, create_locked_log, lock_status, spawn_holder, start,
    warm_deadline,
};

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{BufRead as _, BufReader, Read as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use meridian_harness::{Control, Exit, HolderAction, LogRecord};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

pub const KILL_GRACE: Duration = Duration::from_secs(2);
pub const CAP: usize = 16 * 1024 * 1024;
pub const MAX_RECORD_PAYLOAD: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    Missing,
    Held,
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V1,
    V2,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub holder: u32,
    pub holder_birth: String,
    pub harness: u32,
    pub harness_birth: String,
    pub pgid: u32,
}

impl Identity {
    pub fn parse(mut fields: std::str::SplitWhitespace<'_>) -> Result<Self> {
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
}

pub fn hash_path(path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_os_str().as_encoded_bytes());
    hex::encode(hasher.finalize())
}

/// Deterministic Windows Named Pipe name for a given run log path.
pub fn pipe_name_for_log(log: &Path) -> String {
    let digest = hash_path(log);
    format!(r"\\.\pipe\meridian-hold-{}", &digest[..32])
}

/// Deterministic Unix domain socket path inside `socket_dir` for a given run log path.
pub fn socket_path_for_log(socket_dir: &Path, log: &Path) -> PathBuf {
    let digest = hash_path(log);
    socket_dir.join(format!("{}.sock", &digest[..32]))
}

/// Spawns `meridian-hold`, polls for admission while watching for early holder exit,
/// drops the launcher lock once admission settles, and reaps the holder child in the
/// background when it exits so no zombies accumulate. A holder that isn't admitted is
/// killed, because its caller never gets a `Writer` to stop it with.
pub async fn spawn_and_admit(
    holder: &Path,
    log: &Path,
    endpoint: &Path,
    cwd: &Path,
    argv: &[String],
    env: BTreeMap<String, OsString>,
    timeout: Duration,
) -> Result<Admission> {
    let Launch { mut child, _lock } = start(holder, log, endpoint, cwd, argv, env)?;
    let admitted = admit_spawned(&mut child, log, endpoint, timeout).await;
    // The holder owns the run log lock from here on.
    drop(_lock);
    if admitted.is_err() {
        let _ = child.kill();
    }
    // Not `spawn_blocking`: a runtime waits for its blocking tasks when it shuts down, so a
    // CLI that ignores its closed stdin would keep the caller from exiting.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    admitted
}

async fn admit_spawned(
    child: &mut std::process::Child,
    log: &Path,
    endpoint: &Path,
    timeout: Duration,
) -> Result<Admission> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(adm) = admit(endpoint).await? {
            // The endpoint's peer pid is checked against the pid the greeting reports;
            // only the pid we spawned proves the greeting came from our holder.
            ensure!(
                adm.identity.holder == child.id(),
                "holder admission came from pid {}, not the spawned holder {}",
                adm.identity.holder,
                child.id()
            );
            return Ok(adm);
        }
        let failure = if let Some(status) = child.try_wait()? {
            format!("meridian-hold exited before admission ({status})")
        } else if Instant::now() >= deadline {
            format!(
                "timed out waiting for meridian-hold admission after {} ms",
                timeout.as_millis()
            )
        } else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        };
        let diag = read_holder_stderr(log);
        if diag.is_empty() {
            bail!("{failure}");
        }
        bail!("{failure}: {diag}");
    }
}

fn read_holder_stderr(log: &Path) -> String {
    let path = log.with_extension("holder.stderr");
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = file.take(4096).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).trim().to_owned()
}

pub fn parse_admission_line(line: &str) -> Result<Option<(Version, u64, u64, Identity)>> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed == "BUSY" {
        return Ok(None);
    }
    let mut fields = trimmed.split_whitespace();
    ensure!(fields.next() == Some("OK"), "unsupported holder admission");
    let version = match fields.next() {
        Some("1") => Version::V1,
        Some("2") => Version::V2,
        _ => bail!("unsupported holder admission"),
    };
    let seq = fields.next().context("missing sequence")?.parse()?;
    let end = fields.next().context("missing byte offset")?.parse()?;
    let identity = Identity::parse(fields)?;
    Ok(Some((version, seq, end, identity)))
}

pub fn encode_action_body(action: HolderAction) -> Result<Vec<u8>> {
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
    Ok(body)
}

pub fn encode_warm_deadline_body(deadline_ms: u64) -> [u8; 9] {
    let mut body = [b'D'; 9];
    body[1..].copy_from_slice(&deadline_ms.to_be_bytes());
    body
}

pub(crate) async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, body: &[u8]) -> Result<()> {
    ensure!(
        !body.is_empty() && body.len() <= CAP,
        "invalid holder frame length"
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        writer.write_all(&(body.len() as u32).to_be_bytes()).await?;
        writer.write_all(body).await
    })
    .await??;
    Ok(())
}

pub(crate) async fn read_line_capped<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            if !line.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "partial holder admission line",
                )
                .into());
            }
            return Ok(None);
        }
        let end = buf.iter().position(|b| *b == b'\n').map(|i| i + 1);
        let n = end.unwrap_or(buf.len());
        ensure!(line.len() + n <= max, "holder admission line too large");
        line.extend_from_slice(&buf[..n]);
        reader.consume(n);
        if end.is_some() {
            return Ok(Some(line));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub seq: u64,
    pub end: u64,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Start(Identity),
    Log(LogRecord),
}

/// Incremental, lock-free reader for a `meridian-hold` log file.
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

    pub fn next_record(&mut self) -> Result<Option<Record>> {
        let max = CAP + 64;
        (&mut self.reader)
            .take(max.saturating_sub(self.buf.len()) as u64)
            .read_until(b'\n', &mut self.buf)?;
        ensure!(self.buf.len() < max, "oversized holder log record");
        if self.buf.last() != Some(&b'\n') {
            return Ok(None);
        }
        let n = self.buf.len();
        let result = parse_record(&self.buf);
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

fn parse_record(line: &[u8]) -> Result<(u64, Body)> {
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
        len.min(MAX_RECORD_PAYLOAD)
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
            // Windows exit codes are a DWORD (NTSTATUS crash codes exceed i32::MAX); keep
            // their bit pattern, as Windows itself does when it reports them signed.
            let raw = fields.next().context("missing exit status")?;
            let n = match raw.parse::<i32>() {
                Ok(n) => n,
                Err(_) => raw.parse::<u32>()? as i32,
            };
            let incomplete_cleanup = match (fields.next(), fields.next(), fields.next()) {
                (Some("group"), Some("clean"), None) => false,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn admission_line_parses_v1_v2_and_busy() {
        assert_eq!(parse_admission_line("BUSY\n").unwrap(), None);
        let (ver, seq, end, id) = parse_admission_line("OK 2 4 128 100 1:2 200 3:4 200\n")
            .unwrap()
            .unwrap();
        assert_eq!(ver, Version::V2);
        assert_eq!(seq, 4);
        assert_eq!(end, 128);
        assert_eq!(id.holder, 100);
        assert_eq!(id.harness, 200);
        assert_eq!(id.pgid, 200);

        let (ver1, _, _, _) = parse_admission_line("OK 1 1 64 10 1:0 20 2:0 20\n")
            .unwrap()
            .unwrap();
        assert_eq!(ver1, Version::V1);

        assert!(parse_admission_line("OK 9 1 64 10 1:0 20 2:0 20\n").is_err());
    }

    #[test]
    fn encode_frames_matches_holder_protocol() {
        let i = encode_action_body(HolderAction::WriteLine("hello".into())).unwrap();
        assert_eq!(i, b"Ihello");
        assert!(encode_action_body(HolderAction::WriteLine("bad\nline".into())).is_err());

        let c = encode_action_body(HolderAction::Control(Control::CloseStdin)).unwrap();
        assert_eq!(c, b"C");

        let s = encode_action_body(HolderAction::Control(Control::Signal { signal: 15 })).unwrap();
        assert_eq!(s, vec![b'S', 15]);

        let t = encode_action_body(HolderAction::Control(Control::Stop)).unwrap();
        assert_eq!(t[0], b'T');
        assert_eq!(t.len(), 5);
        assert_eq!(
            u32::from_be_bytes(t[1..5].try_into().unwrap()),
            KILL_GRACE.as_millis() as u32
        );

        let d = encode_warm_deadline_body(1_700_000_000_000);
        assert_eq!(d[0], b'D');
        assert_eq!(
            u64::from_be_bytes(d[1..9].try_into().unwrap()),
            1_700_000_000_000
        );
    }

    #[test]
    fn reader_parses_records_and_waits_on_partial_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.log");
        let mut f = File::create(&path).unwrap();
        let start_payload = "100 1:2 200 3:4 200";
        writeln!(f, "1 start {}\t{}\t!", start_payload.len(), start_payload).unwrap();
        writeln!(f, "2 in 5\thello\t!").unwrap();
        writeln!(f, "3 out 5\tworld\t!").unwrap();
        writeln!(f, "4 err 3\terr\t!").unwrap();
        writeln!(f, "5 close 0\t\t!").unwrap();
        writeln!(f, "6 exit 18\tcode 0 group clean\t!").unwrap();
        // Partial tail without newline
        write!(f, "7 out 2\thi").unwrap();
        f.flush().unwrap();

        let mut reader = Reader::open(path).unwrap();
        assert!(matches!(
            reader.next_record().unwrap().unwrap().body,
            Body::Start(_)
        ));
        assert_eq!(
            reader.next_record().unwrap().unwrap().body,
            Body::Log(LogRecord::Input("hello".into()))
        );
        assert_eq!(
            reader.next_record().unwrap().unwrap().body,
            Body::Log(LogRecord::Stdout("world".into()))
        );
        assert_eq!(
            reader.next_record().unwrap().unwrap().body,
            Body::Log(LogRecord::Stderr("err".into()))
        );
        assert_eq!(
            reader.next_record().unwrap().unwrap().body,
            Body::Log(LogRecord::Control(Control::CloseStdin))
        );
        assert_eq!(
            reader.next_record().unwrap().unwrap().body,
            Body::Log(LogRecord::Exit(Exit {
                code: Some(0),
                signal: None,
                incomplete_cleanup: false,
            }))
        );
        // Partial tail returns Ok(None)
        assert!(reader.next_record().unwrap().is_none());
        assert_eq!(reader.seq, 6);
    }

    #[test]
    fn windows_ntstatus_exit_code_parses() {
        let (_, body) = parse_record(b"7 exit 27\tcode 3221225786 group clean\t!\n").unwrap();
        match body {
            Body::Log(LogRecord::Exit(exit)) => assert_eq!(exit.code, Some(0xC000_013Au32 as i32)),
            other => panic!("expected exit record, got {other:?}"),
        }
    }

    #[test]
    fn pipe_name_is_deterministic() {
        let p = Path::new("/tmp/test-run.log");
        let name = pipe_name_for_log(p);
        assert!(name.starts_with(r"\\.\pipe\meridian-hold-"));
        assert_eq!(name.len(), r"\\.\pipe\meridian-hold-".len() + 32);
        assert_eq!(name, pipe_name_for_log(p));
    }
}
