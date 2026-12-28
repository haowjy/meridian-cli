//! What the owner asks of a running hub, over a socket or a pipe that only its own user can open.

use super::keys::Kind;
use super::presence::Meant;
use crate::platform;
use crate::transport::{Connection, error, hash};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdminRequest {
    CreateToken {
        kind: Kind,
        ttl_seconds: u64,
        uses: u32,
    },
    /// By its name or its ID, as with the next one.
    Revoke {
        machine: String,
    },
    Unquarantine {
        machine: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdminResponse {
    Token {
        token: String,
        kind: Kind,
        uses: u32,
        expires_at: u64,
    },
    /// Of a revoked machine or one let out of quarantine. False when it was so before.
    Machine {
        machine_id: String,
        name: String,
        changed: bool,
    },
    /// More than one has or had the name that was given, so nothing was done.
    Several {
        name: String,
        machines: Vec<Meant>,
    },
    Error {
        message: String,
    },
}

/// The first file in a hub's directory. Whoever holds it is the hub.
pub(super) const LOCK: &str = "hub.lock";
pub(super) const KEY: &str = "hub.key";

/// Where a hub keeps everything. Only its own user may look into it.
#[derive(Debug, Clone)]
pub struct DataDir {
    pub root: PathBuf,
    /// Names its socket or pipe. Never a daemon's, even when a home is given as the directory.
    pub(super) id: String,
}

impl DataDir {
    /// One that a hub has been in, or a new one: what repairs it would change the rights of everything in it.
    pub fn create(path: &Path) -> io::Result<Self> {
        let is_used = fs::read_dir(path).is_ok_and(|mut it| it.next().is_some());
        let is_hubs = || [LOCK, KEY].iter().any(|it| path.join(it).exists());
        if is_used && !is_hubs() {
            let problem = format!(
                "{} has other things in it. A hub needs a directory of its own: give --data-dir one that is empty or \
                 isn't there yet",
                path.display()
            );
            return Err(error(io::ErrorKind::InvalidInput, problem));
        }
        platform::private_directory(path, path)?;
        Self::find(path)
    }

    fn find(path: &Path) -> io::Result<Self> {
        let root = fs::canonicalize(path)?;
        let hash = hash(root.as_os_str().as_encoded_bytes());
        let id = format!("hub-{}", &hash[..16]);
        Ok(Self { root, id })
    }
}

/// Ask the hub that runs with this directory.
pub async fn ask(directory: &Path, request: &AdminRequest) -> io::Result<AdminResponse> {
    let absent = |problem: io::Error| {
        let why = format!(
            "no hub runs with the data directory {} ({problem}). Start it with `meridian-next hub serve`, \
             and give the same --data-dir to both",
            directory.display()
        );
        error(problem.kind(), why)
    };
    let found = DataDir::find(directory).map_err(absent)?;
    let stream = platform::connect(&found.root, &found.id).await;
    let mut hub = Connection::new(stream.map_err(absent)?);
    hub.send(request).await?;
    match hub.receive().await? {
        Some(AdminResponse::Error { message }) => Err(io::Error::other(message)),
        Some(response) => Ok(response),
        None => Err(error(
            io::ErrorKind::ConnectionReset,
            "the hub ended before it answered",
        )),
    }
}
