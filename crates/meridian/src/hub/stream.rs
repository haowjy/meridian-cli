//! A machine's circuits, on its connection to the hub. [`Line`] belongs to whoever has the connection, and passes on
//! what comes and what is to be sent. [`Circuits`] is for everyone else: it opens circuits and accepts them. Each is
//! then a [`Stream`], whose bytes the hub can read and change: only `peer.rs` makes a connection to a machine of it.

use super::circuit::Ends;
use super::frame::{CircuitEnd, HubFrame, MachineFrame, decode_data};
use super::socket::{Data, Ended, Outbox, Received};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Notify;

struct Shared {
    ends: RefCell<Ends>,
    outbox: Rc<Outbox>,
    /// A circuit's reader and its writer, by its number.
    waiting: RefCell<BTreeMap<u32, [Option<Waker>; 2]>>,
    arrived: Notify,
}

const READER: usize = 0;
const WRITER: usize = 1;

impl Shared {
    /// See to it that everyone goes on who can.
    fn settle(&self) {
        let woken = self.ends.borrow_mut().take_woken();
        let mut waiting = self.waiting.borrow_mut();
        let woken = woken.iter().filter_map(|number| waiting.remove(number));
        woken.flatten().flatten().for_each(Waker::wake);
    }

    fn wait(&self, number: u32, who: usize, context: &Context<'_>) {
        let mut waiting = self.waiting.borrow_mut();
        waiting.entry(number).or_default()[who] = Some(context.waker().clone());
    }
}

/// The circuits of one connection to the hub. They all end with it.
pub struct Line(Rc<Shared>);

impl Line {
    /// Tells the hub, over the connection that this outbox is for, that this machine takes circuits.
    pub fn new(outbox: Rc<Outbox>) -> Self {
        outbox.say(&MachineFrame::Circuits);
        Self(Rc::new(Shared {
            ends: RefCell::default(),
            outbox,
            waiting: RefCell::default(),
            arrived: Notify::new(),
        }))
    }

    pub fn circuits(&self) -> Circuits {
        Circuits(self.0.clone())
    }

    /// What came from the hub. A frame that isn't about circuits is returned.
    pub fn take(&self, received: Received<HubFrame>) -> Result<Option<HubFrame>, Ended> {
        let mut ends = self.0.ends.borrow_mut();
        let taken = match received {
            Received::Frame(frame) => ends.take(frame),
            Received::Data(message) => match decode_data(&message) {
                Some((number, bytes)) => ends.data(number, bytes).map(|()| None),
                None => return Err(Ended::BadFrame),
            },
        };
        let other = taken.map_err(|_| Ended::BadFrame)?;
        drop(ends);
        if other.is_none() {
            self.0.settle();
            self.0.arrived.notify_one();
            self.0.outbox.wake();
        }
        Ok(other)
    }

    /// The next thing to send, for [`Sender::work`](super::socket::Sender::work).
    pub fn next(&self) -> Option<Data> {
        let next = self.0.ends.borrow_mut().next_message()?;
        self.0.settle();
        Some(next.into())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.0.ends.borrow_mut().end_all();
        self.0.settle();
        self.0.arrived.notify_one();
    }
}

#[derive(Clone)]
pub struct Circuits(Rc<Shared>);

impl Circuits {
    /// Whether the hub has said that it knows circuits. An older one never does.
    pub fn is_ready(&self) -> bool {
        self.0.ends.borrow().is_ready()
    }

    /// Can be written at once: a refusal comes later, from reading and writing.
    pub fn open(&self, to: &str) -> Result<Stream, CircuitEnd> {
        let number = self.0.ends.borrow_mut().open(to)?;
        self.0.outbox.wake();
        Ok(Stream {
            shared: self.0.clone(),
            number,
            ending: CircuitEnd::Done,
        })
    }

    /// The next one that another machine opens. `None` once the connection to the hub is gone. Only one caller may wait
    /// for it.
    pub async fn accept(&self) -> Option<Incoming> {
        loop {
            let next = self.0.ends.borrow_mut().accept();
            if let Some((number, from)) = next {
                let stream = Stream {
                    shared: self.0.clone(),
                    number,
                    ending: CircuitEnd::Refused,
                };
                return Some(Incoming { from, stream });
            }
            if self.0.ends.borrow().is_over() {
                return None;
            }
            self.0.arrived.notified().await;
        }
    }
}

/// A circuit that another machine has opened. Dropped, it is refused.
pub struct Incoming {
    from: String,
    stream: Stream,
}

impl Incoming {
    /// The ID of the machine that opened it, as the hub says. It only tells which key to require.
    pub fn from(&self) -> &str {
        &self.from
    }

    pub fn accept(mut self) -> Stream {
        self.stream.ending = CircuitEnd::Done;
        self.stream
    }
}

/// The bytes of one circuit. Dropped, it is closed, after what was written has been sent. There is no closing
/// of one direction: `shutdown` does nothing.
pub struct Stream {
    shared: Rc<Shared>,
    number: u32,
    ending: CircuitEnd,
}

impl CircuitEnd {
    /// Why reading or writing failed, if it was this.
    pub fn of(problem: &io::Error) -> Option<Self> {
        problem.get_ref()?.downcast_ref().copied()
    }
}

impl From<CircuitEnd> for io::Error {
    fn from(end: CircuitEnd) -> Self {
        let kind = match end {
            CircuitEnd::Done => io::ErrorKind::BrokenPipe,
            CircuitEnd::Refused => io::ErrorKind::ConnectionRefused,
            CircuitEnd::Offline | CircuitEnd::UnknownMachine => io::ErrorKind::NotConnected,
            CircuitEnd::SlowSubscriber => io::ErrorKind::TimedOut,
            _ => io::ErrorKind::ConnectionAborted,
        };
        Self::new(kind, end)
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buffer.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let room = buffer.initialize_unfilled();
        let read = self.shared.ends.borrow_mut().read(self.number, room)?;
        let Some(read) = read else {
            self.shared.wait(self.number, READER, context);
            return Poll::Pending;
        };
        buffer.advance(read);
        self.shared.outbox.wake();
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_vectored(context, &[IoSlice::new(bytes)])
    }

    /// All of them: when TLS fails it tries only once to say why, after whatever it hadn't written yet.
    fn poll_write_vectored(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        parts: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let mut ends = self.shared.ends.borrow_mut();
        let mut written = 0;
        for part in parts.iter().filter(|part| !part.is_empty()) {
            let taken = match ends.write(self.number, part) {
                Err(over) if written == 0 => return Poll::Ready(Err(over.into())),
                taken => taken.unwrap_or(0),
            };
            written += taken;
            if taken < part.len() {
                break;
            }
        }
        if written == 0 && parts.iter().any(|part| !part.is_empty()) {
            self.shared.wait(self.number, WRITER, context);
            return Poll::Pending;
        }
        self.shared.outbox.wake();
        Poll::Ready(Ok(written))
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let (shared, number) = (&self.shared, self.number);
        shared.ends.borrow_mut().leave(number, self.ending);
        shared.waiting.borrow_mut().remove(&number);
        shared.outbox.wake();
    }
}
