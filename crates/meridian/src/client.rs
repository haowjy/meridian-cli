//! Asking the daemon, for the command line, the hooks and the MCP server.

use meridian::image::Image;
use meridian::limits::Origin;
use meridian::transport::{ClientStream, Connection, Home, error, random_id};
use meridian::wire::{BUILD, ClientHello, ClientRequest, ClientResponse, Opening, ThreadState};
use std::io;

/// Whoever asks, for as long as that stays the same.
pub struct Client {
    pub origin: Origin,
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
                Ok(Some(ClientResponse::Error { message })) => {
                    return Err(io::Error::other(message));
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
