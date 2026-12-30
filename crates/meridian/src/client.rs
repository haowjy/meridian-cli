//! Asking the daemon, for the command line, the hooks and the MCP server.

use crate::review;
use meridian::config::load::{CompiledConfig, load, resolve_project_root};
use meridian::config::schema::{OutputFormat, ReadBy};
use meridian::image::Image;
use meridian::limits::{Audience, Claim, Origin};
use meridian::plain::aside;
use meridian::registry::lookup;
use meridian::transport::{ClientStream, Connection, Home, error, random_id};
use meridian::wire::{
    BUILD, ClientHello, ClientRequest, ClientResponse, Opening, Part, PartReview, Refusal,
    SpawnFrom, ThreadState, refusal,
};
use std::io;
use std::sync::Arc;
use std::time::Duration;

/// Whoever asks, for as long as that stays the same.
pub struct Client {
    pub origin: Origin,
    /// `--machine`: which one is asked.
    pub machine: Option<String>,
    /// A person is at the terminal, and this program can ask them something before what they start does.
    pub asks_person: bool,
}

/// The daemon's word for it, where the daemon said it.
pub fn code_of(error: &io::Error) -> &str {
    let refusal = error.get_ref().and_then(|it| it.downcast_ref::<Refusal>());
    match error.kind() {
        _ if refusal.is_some() => refusal.map_or("failed", |it| &it.code),
        io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionRefused
        | io::ErrorKind::TimedOut => "daemon_unreachable",
        _ => "failed",
    }
}

/// The settings that apply to a command itself, as an option of its own overrules them.
pub struct Preferences {
    pub json: bool,
    pub wait: Duration,
}

impl Preferences {
    /// Of the project here. A mistake in its files is for the daemon to tell of, and one in a variable is an
    /// error.
    pub fn here() -> Result<Self, String> {
        let read = || {
            let home = Home::from_environment().ok()?;
            let project = resolve_project_root(&std::env::current_dir().ok()?);
            load(&home.root, project.as_deref(), None).ok()
        };
        let config = Arc::new(read().unwrap_or_else(CompiledConfig::defaults));
        // Nothing that a client reads is only for a person to set.
        let variable = |name: &str| std::env::var(name).ok();
        let config = config.with_variables(ReadBy::Client, false, variable);
        let config = config.map_err(|problem| problem.to_string())?;
        let config = &config.effective_config;
        Ok(Self {
            json: config.output.format == OutputFormat::Json,
            wait: Duration::from_secs(config.timeouts.wait_seconds),
        })
    }
}

/// What this program is called for whoever reads what it prints.
pub fn program() -> &'static str {
    let claim = Claim::from_environment();
    let audience = claim.map_or(Audience::Person, |it| it.audience());
    audience.program()
}

/// A usage text, all of whose commands are written as a person gives them.
pub fn usage_here(usage: &str) -> String {
    usage.replace(Audience::Person.program(), program())
}

fn gone() -> io::Error {
    let kind = io::ErrorKind::ConnectionReset;
    error(kind, "the daemon ended before it answered")
}

pub fn unexpected(response: &ClientResponse) -> io::Error {
    io::Error::other(format!("unexpected answer {response:?}"))
}

impl Client {
    /// A command in a shell.
    pub fn from_environment() -> io::Result<Self> {
        let origin = Origin::from_environment()?;
        Ok(Self {
            origin,
            machine: None,
            asks_person: false,
        })
    }

    /// Whether this must not be asked a second time by itself: it is for another machine, and may have been done.
    fn asks_once(&self, request: &mut ClientRequest) -> bool {
        let is_repeatable = lookup(request.wire_op()).is_some_and(|it| it.idempotent);
        let target = request.target_mut();
        let is_elsewhere = self.machine.is_some() || target.is_some_and(|it| it.contains('/'));
        // A new spawn is this machine's, wherever it runs, and its key makes asking again safe.
        let is_new =
            matches!(request, ClientRequest::Spawn(it) if matches!(it.from, SpawnFrom::New(_)));
        is_elsewhere && !is_repeatable && !is_new
    }

    /// The answer to one request. What has to be confirmed before that, its person is asked first.
    pub async fn ask(&self, request: ClientRequest) -> io::Result<ClientResponse> {
        loop {
            match self.ask_surely(request.clone()).await? {
                ClientResponse::Unconfirmed(review) => {
                    let counts = self.settle(&review).await?;
                    // It goes without its `[env]`. For anything else there would be the same question again.
                    if counts == Some(false) && review.part() != Part::Env {
                        return Err(io::Error::other(format!(
                            "nothing was started, as you didn't confirm what changed. Undo it, or run `meridian-next config confirm` in \
                             {} once it is right",
                            review::shown(&review.place)
                        )));
                    }
                }
                answer => return Ok(answer),
            }
        }
    }

    /// Ask its person about this and have the answer kept, by this machine also where what starts is to run on another one. `None` when
    /// the files say something else by now: then there is no answer to that.
    pub async fn settle(&self, shown: &PartReview) -> io::Result<Option<bool>> {
        let counts = review::ask(shown)?;
        let here = Self {
            origin: self.origin.clone(),
            machine: None,
            asks_person: self.asks_person,
        };
        let answer = ClientRequest::ConfigConfirm {
            place: shown.place.clone(),
            part: shown.part(),
            seen: shown.seen.clone(),
            counts,
        };
        match here.ask_surely(answer).await {
            Ok(ClientResponse::Done) => Ok(Some(counts)),
            Ok(other) => Err(unexpected(&other)),
            Err(why) if code_of(&why) == "changed_meanwhile" => {
                aside(
                    "The files have changed since they were shown, so your answer isn't kept. This looks at them again.\n",
                );
                Ok(None)
            }
            Err(why) => Err(why),
        }
    }

    /// The answer to one request. When the daemon or the other machine goes away the next one is asked the same again,
    /// where that is safe.
    async fn ask_surely(&self, mut request: ClientRequest) -> io::Result<ClientResponse> {
        let key = random_id()?;
        let asks_once = self.asks_once(&mut request);
        // An upgrade or a crash takes one more; a daemon that keeps dying is a failure to report.
        for _ in 0..3 {
            match self.ask_once(request.clone(), &key).await {
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset && !asks_once => {}
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {
                    return Err(self.unknown_outcome(&mut request));
                }
                answer => return answer,
            }
        }
        Err(gone())
    }

    /// `ConnectionReset` when whoever was asked went away before the answer.
    pub async fn ask_once(&self, request: ClientRequest, key: &str) -> io::Result<ClientResponse> {
        let answer = self.ask_and_stay(request, key).await?;
        Ok(answer.0)
    }

    /// Also returns the connection, on which more is to be said.
    pub async fn ask_and_stay(
        &self,
        request: ClientRequest,
        key: &str,
    ) -> io::Result<(ClientResponse, Connection<ClientStream>)> {
        let mut daemon = self.open(request, Some(key.to_owned())).await?;
        match daemon.receive().await {
            Ok(Some(ClientResponse::Error {
                message,
                code: Some(code),
                how,
                successors,
            })) if how.is_some() || !successors.is_empty() => Err(io::Error::other(Refusal {
                how,
                successors,
                ..Refusal::new(code, message)
            })),
            Ok(Some(ClientResponse::Error { message, code, .. })) => Err(refusal(message, code)),
            Ok(Some(response)) => Ok((response, daemon)),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Err(error),
            Ok(None) | Err(_) => Err(gone()),
        }
    }

    fn unknown_outcome(&self, request: &mut ClientRequest) -> io::Error {
        let operation = lookup(request.wire_op()).expect("every request has a row");
        let handle = request.target_mut().map(|it| self.name_here(it));
        operation.unknown_outcome(handle.as_deref(), program())
    }

    /// What a command without `--machine` calls it.
    pub fn name_here(&self, handle: &str) -> String {
        match &self.machine {
            Some(machine) if !handle.contains('/') => format!("{machine}/{handle}"),
            _ => handle.to_owned(),
        }
    }

    /// Send one request, starting the daemon if need be.
    pub async fn open(
        &self,
        request: ClientRequest,
        key: Option<String>,
    ) -> io::Result<Connection<ClientStream>> {
        let opening = Opening::Client(Box::new(ClientHello {
            build: BUILD.to_owned(),
            machine: self.machine.clone(),
            origin: self.origin.clone(),
            key,
            asks_person: self.asks_person,
            request,
        }));
        let home = Home::from_environment()?;
        let mut daemon = home.connect_or_start(&Image::own(&home)?.path).await?;
        match daemon.send(&opening).await {
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Err(error),
            // The daemon went away just now, which reading the answer shows.
            _ => Ok(daemon),
        }
    }

    /// How it stands, for a command that goes on with it by the name in the answer. `desk/p7` may name another thread
    /// before the command has ended, as it does once the spawn that this machine has there is over.
    pub async fn settle_on(&mut self, handle: &str) -> io::Result<ThreadState> {
        let state = self.show(handle, None).await?;
        self.machine = None;
        Ok(state)
    }

    pub async fn show(&self, handle: &str, assignment: Option<String>) -> io::Result<ThreadState> {
        let handle = handle.to_owned();
        match self.ask(ClientRequest::Show { handle, assignment }).await? {
            ClientResponse::Thread(state) => Ok(*state),
            other => Err(unexpected(&other)),
        }
    }
}
