//! A TUI's stream of events, on its way from the server. Each event keeps its place. One in which the person would be asked what
//! Meridian declines is left out, and what they are to see of Meridian's comes between two others.

use super::Link;
use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming};
use meridian_engine::adapter::opencode_tui::Heard;
use std::convert::Infallible;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use tokio::sync::mpsc::{Receiver, channel, unbounded_channel};
use tokio::task::spawn_local;

/// What the TUI has not taken yet. The server waits then, as it would without this program.
const AHEAD: usize = 16;

pub struct Events(Receiver<Bytes>);

impl Body for Events {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let next = self.0.poll_recv(context);
        next.map(|it| it.map(|bytes| Ok(Frame::data(bytes))))
    }
}

impl Link {
    pub(super) fn follow(self: &Rc<Self>, mut from: Incoming) -> Events {
        let (to, events) = channel(AHEAD);
        let (way, mut own) = unbounded_channel();
        let number = self.client.link(way);
        let link = self.clone();
        spawn_local(async move {
            let mut rest = Vec::new();
            let mut is_first = true;
            loop {
                let passes = tokio::select! {
                    // The TUI is gone.
                    () = to.closed() => break,
                    own = own.recv() => match own {
                        Some(own) => own,
                        None => break,
                    },
                    frame = from.frame() => match frame {
                        Some(Ok(frame)) => {
                            let Ok(data) = frame.into_data() else { continue };
                            link.look_at(number, &mut rest, &data)
                        }
                        _ => break,
                    },
                };
                if passes.is_empty() {
                    continue;
                }
                if to.send(passes).await.is_err() {
                    break;
                }
                // From its first event on the server leaves nothing out.
                if std::mem::take(&mut is_first) {
                    spawn_local(link.clone().catch_up(number));
                }
            }
            link.client.unlink(number);
        });
        Events(events)
    }

    /// Returns what goes on to the TUI: all events that are whole now, but for those that are declined.
    fn look_at(&self, number: u64, rest: &mut Vec<u8>, data: &[u8]) -> Bytes {
        // An end may lie across two pieces.
        let mut searched = rest.len().saturating_sub(3);
        rest.extend_from_slice(data);
        let mut passes = Vec::new();
        let mut begin = 0;
        while let Some(end) = end_of_event(rest, searched) {
            let event = &rest[begin..end];
            if self.may_pass_on(number, event) {
                passes.extend_from_slice(event);
            }
            (begin, searched) = (end, end);
        }
        rest.drain(..begin);
        passes.into()
    }

    fn may_pass_on(&self, number: u64, event: &[u8]) -> bool {
        let text = String::from_utf8_lossy(event);
        let Some(data) = text.lines().find_map(|it| it.strip_prefix("data:")) else {
            return true;
        };
        match self.client.on_event(number, data) {
            Heard::Nothing => true,
            Heard::Active(event) => {
                self.log_active(event);
                true
            }
            Heard::Decline(ask) => {
                self.client.decline(number, ask);
                false
            }
        }
    }

    async fn catch_up(self: Rc<Self>, number: u64) {
        for event in self.client.catch_up(number).await {
            self.log_active(event);
        }
    }
}

/// An empty line ends one. Returns where the next begins.
fn end_of_event(events: &[u8], from: usize) -> Option<usize> {
    let ends = events[from..].iter().enumerate();
    let mut ends = ends.filter(|(_, byte)| **byte == b'\n');
    ends.find_map(|(at, _)| {
        let next = from + at + 1;
        let is_empty = |line: &[u8]| events[next..].starts_with(line);
        (is_empty(b"\n").then_some(next + 1)).or(is_empty(b"\r\n").then_some(next + 2))
    })
}
