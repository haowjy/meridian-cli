//! A connection between a machine and a hub, from either end: TCP, TLS unless both are on this machine, and
//! frames in a WebSocket.
//!
//! **The connection to the hub takes little ahead of what is sent** (`platform::limit_unsent`). With the system's own
//! buffers, a ping behind a large upload on a slow link is answered too late, and the connection is dropped.
//!
//! **Silence is measured in bytes at the TCP connection** (`Heard`), below TLS and frames. Pings are WebSocket's own,
//! and a hub answers them only while it reads.

use super::circuit::Said;
use super::frame::{self, Closed, MAX_FRAME, PATH, Refusal};
use crate::platform;
use crate::transport::error;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio_rustls::rustls::server::NoServerSessionStorage;
use tokio_rustls::rustls::version::TLS13;
use tokio_rustls::rustls::{
    self, AlertDescription, CertificateError, ClientConfig, RootCertStore, ServerConfig,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::http::header::ORIGIN;
use tokio_tungstenite::tungstenite::http::uri::{Scheme, Uri};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async_with_config, client_async_with_config};

/// How long the other side has to say that it closes too.
const CLOSE_LIMIT: Duration = Duration::from_secs(2);
/// How long the other side may take for one frame. It has [`MAX_FRAME`] at most, so whoever needs longer takes nothing.
const SEND_LIMIT: Duration = Duration::from_secs(60);

trait Duplex: AsyncRead + AsyncWrite + Unpin {}
impl<T: AsyncRead + AsyncWrite + Unpin> Duplex for T {}

type WebSocket = WebSocketStream<Box<dyn Duplex>>;

/// Notes when bytes come, below TLS and frames: half of a long frame shows that the other side lives.
struct Heard {
    tcp: TcpStream,
    last: Rc<Cell<Instant>>,
}

impl AsyncRead for Heard {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let read = Pin::new(&mut self.tcp).poll_read(context, buffer);
        if buffer.filled().len() > before {
            self.last.set(Instant::now());
        }
        read
    }
}

impl AsyncWrite for Heard {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(context)
    }
}

/// Why a connection is over.
#[derive(Debug)]
pub enum Ended {
    /// The other side said why.
    Closed(Closed),
    /// What it sent is no frame.
    BadFrame,
    /// It isn't the hub it should be.
    WrongHub,
    /// No hub can be where it was looked for, whoever is away or not.
    WrongAddress(String),
    /// The certificate that is to be trusted can't be read.
    WrongCaCert(String),
    Broken(io::Error),
}

impl Ended {
    /// See [`Closed::is_lasting`].
    pub fn is_lasting(&self) -> bool {
        match self {
            Self::Closed(closed) => closed.is_lasting(),
            Self::BadFrame | Self::WrongHub => true,
            // The owner may put it right at any time, on either machine.
            Self::WrongAddress(_) | Self::WrongCaCert(_) | Self::Broken(_) => false,
        }
    }
}

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed(Closed { code, reason }) if reason.is_empty() => {
                write!(f, "the hub closed the connection with code {code}")
            }
            Self::Closed(Closed { reason, .. }) => f.write_str(reason),
            Self::BadFrame => f.write_str("what it sent can't be read"),
            Self::WrongHub => f.write_str("this is another hub than the one that was joined"),
            Self::WrongAddress(why) | Self::WrongCaCert(why) => f.write_str(why),
            Self::Broken(error) => write!(f, "{error}"),
        }
    }
}

impl From<io::Error> for Ended {
    fn from(error: io::Error) -> Self {
        Self::Broken(error)
    }
}

impl From<tungstenite::Error> for Ended {
    fn from(problem: tungstenite::Error) -> Self {
        match problem {
            tungstenite::Error::Io(problem) => Self::Broken(problem),
            // The other side was killed, or the network was cut.
            tungstenite::Error::Protocol(
                ProtocolError::ResetWithoutClosingHandshake | ProtocolError::SendAfterClosing,
            ) => Self::Broken(io::ErrorKind::ConnectionReset.into()),
            tungstenite::Error::Capacity(_)
            | tungstenite::Error::Protocol(_)
            | tungstenite::Error::Utf8 => Self::BadFrame,
            other => Self::Broken(io::Error::other(other)),
        }
    }
}

pub struct Sender(SplitSink<WebSocket, Message>);

/// What one WebSocket message holds.
pub enum Received<T> {
    Frame(T),
    /// For [`frame::decode_data`].
    Data(tungstenite::Bytes),
}

pub struct Receiver {
    stream: SplitStream<WebSocket>,
    heard: Rc<Cell<Instant>>,
}

pub struct Socket {
    pub sender: Sender,
    pub receiver: Receiver,
}

impl Socket {
    fn new(stream: WebSocket, heard: Rc<Cell<Instant>>) -> Self {
        let (sink, stream) = stream.split();
        Self {
            sender: Sender(sink),
            receiver: Receiver { stream, heard },
        }
    }

    /// Say why, and wait a moment until it is heard: closing with something unread would throw it away.
    pub async fn close(mut self, closed: Closed) {
        let frame = CloseFrame {
            code: CloseCode::from(closed.code),
            reason: closed.reason.into(),
        };
        let say = async {
            if self
                .sender
                .0
                .send(Message::Close(Some(frame)))
                .await
                .is_ok()
            {
                while let Some(Ok(_)) = self.receiver.stream.next().await {}
            }
        };
        let _ = timeout(CLOSE_LIMIT, say).await;
    }
}

impl Receiver {
    /// When the last byte came.
    pub fn heard(&self) -> Instant {
        self.heard.get()
    }

    /// Returns once nothing has come for this long.
    pub fn silence(&self, limit: Duration) -> impl Future<Output = ()> + use<> {
        let heard = self.heard.clone();
        async move {
            while heard.get().elapsed() < limit {
                tokio::time::sleep_until((heard.get() + limit).into()).await;
            }
        }
    }

    /// A frame. Bytes of a circuit end the connection, as from somebody who was told of none. Safe in a
    /// `select!`. While it is waited for, pings are answered too.
    pub async fn receive<T: DeserializeOwned>(&mut self) -> Result<T, Ended> {
        match self.receive_any().await? {
            Received::Frame(frame) => Ok(frame),
            Received::Data(_) => Err(Ended::BadFrame),
        }
    }

    /// The same, where there may be circuits.
    pub async fn receive_any<T: DeserializeOwned>(&mut self) -> Result<Received<T>, Ended> {
        loop {
            let message = self.stream.next().await.transpose()?;
            match message {
                Some(Message::Text(text)) => {
                    let frame = frame::decode(&text).map(Received::Frame);
                    return frame.ok_or(Ended::BadFrame);
                }
                Some(Message::Binary(bytes)) => return Ok(Received::Data(bytes)),
                Some(Message::Ping(_) | Message::Pong(_)) => {}
                Some(Message::Close(Some(CloseFrame { code, reason }))) => {
                    let (code, reason) = (code.into(), reason.to_string());
                    return Err(Ended::Closed(Closed { code, reason }));
                }
                Some(Message::Frame(_)) => return Err(Ended::BadFrame),
                Some(Message::Close(None)) | None => {
                    let gone = error(io::ErrorKind::UnexpectedEof, "the connection ended");
                    return Err(Ended::Broken(gone));
                }
            }
        }
    }
}

fn message(frame: &impl Serialize) -> Message {
    let text = frame::encode(frame).expect("what goes in a frame was checked to fit");
    Message::text(text)
}

impl Sender {
    pub async fn send(&mut self, frame: &impl Serialize) -> Result<(), Ended> {
        Ok(self.0.send(message(frame)).await?)
    }

    /// Send what is put in the outbox, and between that one frame of `data` at a time, which is asked for only
    /// once it can go. Returns why to close as soon as that is there, also in the middle of a frame, since the
    /// other side may have stopped reading.
    pub async fn work(
        &mut self,
        outbox: &Outbox,
        mut data: impl FnMut() -> Option<Data>,
    ) -> Result<Refusal, Ended> {
        let send = async {
            loop {
                let first = outbox.first.borrow_mut().pop_front();
                let Some(message) = first.or_else(|| Some(data()?.0)) else {
                    outbox.wake.notified().await;
                    continue;
                };
                match timeout(SEND_LIMIT, self.0.send(message)).await {
                    Ok(sent) => sent?,
                    Err(_) => return Ok(Refusal::TooSlow),
                }
            }
        };
        tokio::select! {
            biased;
            refusal = outbox.closed() => Ok(refusal),
            ended = send => ended,
        }
    }
}

/// What goes ahead of data on one connection.
#[derive(Default)]
pub struct Outbox {
    first: RefCell<VecDeque<Message>>,
    closing: Cell<Option<Refusal>>,
    closes: Notify,
    wake: Notify,
}

impl Outbox {
    pub fn say(&self, frame: &impl Serialize) {
        self.first.borrow_mut().push_back(message(frame));
        self.wake.notify_one();
    }

    /// Ask whether the other side is there. Any byte of its answer will do.
    pub fn ping(&self) {
        let ping = Message::Ping(Vec::new().into());
        self.first.borrow_mut().push_back(ping);
        self.wake.notify_one();
    }

    /// Only the first reason counts.
    pub fn close(&self, refusal: Refusal) {
        let first = self.closing.get().unwrap_or(refusal);
        self.closing.set(Some(first));
        self.closes.notify_one();
    }

    async fn closed(&self) -> Refusal {
        loop {
            if let Some(refusal) = self.closing.get() {
                return refusal;
            }
            self.closes.notified().await;
        }
    }

    /// There is new data.
    pub fn wake(&self) {
        self.wake.notify_one();
    }
}

/// A frame that waits for what goes first.
pub struct Data(pub(super) Message);

impl Data {
    pub fn length(&self) -> usize {
        self.0.len()
    }
}

pub fn data(frame: &impl Serialize) -> Data {
    Data(message(frame))
}

impl<T: Serialize> From<Said<T>> for Data {
    fn from(said: Said<T>) -> Self {
        match said {
            Said::Frame(frame) => data(&frame),
            Said::Data(message) => Self(Message::binary(message)),
        }
    }
}

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME))
        .max_frame_size(Some(MAX_FRAME))
        // Every connection has one, and by default it takes 128 KiB.
        .read_buffer_size(8 << 10)
        .write_buffer_size(0)
        .max_write_buffer_size(4 * MAX_FRAME)
}

/// Every key exchange here holds against a quantum computer, so one side that has none is refused.
fn provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![
        aws_lc_rs::kx_group::X25519MLKEM768,
        aws_lc_rs::kx_group::SECP256R1MLKEM768,
        aws_lc_rs::kx_group::SECP384R1MLKEM1024,
        aws_lc_rs::kx_group::MLKEM1024,
        aws_lc_rs::kx_group::MLKEM768,
    ];
    Arc::new(provider)
}

/// A server's certificate, with those above it, and its key, both in PEM.
pub fn acceptor(certificates: &Path, key: &Path) -> io::Result<TlsAcceptor> {
    let problem = |path: &Path, why: String| {
        error(
            io::ErrorKind::InvalidData,
            format!("{}: {why}", path.display()),
        )
    };
    let chain = CertificateDer::pem_file_iter(certificates).and_then(Iterator::collect);
    let chain: Vec<_> = chain.map_err(|error| problem(certificates, error.to_string()))?;
    let secret = PrivateKeyDer::from_pem_file(key);
    let secret = secret.map_err(|error| problem(key, error.to_string()))?;
    let config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .and_then(|it| it.with_no_client_auth().with_single_cert(chain, secret));
    let mut config = config.map_err(|error| problem(certificates, error.to_string()))?;
    // Connections last for days, so taking an old one up again saves nothing.
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

fn heard(tcp: TcpStream) -> io::Result<(Heard, Rc<Cell<Instant>>)> {
    tcp.set_nodelay(true)?;
    platform::limit_unsent(&tcp)?;
    let last = Rc::new(Cell::new(Instant::now()));
    let heard = last.clone();
    Ok((Heard { tcp, last }, heard))
}

/// The hub's end. The caller limits how long it may take.
pub async fn accept(tcp: TcpStream, tls: Option<TlsAcceptor>) -> Result<Socket, Ended> {
    let (stream, heard) = heard(tcp)?;
    let stream: Box<dyn Duplex> = match tls {
        Some(tls) => Box::new(tls.accept(stream).await?),
        None => Box::new(stream),
    };
    let check = |request: &Request, response: Response| {
        let status = if request.uri().path() != PATH {
            StatusCode::NOT_FOUND
        } else if request.headers().contains_key(ORIGIN) {
            // A page in a browser on this machine can reach a hub that listens only here.
            StatusCode::FORBIDDEN
        } else {
            return Ok(response);
        };
        let mut refused = ErrorResponse::new(None);
        *refused.status_mut() = status;
        Err(refused)
    };
    let stream = accept_hdr_async_with_config(stream, check, Some(config())).await?;
    Ok(Socket::new(stream, heard))
}

/// Where a hub is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

impl Address {
    /// `wss://hub.example.com`, with a port or a path if need be. `ws://` leads only to this machine.
    pub fn parse(text: &str) -> Result<Self, String> {
        let bad = |why: &str| Err(format!("{text} is no hub's address: {why}"));
        let Ok(uri) = text.parse::<Uri>() else {
            return bad("it isn't a URL");
        };
        let secure = match uri.scheme().map(Scheme::as_str) {
            Some("wss" | "https") => true,
            Some("ws" | "http") => false,
            _ => return bad("it begins with wss://, or with ws:// for a hub on this machine"),
        };
        let host = uri.host().unwrap_or_default();
        if host.is_empty() || uri.query().is_some() {
            return bad("it is a host, and a port or a path if need be");
        }
        Ok(Self {
            secure,
            host: host.to_owned(),
            port: uri.port_u16().unwrap_or(if secure { 443 } else { 80 }),
            path: uri.path().trim_end_matches('/').to_owned(),
        })
    }
}

/// Reads the system's certificates, which can take some milliseconds.
fn connector(more: Option<&Path>) -> Result<TlsConnector, Ended> {
    let mut roots = RootCertStore::empty();
    let system = rustls_native_certs::load_native_certs();
    roots.add_parsable_certificates(system.certs);
    if let Some(path) = more {
        let problem = |why: String| Ended::WrongCaCert(format!("{}: {why}", path.display()));
        let certificates = CertificateDer::pem_file_iter(path);
        let before = roots.len();
        for it in certificates.map_err(|error| problem(error.to_string()))? {
            let it = it.map_err(|error| problem(error.to_string()))?;
            roots.add(it).map_err(|error| problem(error.to_string()))?;
        }
        if roots.len() == before {
            return Err(problem("there is no certificate in it".to_owned()));
        }
    }
    let config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

/// What is wrong with the other side's certificate, if that is why there is no connection.
pub fn certificate_problem(problem: &io::Error) -> Option<String> {
    match problem.get_ref()?.downcast_ref()? {
        rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer) => {
            Some("it isn't signed by anyone this machine trusts".to_owned())
        }
        rustls::Error::InvalidCertificate(CertificateError::Other(why))
            if why.to_string().contains("CaUsedAsEndEntity") =>
        {
            let why =
                "it is made to sign others, not for a server (basicConstraints must be CA:FALSE)";
            Some(why.to_owned())
        }
        rustls::Error::InvalidCertificate(why) => Some(why.to_string()),
        _ => None,
    }
}

/// Says what the other side lacks when that is why it refused.
fn explain(problem: io::Error) -> io::Error {
    let inner = problem.get_ref().and_then(|it| it.downcast_ref());
    let lacks = matches!(
        inner,
        Some(
            rustls::Error::PeerIncompatible(_)
                | rustls::Error::AlertReceived(
                    AlertDescription::HandshakeFailure | AlertDescription::ProtocolVersion
                )
        )
    );
    match lacks {
        true => error(
            io::ErrorKind::Unsupported,
            format!("it has no TLS 1.3 with a post-quantum key exchange ({problem})"),
        ),
        false => problem,
    }
}

fn why_no_tls(problem: io::Error) -> Ended {
    let inner = problem.get_ref().and_then(|it| it.downcast_ref());
    if matches!(inner, Some(rustls::Error::InvalidMessage(_))) {
        let why = "what answers there has no TLS. A hub without it, on this machine, is at ws://";
        return Ended::WrongAddress(why.to_owned());
    }
    // A hub without TLS does this, and so does a tunnel whose other end is away.
    if problem.kind() == io::ErrorKind::UnexpectedEof {
        let why = "what answers there ended the connection before there was TLS. If it goes on doing so, it may be a hub \
                   without TLS, which is at ws://";
        return Ended::Broken(error(problem.kind(), why));
    }
    Ended::Broken(explain(problem))
}

fn why_no_websocket(problem: tungstenite::Error) -> Ended {
    match problem {
        tungstenite::Error::Http(answer) => {
            let status = answer.status();
            match status.is_server_error() {
                // Of a proxy whose hub is away.
                true => Ended::Broken(io::Error::other(format!("it answers HTTP {status}"))),
                false => Ended::WrongAddress(format!(
                    "what answers there isn't a Meridian hub (HTTP {status})"
                )),
            }
        }
        tungstenite::Error::Protocol(ProtocolError::HandshakeIncomplete) => {
            Ended::Broken(io::ErrorKind::ConnectionReset.into())
        }
        tungstenite::Error::Protocol(_)
        | tungstenite::Error::HttpFormat(_)
        | tungstenite::Error::Utf8 => {
            let why = "what answers there doesn't speak HTTP. If the hub has TLS, it is at wss://";
            Ended::WrongAddress(why.to_owned())
        }
        other => other.into(),
    }
}

/// The machine's end. `certificates` are trusted besides the system's. The caller limits how long it may take.
pub async fn connect(address: &Address, certificates: Option<&Path>) -> Result<Socket, Ended> {
    let Address {
        secure,
        host,
        port,
        path,
    } = address;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let tcp = if *secure {
        TcpStream::connect((bare, *port)).await?
    } else {
        let found = lookup_host((bare, *port)).await?;
        let own: Vec<_> = found.filter(|it| it.ip().is_loopback()).collect();
        if own.is_empty() {
            let why = format!("{host} is another machine, so its hub needs wss://");
            return Err(Ended::WrongAddress(why));
        }
        TcpStream::connect(&own[..]).await?
    };
    let (stream, heard) = heard(tcp)?;
    let stream: Box<dyn Duplex> = if *secure {
        let certificates = certificates.map(Path::to_owned);
        let connector = tokio::task::spawn_blocking(move || connector(certificates.as_deref()));
        let connector = connector.await.map_err(io::Error::other)??;
        let name = ServerName::try_from(bare.to_owned()).map_err(io::Error::other)?;
        let secured = connector.connect(name, stream).await;
        Box::new(secured.map_err(why_no_tls)?)
    } else {
        Box::new(stream)
    };
    let scheme = if *secure { "wss" } else { "ws" };
    let url = format!("{scheme}://{host}:{port}{path}{PATH}");
    let upgraded = client_async_with_config(url, stream, Some(config())).await;
    let (stream, _) = upgraded.map_err(why_no_websocket)?;
    Ok(Socket::new(stream, heard))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Tokio's clock is stopped, and goes on by itself while nothing but time is waited for.
    #[tokio::test(start_paused = true)]
    async fn whoever_takes_nothing_is_given_up() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("ws://{}", listener.local_addr().unwrap());
        let address = Address::parse(&address).unwrap();
        let hub = async { accept(listener.accept().await.unwrap().0, None).await };
        let (hub, machine) = tokio::join!(hub, connect(&address, None));
        let (mut hub, _reads_nothing) = (hub.unwrap(), machine.unwrap());
        let begun = tokio::time::Instant::now();
        let text = "a".repeat(MAX_FRAME / 2);
        let outbox = Outbox::default();
        let ended = hub.sender.work(&outbox, || Some(data(&text))).await;
        assert_eq!(ended.unwrap(), Refusal::TooSlow);
        assert!(begun.elapsed() >= SEND_LIMIT);
    }
}
