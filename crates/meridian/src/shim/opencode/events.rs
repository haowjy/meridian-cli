//! OpenCode's stream of events. **One is Meridian's own**, from before the first TUI is let in until the server ends: it is
//! read as it comes, whatever the TUIs do.

use super::Link;
use super::server::other;
use crate::shim::proxy::ASK_LIMIT;
use http_body_util::BodyExt;
use hyper::body::{Bytes, Incoming};
use std::io;
use std::rc::Rc;
use std::time::Duration;
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

/// Before the stream that has broken off is opened again.
const OPEN_AGAIN: Duration = Duration::from_millis(250);

struct Stream {
    from: Incoming,
    /// The beginning of an event.
    rest: Vec<u8>,
}

impl Stream {
    fn new(from: Incoming) -> Self {
        let rest = Vec::new();
        Self { from, rest }
    }

    /// The next events that are whole. None once it has ended or broken off. Whoever drops this before it is done loses nothing.
    async fn next(&mut self) -> Option<Bytes> {
        loop {
            let Ok(data) = self.from.frame().await?.ok()?.into_data() else {
                continue;
            };
            // An end may lie across two pieces.
            let searched = self.rest.len().saturating_sub(3);
            self.rest.extend_from_slice(&data);
            if let Some(end) = end_of_events(&self.rest, searched) {
                return Some(self.rest.drain(..end).collect());
            }
        }
    }
}

impl Link {
    /// Opens Meridian's own, and keeps it open. It is known what runs once this returns.
    pub async fn listen(self: &Rc<Self>) -> io::Result<()> {
        let mut stream = self.open().await?;
        let link = self.clone();
        spawn_local(async move {
            loop {
                while let Some(events) = stream.next().await {
                    link.hear(&events);
                }
                link.log_what_runs(link.client.missed());
                stream = loop {
                    sleep(OPEN_AGAIN).await;
                    if let Ok(stream) = link.open().await {
                        break stream;
                    }
                };
            }
        });
        Ok(())
    }

    async fn open(self: &Rc<Self>) -> io::Result<Stream> {
        let opened = async {
            let mut stream = Stream::new(self.server.events().await?);
            // From its first event on the server leaves nothing out.
            let first = stream.next().await;
            let first = first.ok_or_else(|| io::Error::other("OpenCode tells of no events"))?;
            self.log_what_runs(self.client.look_at_what_runs().await?);
            self.hear(&first);
            Ok(stream)
        };
        timeout(ASK_LIMIT, opened).await.map_err(other)?
    }

    fn hear(self: &Rc<Self>, events: &[u8]) {
        let events = String::from_utf8_lossy(events);
        for event in events.lines().filter_map(|it| it.strip_prefix("data:")) {
            self.allow_our_tool(event);
            self.log_what_runs(self.client.on_event(event));
        }
    }
}

/// Where the last whole one ends. An empty line ends one.
fn end_of_events(events: &[u8], from: usize) -> Option<usize> {
    let mut ends = (from..events.len()).rev();
    ends.find(|end| {
        let line = &events[..=*end];
        line.ends_with(b"\n\n") || line.ends_with(b"\n\r\n")
    })
    .map(|end| end + 1)
}
