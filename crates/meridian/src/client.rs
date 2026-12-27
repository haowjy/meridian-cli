//! Asking the daemon, for the command line, the hooks and the MCP server.

use meridian::config::load::{load, resolve_project_root};
use meridian::config::schema::OutputFormat;
use meridian::image::Image;
use meridian::limits::Origin;
use meridian::transport::{ClientStream, Connection, Home, error, random_id};
use meridian::wire::{BUILD, ClientHello, ClientRequest, ClientResponse, Opening, ThreadState};
use std::fmt;
use std::io;
use std::time::Duration;

/// Whoever asks, for as long as that stays the same.
pub struct Client {
    pub origin: Origin,
}

/// What the daemon said no to, with its word for why that a program can go by.
#[derive(Debug)]
struct Refusal {
    code: String,
    message: String,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}

/// Of what [`ClientResponse::Error`] holds. An older daemon gives no code.
pub fn refusal(message: String, code: Option<String>) -> io::Error {
    let code = code.unwrap_or_else(|| "failed".to_owned());
    io::Error::other(Refusal { code, message })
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
    /// Of the project here. A mistake in its files is for the daemon to tell of.
    pub fn here() -> Self {
        let variable = |name: &str| std::env::var(name).ok().filter(|it| !it.is_empty());
        let read = || {
            let home = Home::from_environment().ok()?;
            let project = resolve_project_root(&std::env::current_dir().ok()?);
            let config = load(&home.root, project.as_deref(), None).ok()?;
            let config = config.effective_config;
            let is_json = config.output.format == OutputFormat::Json;
            Some((is_json, config.timeouts.wait_seconds))
        };
        let (is_json, wait) = read().unwrap_or((false, 1800));
        let format = variable("MERIDIAN_FORMAT");
        let own_wait = variable("MERIDIAN_WAIT_SECONDS").and_then(|it| it.parse().ok());
        Self {
            json: format.map_or(is_json, |it| it == "json"),
            wait: Duration::from_secs(own_wait.unwrap_or(wait)),
        }
    }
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
        Ok(Self { origin })
    }

    pub fn opening(&self, request: ClientRequest, key: Option<String>) -> Opening {
        Opening::Client(Box::new(ClientHello {
            build: BUILD.to_owned(),
            origin: self.origin.clone(),
            key,
            request,
        }))
    }

    /// The answer to one request. When the daemon goes away the next one is asked the same again, which
    /// the key makes safe.
    pub async fn ask(&self, request: ClientRequest) -> io::Result<ClientResponse> {
        let key = random_id()?;
        // An upgrade or a crash takes one more; a daemon that keeps dying is a failure to report.
        for _ in 0..3 {
            let mut daemon = self.open(request.clone(), Some(key.clone())).await?;
            match daemon.receive().await {
                Ok(Some(ClientResponse::Error { message, code })) => {
                    return Err(refusal(message, code));
                }
                Ok(Some(response)) => return Ok(response),
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::InvalidData => return Err(error),
                Err(_) => {}
            }
        }
        Err(gone())
    }

    /// Send one request, starting the daemon if need be.
    pub async fn open(
        &self,
        request: ClientRequest,
        key: Option<String>,
    ) -> io::Result<Connection<ClientStream>> {
        let opening = self.opening(request, key);
        let home = Home::from_environment()?;
        let mut daemon = home.connect_or_start(&Image::own(&home)?.path).await?;
        match daemon.send(&opening).await {
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Err(error),
            // The daemon went away just now, which reading the answer shows.
            _ => Ok(daemon),
        }
    }

    pub async fn show(&self, handle: &str, assignment: Option<String>) -> io::Result<ThreadState> {
        let handle = handle.to_owned();
        match self.ask(ClientRequest::Show { handle, assignment }).await? {
            ClientResponse::Thread(state) => Ok(*state),
            other => Err(unexpected(&other)),
        }
    }
}
