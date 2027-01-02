//! `attach`: how a thread stands, then every line of its log as it comes.

use super::control::may_control;
use super::describe::Reader;
use super::permissions::{Attending, is_kept_from};
use super::requests::Asked;
use super::room::{Rest, Room};
use super::thread::{LogReader, PIECE, Thread};
use super::{Daemon, Shared};
use crate::transport::Connection;
use crate::wire::{ClientResponse, Cursor, Status};
use serde::de::IgnoredAny;
use serde_json::Value;
use std::io;
use std::time::Instant;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::yield_now;

impl Daemon {
    pub async fn attach<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        asked: &mut Asked,
        handle: &str,
        after: Option<Cursor>,
        can_answer: bool,
        connection: &mut Connection<S>,
    ) -> io::Result<()> {
        let thread = self.thread(handle)?;
        let mut attending = can_answer.then(|| Attending::new(&thread));
        // First: to read a long log may take longer than whoever attaches again has.
        if let Some(attending) = &mut attending {
            self.attend(asked, attending);
        }
        self.caught_up(asked, handle).await?;
        self.permit(asked)?;
        may_control(&asked.caller, &thread.borrow())?;
        self.follow(asked, &thread, after, attending, connection)
            .await
    }

    /// The thread as of a line, then every line after it, and the thread again whenever it changes.
    async fn follow<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        asked: &mut Asked,
        thread: &Shared,
        after: Option<Cursor>,
        mut attending: Option<Attending>,
        connection: &mut Connection<S>,
    ) -> io::Result<()> {
        let changed = thread.borrow().changed.clone();
        // What others may do here is in `[hub]`.
        let mut hub_changes = self.subscribe_hub();
        let mut offset = match after {
            Some(_) => 0,
            None => thread.borrow().state.process.read.offset,
        };
        let mut shown = None;
        let mut at = after;
        let mut piece_began = Instant::now();
        let thread_now = |asked: &Asked, state| {
            let mut response = ClientResponse::Thread(state);
            self.name_for(asked, &mut response);
            response
        };
        loop {
            self.admit(asked)?;
            // The settings may allow it only now, or not any more.
            if let Some(attending) = &mut attending {
                self.attend(asked, attending);
            }
            let change = changed.notified();
            // Taken before the lines are read, so they always reach at least as far as it says.
            let (now, latest) = {
                let thread = thread.borrow();
                (summary(&thread), thread.cursor())
            };
            let last = at.get_or_insert(latest);
            let mut state = match shown.as_ref() == Some(&now) {
                true => None,
                false => Some(self.describe(thread, None, Reader::Caller(&asked.caller))?),
            };
            if shown.is_none()
                && let Some(state) = state.take()
            {
                connection.send(&thread_now(asked, state)).await?;
            }
            shown = Some(now);
            loop {
                let path = thread.borrow().process_file(last.proc_num, "log");
                match LogReader::open(&path, offset) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    log => {
                        let mut log = log?;
                        while let Some(line) = log.next()? {
                            let is_long = line.len() > Room::LINE;
                            let Ok(mut line) = serde_json::from_slice::<Value>(line) else {
                                continue;
                            };
                            let number = line["line"].as_u64().unwrap_or(0);
                            if number > last.line {
                                last.line = number;
                                if is_kept_from(asked, &line) {
                                    continue;
                                }
                                let proc_num = last.proc_num;
                                if is_long {
                                    let rest = Rest::of(&asked.caller);
                                    Room::new(Room::LINE, rest).fit_line(&mut line, &path);
                                }
                                let line = ClientResponse::Line { proc_num, line };
                                connection.send(&line).await?;
                            }
                            if piece_began.elapsed() > PIECE {
                                yield_now().await;
                                piece_began = Instant::now();
                            }
                        }
                        offset = log.offset;
                    }
                }
                if last.proc_num >= latest.proc_num {
                    break;
                }
                // A later process means that this one's log is complete.
                *last = Cursor {
                    proc_num: last.proc_num + 1,
                    line: 0,
                };
                offset = 0;
            }
            if let Some(state) = state {
                connection.send(&thread_now(asked, state)).await?;
            }
            tokio::select! {
                () = change => {}
                Ok(()) = hub_changes.changed() => {}
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            }
        }
    }
}

/// What a watcher is told of when it changes. The lines say the rest.
fn summary(thread: &Thread) -> (Option<String>, Status, bool) {
    let latest = thread.state.assignments.last();
    let ended = thread.state.process.ended.is_some();
    (latest.map(|it| it.id.clone()), thread.status(latest), ended)
}
