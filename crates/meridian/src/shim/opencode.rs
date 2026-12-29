//! What goes between OpenCode's TUI and its server: HTTP/1.1, with one long answer that has the events of all conversations,
//! and a WebSocket for the built-in terminal.
//!
//! **Any user of this machine can reach the port, and so can any page in a browser.** So it takes only who has the TUI's
//! password, and nothing that a page sent. The server behind it has another password, which this program alone knows. The
//! terminal's WebSocket comes without one: it goes on as it came, for the server to check its ticket. No address is ever
//! logged, as that has the ticket in it.
//!
//! **A conversation is on record and goes by Meridian's instructions before anything runs in it**: a new one before the TUI
//! hears that it was made, one that was there before the first request that may have its agent do something. If that fails, the
//! TUI gets the reason for an answer, and the request goes no further. Requests for other conversations don't wait for that.
//!
//! Bodies pass through piece by piece, whatever their size. Each request has a connection of its own to the server, and none is
//! ever repeated.

use super::client::Client;
use super::proxy::{ASK_LIMIT, Asker};
use super::server::Record;
use crate::transport::{error, hash};
use crate::wire::LogEvent;
use data_encoding::BASE64;
use http_body_util::{BodyExt, Either, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, EXPECT, HOST,
    HeaderMap, HeaderName, HeaderValue, ORIGIN, TE, TRAILER, TRANSFER_ENCODING, UPGRADE,
};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, client, server, upgrade};
use hyper_util::rt::TokioIo;
use meridian_engine::adapter::opencode_tui::{
    FromTui, REST_LIMIT_MS, Rest, Said, USER, ask_for_session, choose_model, from_tui, has_ticket,
    instruct, read_session, refusal,
};
use meridian_engine::adapter::{HttpRequest, Telling};
use meridian_engine::events::HarnessEvent;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::net::Ipv4Addr;
use std::rc::Rc;
use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::TcpStream;
use tokio::sync::OnceCell;
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

/// Of one connection alone, so none of them goes on (RFC 9110, 7.6.1). An upgrade has the first and the last again.
const OF_ONE_HOP: [HeaderName; 5] = [CONNECTION, TE, TRAILER, TRANSFER_ENCODING, UPGRADE];
/// Between two looks at what still runs in the server.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

type Answer = Response<Either<Incoming, Full<Bytes>>>;

/// Between the TUI and its server.
pub struct Link {
    /// Of the server.
    port: u16,
    /// What its password makes of a request's header, and the hash of what the TUI's does.
    ours: HeaderValue,
    theirs: String,
    /// For the agent of a conversation that begins here.
    telling: Telling,
    daemon: Asker,
    record: Rc<RefCell<Record>>,
    client: Rc<Client>,
    /// Those that the TUI has used, and whether each is a subagent's. Meridian has nothing to do with those. Whoever needs one
    /// that isn't ready yet waits for that one alone.
    sessions: RefCell<BTreeMap<String, Rc<OnceCell<bool>>>>,
    shown: RefCell<Option<String>>,
    is_ending: Cell<bool>,
}

/// The server's own, and the TUI's.
pub struct Passwords {
    pub server: String,
    pub tui: String,
}

impl Link {
    pub fn new(
        port: u16,
        passwords: &Passwords,
        telling: Telling,
        daemon: Asker,
        record: Rc<RefCell<Record>>,
        client: Rc<Client>,
    ) -> io::Result<Self> {
        let basic = |password: &str| {
            let both = BASE64.encode(format!("{USER}:{password}").as_bytes());
            format!("Basic {both}")
        };
        let mut ours =
            HeaderValue::from_str(&basic(&passwords.server)).map_err(io::Error::other)?;
        ours.set_sensitive(true);
        let is_changed = telling.instructions.is_some();
        Ok(Self {
            port,
            ours,
            theirs: hash(basic(&passwords.tui)),
            telling: Telling {
                is_changed,
                ..telling
            },
            daemon,
            record,
            client,
            sessions: RefCell::default(),
            shown: RefCell::default(),
            is_ending: Cell::new(false),
        })
    }

    /// Have the conversation ready that the TUI is about to open.
    pub async fn resume(&self, native_id: &str, model: Option<&str>) -> io::Result<()> {
        // OpenCode would create one by that name.
        if !self.enter(native_id).await? {
            return Err(error(
                io::ErrorKind::NotFound,
                format!("OpenCode has no session {native_id} any more"),
            ));
        }
        self.show(native_id, None);
        match model.and_then(|model| choose_model(native_id, model)) {
            Some(ask) => self.must(ask, "take the model").await,
            None => Ok(()),
        }
    }

    /// One connection of the TUI's, until it closes.
    pub async fn serve(self: Rc<Self>, stream: TcpStream) -> hyper::Result<()> {
        let answer = |request| async { Ok::<_, Infallible>(self.answer(request).await) };
        let connection = server::conn::http1::Builder::new();
        let connection = connection.serve_connection(TokioIo::new(stream), service_fn(answer));
        connection.with_upgrades().await
    }

    async fn answer(&self, request: Request<Incoming>) -> Answer {
        if !self.may_pass(&request) {
            return say(StatusCode::UNAUTHORIZED, "Not a TUI of this chat");
        }
        let passed = self.pass_on(request).await;
        passed.unwrap_or_else(|why| say(StatusCode::BAD_REQUEST, &format!("Meridian: {why}")))
    }

    fn may_pass<B>(&self, request: &Request<B>) -> bool {
        let headers = request.headers();
        if headers.contains_key(ORIGIN) {
            return false;
        }
        match headers.get(AUTHORIZATION) {
            // How long it takes says nothing about the password, as only hashes are compared.
            Some(given) => hash(given) == self.theirs,
            None => {
                let (method, uri) = (request.method().as_str(), request.uri());
                has_ticket(method, uri.path(), uri.query()) && headers.contains_key(UPGRADE)
            }
        }
    }

    async fn pass_on(&self, request: Request<Incoming>) -> io::Result<Answer> {
        let path = request.uri().path().to_owned();
        let telling = match from_tui(request.method().as_str(), &path) {
            FromTui::Pass => return self.forward(request).await,
            FromTui::Use {
                native_id,
                is_prompt,
            } => {
                // Of one that isn't there OpenCode says so itself.
                if self.enter(native_id).await? && is_prompt {
                    self.show(native_id, None);
                }
                return self.forward(request).await;
            }
            FromTui::Begin => self.telling.clone(),
            // Asked before it is made, or one would be left behind that nobody was told of.
            FromTui::Copy(of) => self.daemon.telling(of).await?,
        };
        let is_new = !path.ends_with("/fork");
        let response = self.forward(request).await?;
        if response.status() != StatusCode::OK {
            return Ok(response);
        }
        let (head, body) = response.into_parts();
        let body = body.collect().await.map_err(other)?.to_bytes();
        let session = serde_json::from_slice(&body);
        let session = session.ok().as_ref().and_then(read_session);
        let session = session.ok_or_else(|| {
            io::Error::other("OpenCode began a conversation, and its answer doesn't say which")
        })?;
        let native_id = &session.native_id;
        let add = || async {
            if !session.is_subagent {
                self.add(native_id, telling, is_new).await?;
            }
            Ok::<_, io::Error>(session.is_subagent)
        };
        self.session(native_id).get_or_try_init(add).await?;
        Ok(Response::from_parts(head, Either::Right(Full::new(body))))
    }

    fn session(&self, native_id: &str) -> Rc<OnceCell<bool>> {
        let mut sessions = self.sessions.borrow_mut();
        sessions.entry(native_id.to_owned()).or_default().clone()
    }

    /// The conversation goes on here, if it hasn't already. Returns whether there is one.
    async fn enter(&self, native_id: &str) -> io::Result<bool> {
        let add = || async {
            let (status, body) = self.ask(ask_for_session(native_id)).await?;
            if Said::of(status.as_u16(), &body) == Said::NotThere {
                return Err(None);
            }
            let session = read_session(&body)
                .ok_or_else(|| io::Error::other(describe("say what it is", status, &body)))?;
            if !session.is_subagent {
                let telling = self.daemon.telling(native_id).await?;
                self.add(native_id, telling, false).await?;
            }
            Ok(session.is_subagent)
        };
        match self.session(native_id).get_or_try_init(add).await {
            Ok(_) => Ok(true),
            Err(None) => Ok(false),
            Err(Some(error)) => Err(error),
        }
    }

    /// It has its instructions and is in the log once this returns.
    async fn add(&self, native_id: &str, telling: Telling, is_shown: bool) -> io::Result<()> {
        if let Some(ask) = instruct(native_id, &telling) {
            self.must(ask, "take its instructions").await?;
        }
        let Telling { name, told_by, .. } = telling;
        match is_shown {
            true => self.show(native_id, told_by.clone()),
            false => self.log(HarnessEvent::ConversationHeld {
                native_id: native_id.to_owned(),
                told_by: told_by.clone(),
            }),
        }
        self.log(HarnessEvent::InstructionsHeld {
            native_id: native_id.to_owned(),
            name,
            told_by,
        });
        Ok(())
    }

    /// The person is in this one now.
    fn show(&self, native_id: &str, told_by: Option<String>) {
        let is_subagents = self.session(native_id).get() == Some(&true);
        let mut shown = self.shown.borrow_mut();
        if is_subagents || shown.as_deref() == Some(native_id) {
            return;
        }
        *shown = Some(native_id.to_owned());
        self.log(HarnessEvent::ConversationShown {
            native_id: native_id.to_owned(),
            told_by,
        });
        self.client.run(|chat| {
            chat.switched(native_id.to_owned());
            chat.takes_nothing(native_id);
        });
    }

    fn log(&self, event: HarnessEvent) {
        let event = LogEvent::Harness(event);
        self.record.borrow_mut().write(vec![event]);
    }

    /// Without what is between the TUI and this program alone.
    async fn forward(&self, mut request: Request<Incoming>) -> io::Result<Answer> {
        if self.is_ending.get() {
            return Err(io::Error::other("this chat is being closed"));
        }
        let upgraded = upgrade::on(&mut request);
        let to = request.headers().get(UPGRADE).cloned();
        let headers = request.headers_mut();
        strip(headers);
        headers.remove(HOST);
        headers.remove(EXPECT);
        // Nothing that is compressed could be read.
        headers.remove(ACCEPT_ENCODING);
        if headers.remove(AUTHORIZATION).is_some() {
            headers.insert(AUTHORIZATION, self.ours.clone());
        }
        keep_upgrade(headers, to.as_ref());
        let mut response = self.send(request).await?;
        let is_upgrade = response.status() == StatusCode::SWITCHING_PROTOCOLS;
        let server = is_upgrade.then(|| upgrade::on(&mut response));
        strip(response.headers_mut());
        if let Some(server) = server {
            keep_upgrade(response.headers_mut(), to.as_ref());
            spawn_local(async move {
                if let (Ok(tui), Ok(server)) = tokio::join!(upgraded, server) {
                    let (mut tui, mut server) = (TokioIo::new(tui), TokioIo::new(server));
                    let _ = copy_bidirectional(&mut tui, &mut server).await;
                }
            });
        }
        Ok(response.map(Either::Left))
    }

    async fn send<B>(&self, mut request: Request<B>) -> io::Result<Response<Incoming>>
    where
        B: Body + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await?;
        stream.set_nodelay(true)?;
        let host = HeaderValue::from_str(&format!("127.0.0.1:{}", self.port));
        request.headers_mut().insert(HOST, host.map_err(other)?);
        let (mut sender, connection) = client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(other)?;
        // Until the answer is over. If it breaks off, whoever reads the answer hears of it.
        spawn_local(connection.with_upgrades());
        sender.send_request(request).await.map_err(other)
    }

    /// Something of our own. A body that isn't JSON is a string, and an empty one is null.
    async fn ask(&self, ask: HttpRequest) -> io::Result<(StatusCode, Value)> {
        let body = ask.body.map(|it| it.to_string()).unwrap_or_default();
        let request = Request::builder()
            .method(ask.method.as_str())
            .uri(ask.path)
            .header(AUTHORIZATION, self.ours.clone())
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, body.len())
            .body(Full::new(Bytes::from(body)));
        let answered = async {
            let response = self.send(request.map_err(other)?).await?;
            let status = response.status();
            let body = response.into_body().collect().await.map_err(other)?;
            let body = body.to_bytes();
            let text = || String::from_utf8_lossy(&body).into_owned().into();
            let value = match body.is_empty() {
                true => Value::Null,
                false => serde_json::from_slice(&body).unwrap_or_else(|_| text()),
            };
            Ok((status, value))
        };
        let late = |_| {
            let seconds = ASK_LIMIT.as_secs();
            let problem = format!("OpenCode didn't answer in {seconds} seconds. Try again");
            error(io::ErrorKind::TimedOut, problem)
        };
        timeout(ASK_LIMIT, answered).await.map_err(late)?
    }

    async fn must(&self, ask: HttpRequest, what: &str) -> io::Result<()> {
        match self.ask(ask).await? {
            (StatusCode::NO_CONTENT, _) => Ok(()),
            (status, body) => Err(io::Error::other(describe(what, status, &body))),
        }
    }

    /// Ends all that runs in the server, before that is ended. The TUI gets nothing more in.
    pub async fn bring_to_rest(&self) {
        self.is_ending.set(true);
        let sessions = self.sessions.take().into_iter();
        let ours = sessions.filter(|(_, is_subagents)| is_subagents.get() == Some(&false));
        let (mut rest, mut asks) = Rest::begin(ours.map(|(id, _)| id).collect());
        let stopped = async {
            loop {
                for ask in std::mem::take(&mut asks) {
                    let id = ask.id.clone();
                    let answer = self.ask(ask).await;
                    if let Err(error) = &answer
                        && error.kind() == io::ErrorKind::ConnectionRefused
                    {
                        // It has ended by itself.
                        return;
                    }
                    let said = match &answer {
                        Ok((status, body)) => Said::of(status.as_u16(), body),
                        Err(_) => Said::Unknown,
                    };
                    asks.extend(rest.on_reply(&id, said, false));
                }
                if rest.is_over() {
                    return;
                }
                if asks.is_empty() {
                    sleep(LOOK_AGAIN).await;
                    asks = rest.tick();
                }
            }
        };
        if timeout(Duration::from_millis(REST_LIMIT_MS), stopped)
            .await
            .is_err()
        {
            eprintln!(
                "something still ran in OpenCode at its end, so a bare OpenCode may run it on"
            );
        }
    }
}

fn strip(headers: &mut HeaderMap) {
    for name in OF_ONE_HOP {
        headers.remove(name);
    }
    headers.remove("keep-alive");
}

fn keep_upgrade(headers: &mut HeaderMap, to: Option<&HeaderValue>) {
    if let Some(to) = to {
        headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(UPGRADE, to.clone());
    }
}

fn describe(what: &str, status: StatusCode, body: &Value) -> String {
    let why = body["message"].as_str().unwrap_or("no reason given");
    format!("OpenCode didn't {what} for this conversation: {why} (HTTP {status})")
}

fn other(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(error)
}

fn say(status: StatusCode, why: &str) -> Answer {
    let body = refusal(why).to_string();
    let mut response = Response::new(Either::Right(Full::new(body.into())));
    *response.status_mut() = status;
    let json = HeaderValue::from_static("application/json");
    response.headers_mut().insert(CONTENT_TYPE, json);
    response
}
