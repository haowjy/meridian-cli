use std::fs::File;
use std::io;
#[cfg(unix)]
use std::io::Write;
use std::ops::Range;
#[cfg(unix)]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::fs::FileExt as _;
#[cfg(windows)]
use std::os::windows::fs::FileExt as _;
use std::{thread, time::Duration};

pub const CAP: usize = 1 << 20;

pub struct Log {
    file: File,
    pub end: u64,
    pub seq: u64,
}

fn retry_transient<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match op() {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::StorageFull
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::WouldBlock
                ) =>
            {
                thread::sleep(Duration::from_millis(100))
            }
            result => return result,
        }
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    file.read_exact_at(buf, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "reading holder log",
            ));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

impl Log {
    pub fn new(file: File) -> io::Result<Self> {
        let end = file.metadata()?.len();
        let mut log = Self { file, end, seq: 0 };
        if end != 0 {
            let mut last = [0];
            read_exact_at(&log.file, &mut last, end - 1)?;
            if last != *b"\n" {
                // Never turn a torn but otherwise parseable record into evidence.
                log.write(b"?\n")?;
            }
        }
        Ok(log)
    }

    pub fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        read_exact_at(&self.file, buf, offset)
    }

    fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            #[cfg(unix)]
            let n = retry_transient(|| self.file.write(bytes))
                .map_err(|e| io::Error::other(format!("writing holder log: {e}")))?;
            // Windows synchronous FileExt::seek_read updates the file pointer, so write
            // explicitly at `self.end` rather than relying on the current file offset.
            #[cfg(windows)]
            let n = retry_transient(|| self.file.seek_write(bytes, self.end))
                .map_err(|e| io::Error::other(format!("writing holder log: {e}")))?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "writing holder log",
                ));
            }
            self.end += n as u64;
            bytes = &bytes[n..];
        }
        Ok(())
    }

    pub fn record(&mut self, kind: &str, len: u64, data: &[u8]) -> io::Result<()> {
        self.seq += 1;
        self.write(format!("{} {kind} {len}\t", self.seq).as_bytes())?;
        self.write(data)?;
        self.write(b"\t!\n")
    }
    pub fn event(&mut self, kind: &str, data: &[u8]) -> io::Result<()> {
        self.record(kind, data.len() as u64, data)
    }
    pub fn sync(&self) -> io::Result<()> {
        retry_transient(|| self.file.sync_all())
    }
}

#[derive(Default)]
pub struct Lines {
    prefix: Vec<u8>,
    len: u64,
    pub eof: bool,
}

impl Lines {
    pub fn push_bytes(&mut self, bytes: &[u8], kind: &str, log: &mut Log) -> io::Result<()> {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let line = part.strip_suffix(b"\n").unwrap_or(part);
            self.len += line.len() as u64;
            self.prefix
                .extend_from_slice(&line[..line.len().min(CAP - self.prefix.len())]);
            if line.len() != part.len() {
                log.record(kind, self.len, &self.prefix)?;
                self.len = 0;
                self.prefix.clear();
            }
        }
        Ok(())
    }
}

enum Cursor {
    Header(u64),
    Payload(Range<u64>),
}

// The log itself is the stdin queue. A wedged stdin cannot hold admission
// hostage or turn a stream of complete frames into an unbounded RAM queue.
#[derive(Default)]
pub struct Spool {
    cursor: Option<Cursor>,
    tail: u64,
    closing: bool,
}

impl Spool {
    pub fn is_closing(&self) -> bool {
        self.closing
    }

    pub fn has_pending(&self) -> bool {
        self.cursor.is_some()
    }

    pub fn should_close_pipe(&self) -> bool {
        self.closing && self.cursor.is_none()
    }

    pub fn enqueue(&mut self, log: &mut Log, data: &[u8]) -> io::Result<()> {
        self.cursor.get_or_insert(Cursor::Header(log.end));
        log.event("in", data)?;
        self.tail = log.end;
        Ok(())
    }

    pub fn mark_closing(&mut self) {
        self.closing = true;
    }

    pub fn clear(&mut self) {
        self.cursor = None;
    }

    fn advance(&mut self, next: u64) {
        self.cursor = (next < self.tail).then_some(Cursor::Header(next));
    }

    /// Fill `buf` with the next chunk of stdin bytes to write (including the trailing `\n`).
    /// Returns `Ok(None)` when no payload is currently queued (or after skipping a non-`in` record
    /// when `skip_all` is false).
    pub fn next_chunk(&mut self, log: &Log, buf: &mut [u8]) -> io::Result<Option<usize>> {
        while let Some(Cursor::Header(at)) = self.cursor {
            let mut hdr = [0; 64];
            let n = (log.end - at).min(hdr.len() as u64) as usize;
            log.read_exact_at(&mut hdr[..n], at)?;
            let sep = hdr[..n]
                .iter()
                .position(|&b| b == b'\t')
                .ok_or_else(|| io::Error::other("lost spool header"))?;
            let header = str::from_utf8(&hdr[..sep]).map_err(io::Error::other)?;
            let mut words = header.split(' ').skip(1);
            let kind = words.next().unwrap_or_default();
            let len: u64 = words
                .next()
                .unwrap_or_default()
                .parse()
                .map_err(io::Error::other)?;
            let start = at + sep as u64 + 1;
            if kind != "in" {
                self.advance(start + len.min(CAP as u64) + 3);
                continue;
            }
            self.cursor = Some(Cursor::Payload(start..start + len + 1));
        }
        let Some(Cursor::Payload(span)) = self.cursor.as_ref() else {
            return Ok(None);
        };
        let left = span.end - span.start;
        let n = left.min(buf.len() as u64) as usize;
        log.read_exact_at(&mut buf[..n], span.start)?;
        if left == n as u64 {
            buf[n - 1] = b'\n';
        }
        Ok(Some(n))
    }

    pub fn consume(&mut self, n: usize) {
        if let Some(Cursor::Payload(span)) = self.cursor.as_mut() {
            span.start += n as u64;
            if span.start == span.end {
                let next = span.end + 2;
                self.advance(next);
            }
        }
    }
}

#[cfg(unix)]
pub struct Input {
    pipe: Option<io::PipeWriter>,
    spool: Spool,
}

#[cfg(unix)]
impl Input {
    pub fn new(pipe: io::PipeWriter) -> Self {
        Self {
            pipe: Some(pipe),
            spool: Spool::default(),
        }
    }
    pub fn open(&self) -> bool {
        self.pipe.is_some() && !self.spool.is_closing()
    }
    pub fn enqueue(&mut self, log: &mut Log, data: &[u8]) -> io::Result<()> {
        self.spool.enqueue(log, data)
    }
    pub fn close(&mut self) {
        self.spool.mark_closing();
        if self.spool.should_close_pipe() {
            self.pipe.take();
        }
    }
    pub fn pending_fd(&self) -> RawFd {
        self.pipe
            .as_ref()
            .filter(|_| self.spool.has_pending())
            .map_or(-1, AsRawFd::as_raw_fd)
    }
    pub fn pump(&mut self, log: &Log) -> io::Result<()> {
        let mut buf = [0; 16384];
        let Some(n) = self.spool.next_chunk(log, &mut buf)? else {
            if self.spool.should_close_pipe() {
                self.pipe.take();
            }
            return Ok(());
        };
        match self.pipe.as_mut().unwrap().write(&buf[..n]) {
            Ok(written) => {
                self.spool.consume(written);
                if self.spool.should_close_pipe() {
                    self.pipe.take();
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                self.pipe.take();
                self.spool.clear();
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
}
