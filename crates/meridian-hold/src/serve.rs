use crate::{
    log::{CAP, Input, Log},
    platform::{self, Harness, PollFd},
};
use std::io::{self, Read, Write};
use std::os::{
    fd::AsRawFd,
    unix::net::{UnixListener, UnixStream},
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct Lines {
    prefix: Vec<u8>,
    len: u64,
    eof: bool,
}
impl Lines {
    fn read(
        &mut self,
        pipe: &mut impl Read,
        max: usize,
        kind: &str,
        log: &mut Log,
    ) -> io::Result<usize> {
        let mut buf = [0; 16384];
        let limit = max.min(buf.len());
        let n = pipe.read(&mut buf[..limit])?;
        self.eof = n == 0;
        for part in buf[..n].split_inclusive(|&b| b == b'\n') {
            let bytes = part.strip_suffix(b"\n").unwrap_or(part);
            self.len += bytes.len() as u64;
            self.prefix
                .extend_from_slice(&bytes[..bytes.len().min(CAP - self.prefix.len())]);
            if bytes.len() != part.len() {
                log.record(kind, self.len, &self.prefix)?;
                self.len = 0;
                self.prefix.clear();
            }
        }
        Ok(n)
    }
    fn drain_harness(
        &mut self,
        pipe: &mut (impl Read + AsRawFd),
        kind: &str,
        log: &mut Log,
    ) -> io::Result<()> {
        // A descendant can keep writing forever: only bytes already queued at
        // exit can belong to the harness, and waiting for EOF can deadlock.
        let mut n = platform::queued(pipe.as_raw_fd())?;
        while n > 0 {
            let count = self.read(pipe, n, kind, log)?;
            if count == 0 {
                break;
            }
            n -= count;
        }
        Ok(())
    }
}

struct Writer {
    sock: UnixStream,
    requested_stop: bool,
    header: [u8; 4],
    body: Vec<u8>,
    pos: usize,
}
enum Received {
    Partial,
    Eof,
    Frame(Vec<u8>),
}
impl Writer {
    fn receive(&mut self) -> io::Result<Received> {
        let buf = if self.body.is_empty() {
            &mut self.header[self.pos..]
        } else {
            &mut self.body[self.pos..]
        };
        match self.sock.read(buf) {
            Ok(0) => Ok(Received::Eof),
            Ok(n) => {
                self.pos += n;
                if self.body.is_empty() && self.pos == 4 {
                    let len = u32::from_be_bytes(self.header) as usize;
                    if !(1..=(16 << 20)).contains(&len) {
                        let _ = self.sock.write(b"ERR length\n");
                        return Ok(Received::Eof);
                    }
                    self.body.resize(len, 0);
                    self.pos = 0;
                } else if !self.body.is_empty() && self.pos == self.body.len() {
                    self.pos = 0;
                    return Ok(Received::Frame(std::mem::take(&mut self.body)));
                }
                Ok(Received::Partial)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(Received::Partial)
            }
            Err(e) => Err(e),
        }
    }
    fn refuse(&mut self, reason: &[u8]) -> bool {
        self.sock.write(reason).ok() == Some(reason.len())
    }
}
fn accept(
    listener: &UnixListener,
    busy: bool,
    facts: &str,
    log: &Log,
) -> io::Result<Option<Writer>> {
    let (mut sock, _) = listener.accept()?;
    sock.set_nonblocking(true)?;
    if busy {
        let _ = sock.write(b"BUSY\n");
        return Ok(None);
    }
    let msg = format!("OK 2 {} {} {facts}\n", log.seq, log.end);
    if sock.write(msg.as_bytes()).ok() != Some(msg.len()) {
        return Ok(None);
    }
    Ok(Some(Writer {
        sock,
        requested_stop: false,
        header: [0; 4],
        body: Vec::new(),
        pos: 0,
    }))
}

fn close_stdin(input: &mut Input, log: &mut Log) -> io::Result<()> {
    if input.open() {
        log.event("close", b"")?;
        input.close();
    }
    Ok(())
}

pub fn run(
    socket: &mut platform::Socket,
    child: Harness,
    facts: &str,
    log: &mut Log,
) -> io::Result<()> {
    let (mut out, mut err) = (Lines::default(), Lines::default());
    let mut writer: Option<Writer> = None;
    let Harness {
        group,
        input,
        out: mut stdout,
        err: mut stderr,
    } = child;
    let mut input = Input::new(input);
    let mut kill_at = None;
    let mut cache_deadline_ms: Option<u64> = None;
    let mut check_path = Instant::now();
    loop {
        if let Some(status) = group.exited()? {
            out.drain_harness(&mut stdout, "out", log)?;
            err.drain_harness(&mut stderr, "err", log)?;
            let outcome = match group.finish() {
                Ok(true) => "clean",
                Ok(false) => "left",
                Err(e) => {
                    eprintln!("group cleanup: {e}");
                    "left"
                }
            };
            log.event("exit", format!("{status} group {outcome}").as_bytes())?;
            return Ok(());
        }
        if kill_at.is_some_and(|deadline| Instant::now() >= deadline) {
            if let Err(e) = group.signal(9) {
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
            close_stdin(&mut input, log)?;
        }
        if Instant::now() >= check_path {
            if let Err(err) = socket.refresh() {
                eprintln!("refresh holder socket: {err}");
            }
            check_path = Instant::now() + Duration::from_secs(1);
        }
        let mut fds = [
            PollFd::read(socket.listener.as_raw_fd()),
            PollFd::read(if out.eof { -1 } else { stdout.as_raw_fd() }),
            PollFd::read(if err.eof { -1 } else { stderr.as_raw_fd() }),
            PollFd::read(writer.as_ref().map_or(-1, |w| w.sock.as_raw_fd())),
            PollFd::write(input.pending_fd()),
        ];
        platform::wait(&mut fds)?;
        if fds[0].ready() {
            match accept(&socket.listener, writer.is_some(), facts, log) {
                Ok(Some(w)) => writer = Some(w),
                Err(e)
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::Interrupted
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    return Err(e);
                }
                _ => (),
            }
        }
        if fds[1].ready() {
            out.read(&mut stdout, usize::MAX, "out", log)?;
        }
        if fds[2].ready() {
            err.read(&mut stderr, usize::MAX, "err", log)?;
        }
        if fds[3].ready() {
            let w = writer.as_mut().unwrap();
            match w.receive() {
                Ok(Received::Partial) => (),
                Ok(Received::Eof) | Err(_) => writer = None,
                Ok(Received::Frame(frame)) => {
                    let data = &frame[1..];
                    let failure = match frame[0] {
                        b'I' if !data.contains(&b'\n') && input.open() => {
                            input.enqueue(log, data)?;
                            None
                        }
                        b'C' if data.is_empty() => {
                            cache_deadline_ms = None;
                            close_stdin(&mut input, log)?;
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
                            group
                                .signal(data[0])
                                .err()
                                .map(|_| b"ERR signal\n".as_slice())
                        }
                        b'T' if let Ok(bytes) = data.try_into() => {
                            let grace = Duration::from_millis(u32::from_be_bytes(bytes).into());
                            log.event("stop", b"")?;
                            match group.signal(15) {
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
                        writer = None
                    }
                }
            }
        }
        if fds[4].ready() {
            input.pump(log)?;
        }
    }
}
