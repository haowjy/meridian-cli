//! A connection to another machine: TLS 1.3 in a circuit, which the hub can cut but neither read nor change.
//!
//! # What is said
//!
//! Whoever opened the circuit is TLS's client. There is one choice for everything:
//!
//! | | |
//! |---|---|
//! | Version | TLS 1.3 (RFC 8446) |
//! | Key exchange | ML-KEM-1024, `0x0202` |
//! | Cipher suite | `TLS_AES_256_GCM_SHA384`, `0x1302` |
//! | Signatures, of both sides | ML-DSA-87 with an empty context, `0x0906` |
//! | Certificates, of both sides | raw public keys (RFC 7250), type 2: the `SubjectPublicKeyInfo` of RFC 9881 |
//!
//! The client names type 2 in both extensions, `client_certificate_type` (19) and `server_certificate_type` (20), and the
//! server chooses it in both. The server asks for the client's certificate, and takes no connection without one. A side
//! that offers anything else instead is refused. No connection goes on from an earlier one, and no data goes early.
//!
//! The client offers one application protocol (ALPN), and the server takes only the same:
//! `meridian peer v1 `, the opener's fingerprint, a space, and the fingerprint of the machine that it opened the circuit
//! to, both in lower-case hexadecimal. A fingerprint covers a machine's ID, kind and key (`keys.rs`). Both sides
//! sign the whole handshake with it, so there is a connection only if they mean the same protocol, the same two
//! machines, and the same opener. A hub that sends a circuit back, joins two or gives a wrong name gets none.
//!
//! Each side requires of the key that it is shown that it gives, with the other machine's ID and one of the two kinds,
//! the fingerprint that it trusts. Nothing for that comes from a hub.
//!
//! Once the server has checked the client's key too, it sends one byte of application data, [`TAKEN`]: `0x01`. All
//! this is to take 10 seconds at most, on either side. After it, both sides say what they like, and end with TLS's
//! `close_notify`. Either may still have something to say after the other's.
//!
//! # What may be concluded, and when
//!
//! - **What the hub says of who calls: nothing.** It tells which fingerprint to require.
//! - **When [`accept`] returns**, the other side has proved its key, and in it that it means this machine.
//! - **When [`connect`] returns**, both sides have proved their keys, and the other one has said so. In TLS 1.3 the
//!   client is done before the server has judged the client's key. So a client that spoke at once wouldn't know whether
//!   its request was taken or refused. `connect` waits for the byte, which costs one more way there and back.
//! - **When either fails**, nothing of the caller's has left, and nobody has acted on it. Why it failed is a hint for a
//!   person: the hub can cause any of these reasons.
//! - **A [`Peer`] ends in one of two ways.** Reading returns no bytes: the other side has said that this is the end. Or it
//!   was [cut off](CutOff), by the hub or because the other side was dropped without `shutdown`, and then nothing is known
//!   of what arrived. It stays the one it was. What the hub gives as the reason isn't passed on: a caller that
//!   believed "it isn't there" would send again what has been acted on.
//! - **What was written may not have arrived**, even after `shutdown`. Only an answer says so.
//!
//! **`connect` and `accept` take a `Trusted`**, an ID and the fingerprint its owner approved. An `Identity` would do
//! as well and come from the hub.
//!
//! **Every failed proof is one failure, `Failed::Unproven`, and its text advises nothing.** A machine with a new key
//! looks the same as a hub that interferes, and a person who trusts the new key then trusts the attacker.

use super::frame::CircuitEnd;
use super::keys::{Device, Fingerprint, Kind, SigningKey, VerifyKey};
use super::stream::{Circuits, Incoming, Stream};
use crate::transport::error;
use std::fmt;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::time::timeout;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::client::{AlwaysResolvesClientRawPublicKeys, Resumption};
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use tokio_rustls::rustls::server::{AlwaysResolvesServerRawPublicKeys, NoServerSessionStorage};
use tokio_rustls::rustls::sign::{self, CertifiedKey};
use tokio_rustls::rustls::version::TLS13;
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig,
    SignatureAlgorithm, SignatureScheme,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

/// For the whole beginning.
const LIMIT: Duration = Duration::from_secs(10);
/// The server's first byte: it has checked the client's key.
const TAKEN: u8 = 1;

/// Another machine, as this one's owner approved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trusted {
    pub machine_id: String,
    pub fingerprint: Fingerprint,
}

/// Why there is no connection.
#[derive(Debug)]
pub enum Failed {
    /// The circuit is over, as the hub says.
    Circuit(CircuitEnd),
    /// It would be a connection with this machine itself.
    Itself,
    /// The other side didn't prove that it is the trusted machine, or doesn't take this one for the one that it trusts.
    /// An honest machine with a new key does the same as a hub that interferes, so this never says which it was.
    /// What it holds is for a log.
    Unproven(io::Error),
    Late,
}

impl Failed {
    fn of(problem: io::Error) -> Self {
        match CircuitEnd::of(&problem) {
            // It has said something first, and left in the middle of the beginning.
            None | Some(CircuitEnd::Done) => Self::Unproven(problem),
            Some(end) => Self::Circuit(end),
        }
    }
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Circuit(end) => return end.fmt(f),
            Self::Itself => "a machine doesn't connect to itself",
            Self::Unproven(_) => {
                "it couldn't be proved that this is the trusted machine. Its key or its version may have changed, or the \
                 hub or something else on the way may be interfering"
            }
            Self::Late => "the other machine doesn't answer",
        })
    }
}

impl std::error::Error for Failed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unproven(problem) => Some(problem),
            _ => None,
        }
    }
}

/// How a [`Peer`] ends when the other side didn't say that it is the end: in an [`io::Error`] of the kind
/// `ConnectionReset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutOff;

impl fmt::Display for CutOff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the connection to the other machine was cut off, and it isn't known what arrived there")
    }
}

impl std::error::Error for CutOff {}

impl From<CutOff> for io::Error {
    fn from(cut: CutOff) -> Self {
        Self::new(io::ErrorKind::ConnectionReset, cut)
    }
}

/// This machine's key as TLS wants it.
struct Signer(Arc<SigningKey>);

impl fmt::Debug for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("this machine's key")
    }
}

impl sign::SigningKey for Signer {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn sign::Signer>> {
        let is_offered = offered.contains(&SignatureScheme::ML_DSA_87);
        is_offered.then(|| Box::new(Self(self.0.clone())) as _)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::from(0)
    }
}

impl sign::Signer for Signer {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let signature = self.0.sign_tls(message);
        let signature = signature.ok_or_else(|| Error::General("not for TLS".to_owned()))?;
        Ok(signature.as_ref().to_vec())
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ML_DSA_87
    }
}

/// The other side must have the key of this machine.
#[derive(Debug)]
struct Required(Trusted);

impl Required {
    fn check_key(&self, shown: &CertificateDer<'_>) -> Result<VerifyKey, Error> {
        let Trusted {
            machine_id,
            fingerprint,
        } = &self.0;
        let key = VerifyKey::from_spki(shown);
        let key = key.filter(|key| fingerprint.kind_of(machine_id, key).is_some());
        key.ok_or(CertificateError::ApplicationVerificationFailure.into())
    }

    fn check_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let key = self.check_key(shown)?;
        let is_it = signed.scheme == SignatureScheme::ML_DSA_87
            && key.is_tls_signed(message, signed.signature());
        let valid = is_it.then(HandshakeSignatureValid::assertion);
        valid.ok_or(CertificateError::BadSignature.into())
    }
}

fn no_tls12() -> Result<HandshakeSignatureValid, Error> {
    Err(Error::General("only TLS 1.3 is spoken here".to_owned()))
}

impl ServerCertVerifier for Required {
    fn verify_server_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check_key(shown)
            .map(|_| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, shown, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_87]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

impl ClientCertVerifier for Required {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check_key(shown)
            .map(|_| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_signature(message, shown, signed)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_87]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

fn provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![aws_lc_rs::kx_group::MLKEM1024];
    provider.cipher_suites = vec![aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384];
    Arc::new(provider)
}

fn certified(key: &Arc<SigningKey>) -> Arc<CertifiedKey> {
    let shown = CertificateDer::from(key.verify_key().to_spki());
    Arc::new(CertifiedKey::new(
        vec![shown],
        Arc::new(Signer(key.clone())),
    ))
}

/// What both sides must believe, as an application protocol.
pub(super) fn meant(opener: &Fingerprint, other: &Fingerprint) -> Vec<u8> {
    format!("meridian peer v1 {opener} {other}").into_bytes()
}

fn client(key: &Arc<SigningKey>, trusted: &Trusted, meant: Vec<u8>) -> ClientConfig {
    let required = Arc::new(Required(trusted.clone()));
    let shown = AlwaysResolvesClientRawPublicKeys::new(certified(key));
    let mut config = ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .expect("all of these go with TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(required)
        .with_client_cert_resolver(Arc::new(shown));
    config.resumption = Resumption::disabled();
    config.enable_sni = false;
    config.alpn_protocols = vec![meant];
    config
}

fn server(key: &Arc<SigningKey>, trusted: &Trusted, meant: Vec<u8>) -> ServerConfig {
    let required = Arc::new(Required(trusted.clone()));
    let shown = AlwaysResolvesServerRawPublicKeys::new(certified(key));
    let mut config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&TLS13])
        .expect("all of these go with TLS 1.3")
        .with_client_cert_verifier(required)
        .with_cert_resolver(Arc::new(shown));
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.alpn_protocols = vec![meant];
    config
}

/// `rustls` lets it pass when one side names no protocol at all.
fn check_meant(chosen: Option<&[u8]>, meant: &[u8]) -> io::Result<()> {
    match chosen == Some(meant) {
        true => Ok(()),
        false => Err(io::Error::other(Error::NoApplicationProtocol)),
    }
}

async fn connect_over<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    own: &Device,
    trusted: &Trusted,
) -> io::Result<TlsStream<S>> {
    let meant = meant(&own.identity.fingerprint(), &trusted.fingerprint);
    let config = Arc::new(client(&own.key, trusted, meant.clone()));
    // TLS wants a name, and this one is neither sent nor checked.
    let name = ServerName::try_from("peer.invalid").expect("a name");
    let mut stream = TlsConnector::from(config).connect(name, stream).await?;
    check_meant(stream.get_ref().1.alpn_protocol(), &meant)?;
    match stream.read_u8().await? {
        TAKEN => Ok(stream.into()),
        _ => Err(error(
            io::ErrorKind::InvalidData,
            "it doesn't begin as it should",
        )),
    }
}

async fn accept_over<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    own: &Device,
    trusted: &Trusted,
) -> io::Result<TlsStream<S>> {
    let meant = meant(&trusted.fingerprint, &own.identity.fingerprint());
    let config = Arc::new(server(&own.key, trusted, meant.clone()));
    let mut stream = TlsAcceptor::from(config).accept(stream).await?;
    check_meant(stream.get_ref().1.alpn_protocol(), &meant)?;
    stream.write_u8(TAKEN).await?;
    stream.flush().await?;
    Ok(stream.into())
}

/// Two machines never share a key, and a hub could join the two ends of one that did.
fn check_other(own: &Device, trusted: &Trusted) -> Result<(), Failed> {
    let Trusted {
        machine_id,
        fingerprint,
    } = trusted;
    let is_itself = own.identity.machine_id == *machine_id
        || fingerprint
            .kind_of(machine_id, own.key.verify_key())
            .is_some();
    (!is_itself).then_some(()).ok_or(Failed::Itself)
}

async fn within(
    trusted: &Trusted,
    what: impl Future<Output = io::Result<TlsStream<Stream>>>,
) -> Result<Peer, Failed> {
    let stream = timeout(LIMIT, what).await.map_err(|_| Failed::Late)?;
    let stream = stream.map_err(Failed::of)?;
    let Trusted {
        machine_id,
        fingerprint,
    } = trusted;
    let shown = stream.get_ref().1.peer_certificates();
    let key = shown.and_then(|it| VerifyKey::from_spki(it.first()?));
    let kind = key.and_then(|key| fingerprint.kind_of(machine_id, &key));
    Ok(Peer {
        machine_id: machine_id.clone(),
        kind: kind.ok_or_else(|| Failed::Unproven(io::Error::other("it shows no key")))?,
        stream,
        end: None,
    })
}

/// A connection to this machine, and to no other. `own` is what this machine enrolled with.
pub async fn connect(circuits: &Circuits, own: &Device, trusted: &Trusted) -> Result<Peer, Failed> {
    check_other(own, trusted)?;
    let circuit = circuits.open(&trusted.machine_id);
    let circuit = circuit.map_err(Failed::Circuit)?;
    within(trusted, connect_over(circuit, own, trusted)).await
}

/// Take a circuit that came in, if whoever opened it is this machine.
pub async fn accept(incoming: Incoming, own: &Device, trusted: &Trusted) -> Result<Peer, Failed> {
    check_other(own, trusted)?;
    if incoming.from() != trusted.machine_id {
        let other = "the hub says that it comes from another machine";
        return Err(Failed::Unproven(io::Error::other(other)));
    }
    within(trusted, accept_over(incoming.accept(), own, trusted)).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The other side has said all it wanted. Writing goes on.
    Said,
    Cut,
}

/// A connection to another machine, on which both have proved who they are. Say with `shutdown` that nothing more
/// comes: when it is only dropped, the other side takes what it has for cut off. Reading goes on after `shutdown`, and
/// should, until the other side's end: dropping it earlier can lose what is still on its way there.
pub struct Peer {
    machine_id: String,
    kind: Kind,
    stream: TlsStream<Stream>,
    /// The first one that was seen. TLS forgets some of them.
    end: Option<End>,
}

impl Peer {
    /// The trusted machine that this is.
    pub fn machine_id(&self) -> &str {
        &self.machine_id
    }

    /// Its fingerprint says it, and so whoever trusted that. No hub does.
    pub fn kind(&self) -> Kind {
        self.kind
    }

    fn cut<T>(&mut self) -> Poll<io::Result<T>> {
        self.end = self.end.or(Some(End::Cut));
        Poll::Ready(Err(CutOff.into()))
    }

    fn poll_writing<T>(
        &mut self,
        context: &mut Context<'_>,
        write: impl FnOnce(Pin<&mut TlsStream<Stream>>, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if self.end == Some(End::Cut) {
            return self.cut();
        }
        match write(Pin::new(&mut self.stream), context) {
            Poll::Ready(Err(_)) => self.cut(),
            written => written,
        }
    }
}

impl AsyncRead for Peer {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.end {
            Some(End::Said) => return Poll::Ready(Ok(())),
            Some(End::Cut) => return self.cut(),
            None if buffer.remaining() == 0 => return Poll::Ready(Ok(())),
            None => {}
        }
        let before = buffer.filled().len();
        match Pin::new(&mut self.stream).poll_read(context, buffer) {
            Poll::Ready(Ok(())) => {
                if buffer.filled().len() == before {
                    self.end = Some(End::Said);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(_)) => self.cut(),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncWrite for Peer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_writing(context, |stream, context| stream.poll_write(context, bytes))
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_writing(context, |stream, context| stream.poll_flush(context))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_writing(context, |stream, context| stream.poll_shutdown(context))
    }
}

#[cfg(test)]
mod tests;
