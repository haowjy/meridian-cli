use std::fs::File;
use std::io::{self, PipeWriter, Write};
use std::ops::Range;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::FileExt;
use std::{thread, time::Duration};

pub const CAP: usize = 1 << 20;
pub struct Log {
    file: File,
    pub end: u64,
    pub seq: u64,
}

impl Log {
    pub fn new(file: File) -> io::Result<Self> {
        let end = file.metadata()?.len();
        let mut log = Self { file, end, seq: 0 };
        if end != 0 {
            let mut last = [0];
            log.file.read_exact_at(&mut last, end - 1)?;
            if last != *b"\n" {
                // Never turn a torn but otherwise parseable record into evidence.
                log.write(b"?\n");
            }
        }
        Ok(log)
    }

    fn write(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            match self.file.write(bytes) {
                Ok(n) if n > 0 => {
                    self.end += n as u64;
                    bytes = &bytes[n..];
                }
                _ => thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    pub fn record(&mut self, kind: &str, len: u64, data: &[u8]) {
        self.seq += 1;
        self.write(format!("{} {kind} {len}\t", self.seq).as_bytes());
        self.write(data);
        self.write(b"\t!\n");
    }
    pub fn event(&mut self, kind: &str, data: &[u8]) {
        self.record(kind, data.len() as u64, data);
    }
    pub fn sync(&self) {
        while self.file.sync_all().is_err() {
            thread::sleep(Duration::from_millis(100));
        }
    }
}

enum Cursor {
    Header(u64),
    Payload(Range<u64>),
}

// The log itself is the stdin queue. A wedged stdin cannot hold admission
// hostage or turn a stream of complete frames into an unbounded RAM queue.
pub struct Input {
    pipe: Option<PipeWriter>,
    cursor: Option<Cursor>,
    tail: u64,
    closing: bool,
}
impl Input {
    pub fn new(pipe: PipeWriter) -> Self {
        Self {
            pipe: Some(pipe),
            cursor: None,
            tail: 0,
            closing: false,
        }
    }
    pub fn open(&self) -> bool {
        self.pipe.is_some() && !self.closing
    }
    pub fn enqueue(&mut self, log: &mut Log, data: &[u8]) {
        self.cursor.get_or_insert(Cursor::Header(log.end));
        log.event("in", data);
        self.tail = log.end;
    }
    pub fn close(&mut self) {
        self.closing = true;
        if self.cursor.is_none() {
            self.pipe.take();
        }
    }
    pub fn pending_fd(&self) -> RawFd {
        self.pipe
            .as_ref()
            .filter(|_| self.cursor.is_some())
            .map_or(-1, AsRawFd::as_raw_fd)
    }
    fn advance(&mut self, next: u64) {
        self.cursor = (next < self.tail).then_some(Cursor::Header(next));
        if self.closing && self.cursor.is_none() {
            self.pipe.take();
        }
    }
    pub fn pump(&mut self, log: &Log) -> io::Result<()> {
        if let Some(Cursor::Header(at)) = self.cursor {
            let mut buf = [0; 64];
            let n = (log.end - at).min(buf.len() as u64) as usize;
            log.file.read_exact_at(&mut buf[..n], at)?;
            let sep = buf[..n]
                .iter()
                .position(|&b| b == b'\t')
                .ok_or_else(|| io::Error::other("lost spool header"))?;
            let header = str::from_utf8(&buf[..sep]).map_err(io::Error::other)?;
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
                return Ok(());
            }
            self.cursor = Some(Cursor::Payload(start..start + len + 1));
        }
        let Some(Cursor::Payload(span)) = self.cursor.as_mut() else {
            return Ok(());
        };
        let mut buf = [0; 16384];
        let left = span.end - span.start;
        let n = left.min(buf.len() as u64) as usize;
        log.file.read_exact_at(&mut buf[..n], span.start)?;
        if left == n as u64 {
            buf[n - 1] = b'\n';
        }
        match self.pipe.as_mut().unwrap().write(&buf[..n]) {
            Ok(n) => {
                span.start += n as u64;
                if span.start == span.end {
                    let next = span.end + 2;
                    self.advance(next);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                self.pipe.take();
                self.cursor = None;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
}
