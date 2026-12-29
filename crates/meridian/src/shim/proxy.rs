//! What goes between a person's TUI and the server behind it.
//!
//! **It writes down a conversation before the TUI hears of it.** The daemon reads that log before it refuses a call or opens a
//! chat again (`learn_conversation`, `catch_up_chats`), so a call can't be earlier than its conversation.
//!
//! **It changes what a conversation is opened with**: it adds Meridian's instructions, as every user of the machine could read
//! them among the server's arguments (`TuiLink::open`), and has one that may not go by them yet take them before the TUI hears
//! that it is open. For a conversation that goes on, the daemon says which and whose they are, as it may have begun in another
//! chat (`Daemon::chat_instructions`). Only that conversation waits for the answer, for `ASK_LIMIT` at most, and as long
//! for Codex to take new instructions. One that they don't reach isn't opened.
//!
//! **It shows every message to the chat's client** ([`Client`]), before that goes on. The client may hold a prompt of the
//! person's back for a moment, and answers what nobody is there to approve.
//!
//! It passes on none of the TUI's headers: one of them turns on compression, and then it could read nothing.

use super::client::{Client, Ends};
use super::server::Record;
use crate::limits::{Claim, Origin};
use crate::transport::{Home, error, hash};
use crate::wire::{ClientRequest, ClientResponse, LogEvent, Opening, now_ms, refusal};
use futures_util::stream::FuturesUnordered;
use futures_util::{SinkExt, StreamExt};
use meridian_engine::adapter::{FromTui, Instead, Telling, TuiLink};
use std::cell::RefCell;
use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, ORIGIN};
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{accept_hdr_async_with_config, client_async_with_config};

/// How long the daemon has to say what a conversation is opened with, its start included, and then Codex to take new
/// instructions. The TUI waits for that.
const ASK_LIMIT: Duration = Duration::from_secs(10);

/// What it takes to ask the daemon something as this session.
pub struct Asker {
    pub home: Home,
    pub image: PathBuf,
    pub token: String,
}

impl Asker {
    /// What the agent of a conversation that goes on here is told.
    async fn telling(&self, native_id: &str) -> io::Result<Telling> {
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
        daemon
            .send(&Opening::client_of(None, origin, None, request))
            .await?;
        match daemon.receive().await? {
            Some(ClientResponse::ChatInstructions {
                file,
                name,
                told_by,
                is_changed,
            }) => Ok(Telling {
                instructions: file.map(fs::read_to_string).transpose()?,
                name,
                told_by,
                is_changed,
            }),
            Some(ClientResponse::Error { message, code }) => Err(refusal(message, code)),
            _ => Err(io::Error::other("the daemon went away before it answered")),
        }
    }
}

/// Between the TUI and its server.
pub struct Link {
    /// Of the server.
    pub port: u16,
    pub secret: String,
    /// For the agent of a conversation that begins here.
    pub telling: Telling,
    pub daemon: Asker,
    pub record: Rc<RefCell<Record>>,
    pub client: Rc<Client>,
}

/// The chat's client has this connection until it is dropped.
struct Present<'a> {
    client: &'a Rc<Client>,
    number: u64,
}

impl Drop for Present<'_> {
    fn drop(&mut self) {
        self.client.unlink(self.number);
    }
}

/// For as long as the server runs: a TUI may connect again.
pub async fn let_in(listener: TcpListener, link: Rc<Link>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let link = link.clone();
                spawn_local(async move {
                    if let Err(error) = link.pass_on(stream).await {
                        eprintln!("a TUI's connection broke off: {error}");
                    }
                });
            }
            Err(error) => {
                eprintln!("can't let a TUI in: {error}");
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

impl Link {
    /// Any user of this machine can reach the port, and so can any page in a browser.
    fn is_ours(&self, request: &Request) -> bool {
        let given = request.headers().get(AUTHORIZATION);
        let given = given.and_then(|it| it.as_bytes().strip_prefix(b"Bearer "));
        // How long it takes says nothing about the secret, as only hashes are compared.
        let is_right = given.is_some_and(|given| hash(given) == hash(&self.secret));
        is_right && !request.headers().contains_key(ORIGIN)
    }

    /// Returns once either side has closed. Each hop answers its own pings. None of the TUI's headers go
    /// on: one of them would have the server compress what it says.
    async fn pass_on(&self, stream: TcpStream) -> tungstenite::Result<()> {
        stream.set_nodelay(true)?;
        // A long conversation comes in one message.
        let config = WebSocketConfig::default()
            .max_message_size(None)
            .max_frame_size(None);
        let check = |request: &Request, response: Response| match self.is_ours(request) {
            true => Ok(response),
            false => {
                let mut refused = ErrorResponse::new(None);
                *refused.status_mut() = StatusCode::UNAUTHORIZED;
                Err(refused)
            }
        };
        let tui = accept_hdr_async_with_config(stream, check, Some(config)).await?;
        let server = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?;
        server.set_nodelay(true)?;
        let mut request = format!("ws://127.0.0.1:{}", self.port).into_client_request()?;
        let bearer = HeaderValue::from_str(&format!("Bearer {}", self.secret));
        let bearer = bearer.map_err(|_| error(io::ErrorKind::InvalidData, "not a header"))?;
        request.headers_mut().insert(AUTHORIZATION, bearer);
        let (server, _) = client_async_with_config(request, server, Some(config)).await?;

        let (mut to_tui, mut from_tui) = tui.split();
        let (mut to_server, mut from_server) = server.split();
        let link = RefCell::new(TuiLink::default());
        let (release, mut released) = mpsc::unbounded_channel();
        let (to_person, mut told) = mpsc::unbounded_channel();
        let present = Present {
            client: &self.client,
            number: self.client.link(Ends {
                server: release.clone(),
                tui: to_person.clone(),
            }),
        };
        let mut asked = FuturesUnordered::new();
        let mut late = FuturesUnordered::new();
        let is_own = |message: &Message| matches!(message, Message::Ping(_) | Message::Pong(_));
        let up = async {
            loop {
                let message = tokio::select! {
                    message = from_tui.next() => match message {
                        Some(message) => message?,
                        None => break,
                    },
                    Some(request) = released.recv() => {
                        to_server.send(Message::text::<String>(request)).await?;
                        continue;
                    }
                    // The TUI's other requests don't wait for it.
                    Some((opening, telling)) = asked.next() => {
                        match telling {
                            Ok(telling) => {
                                let request = link.borrow_mut().open(opening, telling);
                                to_server.send(Message::text(request)).await?;
                            }
                            // Without that its agent could be told one directory, and its children be given another.
                            Err(error) => {
                                let why = format!("Meridian doesn't open this conversation: {error}");
                                let _ = to_person.send(TuiLink::refuse(&opening, &why));
                            }
                        }
                        continue;
                    }
                };
                let what = match &message {
                    Message::Text(text) => {
                        let look = |talk: &mut _| link.borrow().from_tui(text, talk);
                        present.client.with(look)
                    }
                    _ => FromTui::Pass,
                };
                match what {
                    FromTui::Pass if is_own(&message) => {}
                    FromTui::Pass => to_server.send(message).await?,
                    FromTui::Open(opening) => asked.push(async {
                        let telling = match opening.goes_on_with() {
                            Some(native_id) => self.daemon.telling(native_id).await,
                            None => Ok(self.telling.clone()),
                        };
                        (opening, telling)
                    }),
                    FromTui::Hold(prompt) => {
                        let request = present.client.prompt(prompt).await;
                        let request = request.expect("every prompt is let go");
                        to_server.send(Message::text(request)).await?;
                    }
                }
            }
            Ok(())
        };
        let down = async {
            loop {
                let mut message = tokio::select! {
                    message = from_server.next() => match message {
                        Some(message) => message?,
                        None => break,
                    },
                    Some(answer) = told.recv() => {
                        to_tui.send(Message::text::<String>(answer)).await?;
                        continue;
                    }
                    Some(id) = late.next() => {
                        let seconds = ASK_LIMIT.as_secs();
                        let why = format!(
                            "Meridian doesn't open this conversation: Codex didn't take its new instructions in {seconds} \
                             seconds. Try again"
                        );
                        let answer = link.borrow_mut().give_up(&id, &why);
                        if let Some(answer) = answer {
                            to_tui.send(Message::text(answer)).await?;
                        }
                        continue;
                    }
                };
                if let Message::Text(text) = &message {
                    let instead = present.client.with(|talk| {
                        let record = &mut *self.record.borrow_mut();
                        let all = &mut record.conversations;
                        let told = link.borrow_mut().from_server(text, all, talk, now_ms());
                        record.write(told.events.into_iter().map(LogEvent::Harness).collect());
                        told.instead
                    });
                    match instead {
                        None => {}
                        Some(Instead::Nothing) => continue,
                        Some(Instead::ToServer(request)) => {
                            // Its other end is in this very task.
                            let _ = release.send(request);
                            continue;
                        }
                        Some(Instead::Instruct { id, request }) => {
                            let _ = release.send(request);
                            late.push(async {
                                sleep(ASK_LIMIT).await;
                                id
                            });
                            continue;
                        }
                        Some(Instead::ToTui(answer)) => message = Message::text(answer),
                    }
                }
                if !is_own(&message) {
                    to_tui.send(message).await?;
                }
            }
            Ok(())
        };
        tokio::select! {
            ended = up => ended,
            ended = down => ended,
        }
    }
}
