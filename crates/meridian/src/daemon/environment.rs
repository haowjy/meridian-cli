//! What a process that somebody asks for gets as its environment. It says which program a name means, and what loads into that
//! program, so a limited agent's own counts for nothing that is started for it: neither a CLI nor Mars, here or on another machine.

use crate::limits::Caller;
use crate::platform::LoginShell;
use std::io;
use std::time::Duration;
use tokio::task::spawn_blocking;

/// How long this user's start-up files may take.
const LIMIT: Duration = Duration::from_secs(10);

/// It is read only where something starts.
pub enum Environment {
    /// Of whoever asks.
    Own(Vec<(String, String)>),
    /// Of this user's login shell, which takes a moment.
    Login,
}

impl Environment {
    pub fn of(caller: &Caller, own: Vec<(String, String)>) -> Self {
        match caller.is_limited() {
            true => Self::Login,
            false => Self::Own(own),
        }
    }

    /// What whoever asks has given, for settings alone.
    pub fn given(&self) -> &[(String, String)] {
        match self {
            Self::Own(env) => env,
            Self::Login => &[],
        }
    }

    pub async fn read(&self) -> io::Result<Vec<(String, String)>> {
        match self {
            Self::Own(env) => Ok(env.clone()),
            Self::Login => {
                let shell = LoginShell::of_user()?;
                spawn_blocking(move || shell.environment(LIMIT)).await?
            }
        }
    }
}
