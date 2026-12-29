//! What this program asks of OpenCode's server, and how the TUI's requests get there. Each has a connection of its own, and none
//! is ever repeated.

use crate::shim::proxy::ASK_LIMIT;
use crate::transport::error;
use data_encoding::BASE64;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderValue};
use hyper::{Request, Response, StatusCode, client};
use hyper_util::rt::TokioIo;
use meridian_engine::adapter::HttpRequest;
use meridian_engine::adapter::opencode_tui::{
    Said, USER, ask_for_events, ask_for_plugins, is_ready,
};
use serde_json::Value;
use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, timeout};

/// How long a TUI waits for the models of a server that has just begun. It takes about a second.
const READY_LIMIT: Duration = Duration::from_secs(5);
const LOOK_AGAIN: Duration = Duration::from_millis(20);

pub struct Server {
    port: u16,
    /// What its password makes of a request's header.
    pub authorization: HeaderValue,
}

/// By this both sides say who they are.
pub fn basic(password: &str) -> io::Result<HeaderValue> {
    let both = BASE64.encode(format!("{USER}:{password}").as_bytes());
    let mut header = HeaderValue::from_str(&format!("Basic {both}")).map_err(io::Error::other)?;
    header.set_sensitive(true);
    Ok(header)
}

impl Server {
    pub fn new(port: u16, password: &str) -> io::Result<Self> {
        let authorization = basic(password)?;
        Ok(Self {
            port,
            authorization,
        })
    }

    /// Until then a TUI finds no model, and asks the person to sign in instead of sending their prompt.
    pub async fn is_ready(&self) {
        let limit = Instant::now() + READY_LIMIT;
        while Instant::now() < limit {
            match self.ask(ask_for_plugins()).await {
                Ok(answer) if !is_ready(said(&answer)) => {}
                _ => return,
            }
            sleep(LOOK_AGAIN).await;
        }
    }

    pub async fn send<B>(&self, mut request: Request<B>) -> io::Result<Response<Incoming>>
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

    /// All that happens there, as it happens.
    pub async fn events(&self) -> io::Result<Incoming> {
        let ask = ask_for_events();
        let request = Request::builder()
            .method(ask.method.as_str())
            .uri(ask.path)
            .header(AUTHORIZATION, self.authorization.clone())
            .body(Full::new(Bytes::new()));
        let response = self.send(request.map_err(other)?).await?;
        match response.status() {
            StatusCode::OK => Ok(response.into_body()),
            status => Err(io::Error::other(format!(
                "OpenCode tells of no events (HTTP {status})"
            ))),
        }
    }

    /// Something of our own.
    pub async fn ask(&self, ask: HttpRequest) -> io::Result<(StatusCode, Value)> {
        self.ask_within(ask, ASK_LIMIT).await
    }

    /// A body that isn't JSON is a string, and an empty one is null.
    pub async fn ask_within(
        &self,
        ask: HttpRequest,
        limit: Duration,
    ) -> io::Result<(StatusCode, Value)> {
        let body = ask.body.map(|it| it.to_string()).unwrap_or_default();
        let request = Request::builder()
            .method(ask.method.as_str())
            .uri(ask.path)
            .header(AUTHORIZATION, self.authorization.clone())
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
            let seconds = limit.as_secs();
            let problem = format!("OpenCode didn't answer in {seconds} seconds. Try again");
            error(io::ErrorKind::TimedOut, problem)
        };
        timeout(limit, answered).await.map_err(late)?
    }

    pub async fn must(&self, ask: HttpRequest, what: &str) -> io::Result<()> {
        match self.ask(ask).await? {
            (StatusCode::NO_CONTENT, _) => Ok(()),
            (status, body) => Err(io::Error::other(describe(what, status, &body))),
        }
    }
}

pub fn said((status, body): &(StatusCode, Value)) -> Said<'_> {
    Said::of(status.as_u16(), body)
}

pub fn describe(what: &str, status: StatusCode, body: &Value) -> String {
    let why = body["message"].as_str().unwrap_or("no reason given");
    format!("OpenCode didn't {what} for this conversation: {why} (HTTP {status})")
}

pub fn other(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(error)
}
