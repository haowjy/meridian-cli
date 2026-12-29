//! How all that runs in a server of ours is ended, before the server is.
//!
//! OpenCode marks a session on the disk while it runs, and only an execution that ends or is interrupted takes the mark away.
//! One that ends with its server keeps it, and the background service, which a bare `opencode` starts, then runs it on.
//!
//! Whoever has the server sends the requests in their order and gives each reply back. The jobs come first, since each
//! cancelled one would otherwise tell its session, which runs again for that. As replies come in that order too, what is asked
//! last is how things stand after the stop.

use super::{encoded, is_running, jobs_path};
use crate::contract::{HttpRequest, text};
use serde_json::Value;
use std::collections::BTreeSet;

/// For all of it. With the grace that the host gives the process, it has to be less than what the host allows for an end:
/// Meridian's daemon 30 s. It takes milliseconds, unless OpenCode hangs.
pub const REST_LIMIT_MS: u64 = 10_000;

/// Before the ID of each request.
pub(super) const REST: &str = "rest:";
const JOBS: &str = "rest:jobs:";
const ACTIVE: &str = "rest:active";
const CANCEL: &str = "rest:cancel:";

/// What OpenCode said to a request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Said<'a> {
    /// It did it, or has this to tell.
    Done(&'a Value),
    /// What the request names isn't there.
    NotThere,
    /// Neither can be told from it, if it said anything.
    Unknown,
}

impl<'a> Said<'a> {
    /// A body that isn't JSON is a string: a web page answers what isn't a route.
    pub fn of(status: u16, body: &'a Value) -> Self {
        match status {
            200 => body.get("data").map_or(Self::Unknown, Self::Done),
            204 => Self::Done(body),
            404 if !body.is_string() => Self::NotThere,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug)]
pub struct Rest {
    /// The conversations whose jobs it ends, with those of their subagents. Of others the list has jobs that run elsewhere.
    sessions: Vec<String>,
    stage: Stage,
    /// OpenCode has ended them. The list has one of an earlier process as running for good, and nothing changes that.
    cancelled: BTreeSet<String>,
}

#[derive(Debug)]
enum Stage {
    Asked {
        /// The running jobs, as far as they are known.
        jobs: BTreeSet<String>,
        /// A list of them couldn't be read.
        is_unsure: bool,
        /// It was told right before to stop all.
        stopped: bool,
    },
    /// Something ran still. It is asked again at the next tick.
    Again,
    Over,
}

impl Rest {
    pub fn begin(sessions: Vec<String>) -> (Self, Vec<HttpRequest>) {
        let mut rest = Self {
            sessions,
            stage: Stage::Again,
            cancelled: BTreeSet::new(),
        };
        let asks = rest.tick();
        (rest, asks)
    }

    /// Nothing runs any more, or nobody waits for that.
    pub fn is_over(&self) -> bool {
        matches!(self.stage, Stage::Over)
    }

    pub fn give_up(&mut self) {
        self.stage = Stage::Over;
    }

    /// About every second.
    pub fn tick(&mut self) -> Vec<HttpRequest> {
        match self.stage {
            Stage::Again => self.ask(false),
            Stage::Asked { .. } | Stage::Over => Vec::new(),
        }
    }

    fn ask(&mut self, stopped: bool) -> Vec<HttpRequest> {
        self.stage = Stage::Asked {
            jobs: BTreeSet::new(),
            is_unsure: false,
            stopped,
        };
        let get = |id, path| request(id, "GET", path);
        let sessions = self.sessions.iter();
        let mut asks: Vec<_> = sessions
            .map(|it| get(format!("{JOBS}{it}"), jobs_path(it)))
            .collect();
        asks.push(get(ACTIVE.into(), "/api/session/active".into()));
        asks
    }

    /// `is_awaited` when something may still begin.
    pub fn on_reply(&mut self, id: &str, said: Said, is_awaited: bool) -> Vec<HttpRequest> {
        if let Some(job) = id.strip_prefix(CANCEL) {
            if let Said::Done(_) = said {
                self.cancelled.insert(job.to_owned());
            }
            return Vec::new();
        }
        let Stage::Asked {
            jobs,
            is_unsure,
            stopped,
        } = &mut self.stage
        else {
            return Vec::new();
        };
        if let Some(session) = id.strip_prefix(JOBS) {
            match said {
                Said::Done(Value::Array(listed)) => {
                    let running = listed.iter().filter(|it| is_running(it));
                    jobs.extend(running.filter_map(|it| text(it, "/id").map(str::to_owned)));
                }
                // Somebody deleted it, and its jobs and subagents with it.
                Said::NotThere => self.sessions.retain(|it| it != session),
                _ => *is_unsure = true,
            }
        }
        if id != ACTIVE {
            return Vec::new();
        }
        let (mut jobs, is_unsure, stopped) = (std::mem::take(jobs), *is_unsure, *stopped);
        if !stopped {
            jobs.retain(|it| !self.cancelled.contains(it));
        }
        let active = match said {
            Said::Done(Value::Object(active)) => Some(active.keys().cloned().collect::<Vec<_>>()),
            _ => None,
        };
        let is_idle = active.as_ref().is_some_and(Vec::is_empty);
        if jobs.is_empty() && !is_unsure && is_idle && !is_awaited {
            self.stage = Stage::Over;
            return Vec::new();
        }
        if stopped {
            self.stage = Stage::Again;
            return Vec::new();
        }
        let mut asks = Vec::new();
        for job in jobs {
            let path = format!("/api/experimental/job/{}/cancel?quiet=true", encoded(&job));
            asks.push(request(format!("{CANCEL}{job}"), "POST", path));
        }
        // Subagents have sessions and marks of their own.
        let sessions = active.unwrap_or_else(|| self.sessions.clone());
        for session in &sessions {
            let path = format!("/api/session/{}/interrupt", encoded(session));
            asks.push(request(format!("{REST}stop:{session}"), "POST", path));
        }
        // An interrupt is answered before the execution has ended.
        for session in &sessions {
            let path = format!("/api/experimental/session/{}/wait", encoded(session));
            asks.push(request(format!("{REST}wait:{session}"), "POST", path));
        }
        asks.extend(self.ask(true));
        asks
    }
}

fn request(id: String, method: &str, path: String) -> HttpRequest {
    HttpRequest {
        id,
        method: method.into(),
        path,
        body: None,
    }
}
