//! What the proxies between a person's TUI and the server behind it have in common. [`super::codex`] and [`super::opencode`]
//! are the two.
//!
//! **A proxy writes down a conversation before the TUI hears of it.** The daemon reads that log before it refuses a call or
//! opens a chat again (`learn_conversation`, `catch_up_chats`), so a call can't be earlier than its conversation.
//!
//! **It sees to it that a conversation goes by Meridian's instructions.** For one that goes on, the daemon says which and whose
//! they are, as it may have begun in another chat (`Daemon::chat_instructions`). Only that conversation waits for the answer,
//! for [`ASK_LIMIT`] at most, and as long for the CLI to take new ones. One that they don't reach isn't opened.

use crate::limits::{Claim, Origin};
use crate::policy_file::read_policy;
use crate::transport::{Home, error};
use crate::wire::{ClientRequest, ClientResponse, Opening, refusal};
use meridian_engine::adapter::Telling;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};

/// How long the daemon has to say what a conversation is opened with, its start included, and then the CLI to take new
/// instructions. The TUI waits for that.
pub const ASK_LIMIT: Duration = Duration::from_secs(10);

/// What it takes to ask the daemon something as this session.
pub struct Asker {
    pub home: Home,
    pub image: PathBuf,
    pub token: String,
}

impl Asker {
    /// What the agent of a conversation that goes on here is told.
    pub async fn telling(&self, native_id: &str) -> io::Result<Telling> {
        let late = |_| {
            let seconds = ASK_LIMIT.as_secs();
            let problem = format!("the daemon didn't answer in {seconds} seconds. Try again");
            error(io::ErrorKind::TimedOut, problem)
        };
        timeout(ASK_LIMIT, self.ask(native_id))
            .await
            .map_err(late)?
    }

    async fn ask(&self, native_id: &str) -> io::Result<Telling> {
        let origin = Origin {
            claim: Claim::Token(self.token.clone()),
            ..Origin::owner()
        };
        let native_id = native_id.to_owned();
        let request = ClientRequest::ChatInstructions { native_id };
        let mut daemon = self.home.connect_or_start(&self.image).await?;
        daemon.send(&Opening::client(origin, None, request)).await?;
        match daemon.receive().await? {
            Some(ClientResponse::ChatInstructions {
                file,
                agent,
                name,
                told_by,
                is_changed,
                policy,
            }) => Ok(Telling {
                instructions: file.map(fs::read_to_string).transpose()?,
                agent,
                name,
                told_by,
                is_changed,
                policy: policy
                    .as_deref()
                    .map(read_policy)
                    .transpose()?
                    .unwrap_or_default(),
            }),
            Some(ClientResponse::Error { message, code, .. }) => Err(refusal(message, code)),
            _ => Err(io::Error::other("the daemon went away before it answered")),
        }
    }
}

/// For as long as the server runs: a TUI may connect again.
pub async fn let_in(listener: TcpListener, connect: impl Fn(TcpStream)) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => connect(stream),
            Err(error) => {
                eprintln!("can't let a TUI in: {error}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}
