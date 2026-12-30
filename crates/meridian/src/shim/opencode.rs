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
//! Bodies pass through piece by piece, whatever their size, but for those of requests to a conversation: such a request comes to its
//! gate in [`Client`] once it is here whole and all is ready for it, as nothing that takes long may be before another there.

mod address;
mod client;
mod events;
mod server;

pub use address::Name;
pub use client::Client;
pub use server::{Server, basic};

use super::proxy::Asker;
use super::server::Record;
use crate::transport::{error, hash};
use crate::wire::LogEvent;
use events::Events;
use http_body_util::{BodyExt, Either, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONNECTION, CONTENT_TYPE, EXPECT, HOST, HeaderMap, HeaderName,
    HeaderValue, ORIGIN, TE, TRAILER, TRANSFER_ENCODING, UPGRADE,
};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, upgrade};
use hyper_util::rt::TokioIo;
use meridian_engine::adapter::Telling;
use meridian_engine::adapter::opencode_tui::{
    Asks, FromTui, REST_LIMIT_MS, Rest, Said, ask_for_session, choose_model, conversation,
    directory, from_tui, grant, has_ticket, instruct, is_event_stream, read_session, refusal,
};
use meridian_engine::events::HarnessEvent;
use serde_json::Value;
use server::{describe, other, said};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::io;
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

type Answer = Response<Either<Incoming, Either<Full<Bytes>, Events>>>;

/// Between the TUI and its server.
pub struct Link {
    name: Name,
    server: Rc<Server>,
    /// The hash of what the TUI's password makes of a request's header.
    theirs: String,
    /// For the agent of a conversation that begins here.
    telling: Telling,
    daemon: Asker,
    record: Rc<RefCell<Record>>,
    client: Rc<Client>,
    /// Those that the TUI has used, and whether each is a subagent's. Meridian has nothing to do with those. Whoever needs one
    /// that isn't ready yet waits for that one alone.
    sessions: RefCell<BTreeMap<String, Rc<OnceCell<bool>>>>,
    /// Those that the daemon was told of.
    subagents: RefCell<BTreeSet<String>>,
    is_ending: Cell<bool>,
}

/// How a conversation comes to be here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Comes {
    /// The person begins it, and is in it.
    New,
    /// The person copied another, and isn't in it yet.
    Copied,
    Older,
}

impl Link {
    pub fn new(
        name: Name,
        server: Rc<Server>,
        password: &str,
        telling: Telling,
        daemon: Asker,
        record: Rc<RefCell<Record>>,
        client: Rc<Client>,
    ) -> io::Result<Self> {
        let is_changed = telling.instructions.is_some();
        Ok(Self {
            name,
            server,
            theirs: hash(basic(password)?),
            telling: Telling {
                is_changed,
                ..telling
            },
            daemon,
            record,
            client,
            sessions: RefCell::default(),
            subagents: RefCell::default(),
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
        self.show(native_id, None, false);
        match model.and_then(|model| choose_model(native_id, model)) {
            Some(ask) => self.server.must(ask, "take the model").await,
            None => Ok(()),
        }
    }

    /// One connection of the TUI's, until it closes.
    pub async fn serve(self: Rc<Self>, stream: TcpStream) -> hyper::Result<()> {
        let answer = |request| async { Ok::<_, Infallible>(self.answer(request).await) };
        let connection = hyper::server::conn::http1::Builder::new();
        let connection = connection.serve_connection(TokioIo::new(stream), service_fn(answer));
        connection.with_upgrades().await
    }

    async fn answer(self: &Rc<Self>, mut request: Request<Incoming>) -> Answer {
        let below = self.name.below(request.uri());
        let is_ours = below.is_some_and(|below| {
            *request.uri_mut() = below;
            self.may_pass(&request)
        });
        if !is_ours {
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

    async fn pass_on(self: &Rc<Self>, request: Request<Incoming>) -> io::Result<Answer> {
        let (path, method) = (request.uri().path().to_owned(), request.method().clone());
        if let Some(directory) = request.uri().query().and_then(directory) {
            self.client.is_in(directory);
        }
        let to = conversation(method.as_str(), &path);
        let telling = match from_tui(method.as_str(), &path) {
            FromTui::Pass => {
                let response = self.pass(to, request).await?;
                let is_followed =
                    is_event_stream(method.as_str(), &path) && response.status() == StatusCode::OK;
                return Ok(response.map(|body| match body {
                    Either::Left(events) if is_followed => {
                        Either::Right(Either::Right(self.follow(events)))
                    }
                    body => body,
                }));
            }
            FromTui::Use { native_id, asks } => {
                return self.pass_to(native_id, asks, request).await;
            }
            FromTui::Begin => self.telling.clone(),
            // Asked before it is made, or one would be left behind that nobody was told of.
            FromTui::Copy(of) => self.daemon.telling(of).await?,
        };
        let comes = match path.ends_with("/fork") {
            true => Comes::Copied,
            false => Comes::New,
        };
        let response = self.pass(to, request).await?;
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
            match &session.parent {
                Some(parent) => self.hold_subagent(native_id, parent).await,
                None => self.add(native_id, telling, comes).await?,
            }
            Ok::<_, io::Error>(session.parent.is_some())
        };
        self.session(native_id).get_or_try_init(add).await?;
        Ok(Response::from_parts(head, whole(body)))
    }

    /// `to`: the conversation, if it names one.
    async fn pass(&self, to: Option<&str>, request: Request<Incoming>) -> io::Result<Answer> {
        match to {
            Some(native_id) => {
                let request = gathered(request).await?;
                let theirs = self.client.let_in(native_id, false).await;
                theirs.send(self.forward(request.map(Full::new))).await
            }
            None => self.forward(request).await,
        }
    }

    /// Something that the person wants of this conversation.
    async fn pass_to(
        &self,
        native_id: &str,
        asks: Asks,
        request: Request<Incoming>,
    ) -> io::Result<Answer> {
        let request = gathered(request).await?;
        let says = match asks {
            Asks::Prompt | Asks::Answer => serde_json::from_slice(request.body()),
            _ => Ok(Value::Null),
        };
        // Of one that isn't there OpenCode says so itself.
        let is_there = self.enter(native_id).await?;
        let theirs = self.client.let_in(native_id, asks.is_for_a_turn()).await;
        if is_there && asks.is_for_a_turn() {
            self.show(native_id, None, false);
        }
        theirs.hold(asks, &says.unwrap_or_default()).await;
        theirs.send(self.forward(request.map(Full::new))).await
    }

    fn session(&self, native_id: &str) -> Rc<OnceCell<bool>> {
        let mut sessions = self.sessions.borrow_mut();
        sessions.entry(native_id.to_owned()).or_default().clone()
    }

    /// The conversation goes on here, if it hasn't already. Returns whether there is one.
    async fn enter(&self, native_id: &str) -> io::Result<bool> {
        let add = || async {
            let answer = self.server.ask(ask_for_session(native_id)).await?;
            if said(&answer) == Said::NotThere {
                return Err(None);
            }
            let (status, body) = answer;
            let session = read_session(&body)
                .ok_or_else(|| io::Error::other(describe("say what it is", status, &body)))?;
            match &session.parent {
                Some(parent) => self.hold_subagent(native_id, parent).await,
                None => {
                    let telling = self.daemon.telling(native_id).await?;
                    self.add(native_id, telling, Comes::Older).await?;
                }
            }
            Ok(session.parent.is_some())
        };
        match self.session(native_id).get_or_try_init(add).await {
            Ok(_) => Ok(true),
            Err(None) => Ok(false),
            Err(Some(error)) => Err(error),
        }
    }

    /// It has its instructions and is in the log once this returns.
    async fn add(&self, native_id: &str, telling: Telling, comes: Comes) -> io::Result<()> {
        if let Some(ask) = instruct(native_id, &telling) {
            self.server.must(ask, "take its instructions").await?;
        }
        let Telling { name, told_by, .. } = telling;
        match comes {
            Comes::New => self.show(native_id, told_by.clone(), true),
            Comes::Copied | Comes::Older => self.log(HarnessEvent::ConversationHeld {
                native_id: native_id.to_owned(),
                told_by: told_by.clone(),
                begins: comes == Comes::Copied,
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
    fn show(&self, native_id: &str, told_by: Option<String>, begins: bool) {
        if self.session(native_id).get() != Some(&true) && self.client.show(native_id) {
            self.log(HarnessEvent::ConversationShown {
                native_id: native_id.to_owned(),
                told_by,
                begins,
            });
        }
    }

    /// Only of those that are Meridian's, so of no subagent's. One that begins to work here is known by its parent from then on.
    fn log_what_runs(self: &Rc<Self>, events: impl IntoIterator<Item = HarnessEvent>) {
        for event in events {
            if let HarnessEvent::ConversationActive { native_id, .. } = &event
                && self.session(native_id).get() != Some(&false)
            {
                if !self.subagents.borrow().contains(native_id) {
                    let (link, native_id) = (self.clone(), native_id.clone());
                    spawn_local(async move { link.meet(&native_id).await });
                }
                continue;
            }
            self.log(event);
        }
    }

    /// An agent works in a session that isn't known to be of ours. If it isn't a subagent, OpenCode has begun it by itself, as
    /// for an automation.
    async fn meet(&self, native_id: &str) {
        if let Some(parent) = self.parent(native_id).await {
            self.hold_subagent(native_id, &parent).await;
        }
    }

    async fn parent(&self, native_id: &str) -> Option<String> {
        let answer = self.server.ask(ask_for_session(native_id)).await;
        let (_, session) = answer.ok()?;
        read_session(&session)?.parent
    }

    /// It works for the conversation of ours that its parents lead to, whichever of them is known by now. One that leads to none
    /// is asked about again when it next begins to work.
    async fn hold_subagent(&self, native_id: &str, parent: &str) {
        let mut works_for = parent.to_owned();
        while self.session(&works_for).get() != Some(&false) {
            let Some(parent) = self.parent(&works_for).await else {
                return;
            };
            works_for = parent;
        }
        let native_id = native_id.to_owned();
        if self.subagents.borrow_mut().insert(native_id.clone()) {
            self.log(HarnessEvent::SubagentHeld {
                native_id,
                works_for,
            });
        }
    }

    /// Its answer is of no use: OpenCode asks the person all the same if this comes to nothing.
    fn allow_our_tool(self: &Rc<Self>, event: &str) {
        if let Some(grant) = grant(event) {
            let link = self.clone();
            spawn_local(async move { link.server.ask(grant).await });
        }
    }

    fn log(&self, event: HarnessEvent) {
        let event = LogEvent::Harness(event);
        self.record.borrow_mut().write(vec![event]);
    }

    /// Without what is between the TUI and this program alone.
    async fn forward<B>(&self, mut request: Request<B>) -> io::Result<Answer>
    where
        B: Body + 'static,
        B::Data: Send,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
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
            headers.insert(AUTHORIZATION, self.server.authorization.clone());
        }
        keep_upgrade(headers, to.as_ref());
        let mut response = self.server.send(request).await?;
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

    pub async fn settled(&self) {
        self.client.settled().await;
    }

    /// Ends all that runs in the server, before that is ended. The TUI gets nothing more in.
    pub async fn bring_to_rest(&self) {
        self.is_ending.set(true);
        self.client.end();
        let sessions = self.sessions.take().into_iter();
        let ours = sessions.filter(|(_, is_subagents)| is_subagents.get() == Some(&false));
        let (mut rest, mut asks) = Rest::begin(ours.map(|(id, _)| id).collect());
        let stopped = async {
            loop {
                for ask in std::mem::take(&mut asks) {
                    let id = ask.id.clone();
                    let answer = self.server.ask(ask).await;
                    if let Err(error) = &answer
                        && error.kind() == io::ErrorKind::ConnectionRefused
                    {
                        // It has ended by itself.
                        return;
                    }
                    let said = match &answer {
                        Ok(answer) => said(answer),
                        Err(_) => Said::Unknown,
                    };
                    asks.extend(rest.on_reply(&id, said, self.client.is_giving()));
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

/// Once all of its body is here.
async fn gathered(request: Request<Incoming>) -> io::Result<Request<Bytes>> {
    let (head, body) = request.into_parts();
    let body = body.collect().await.map_err(other)?.to_bytes();
    Ok(Request::from_parts(head, body))
}

fn whole<A, C>(body: Bytes) -> Either<A, Either<Full<Bytes>, C>> {
    Either::Right(Either::Left(Full::new(body)))
}

fn say(status: StatusCode, why: &str) -> Answer {
    let body = refusal(why).to_string();
    let mut response = Response::new(whole(body.into()));
    *response.status_mut() = status;
    let json = HeaderValue::from_static("application/json");
    response.headers_mut().insert(CONTENT_TYPE, json);
    response
}
