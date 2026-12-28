//! A connection to another machine: TLS 1.3 in a circuit, which the hub can cut but neither read nor change.
//!
//! # What is said
//!
//! Whoever opened the circuit is TLS's client. There is one choice for everything: key exchange with ML-KEM-1024,
//! `TLS_AES_256_GCM_SHA384`, and on both sides a raw public key (RFC 7250) of ML-DSA-87 (RFC 9881), with which that side
//! signs. A side that offers anything else instead is refused. No connection goes on from an earlier one, and no
//! data goes early.
//!
//! The client offers one application protocol (ALPN), and the server takes only the same:
//! `meridian peer v1 `, the opener's fingerprint, a space, and the fingerprint of the machine that it opened the circuit
//! to, both in lower-case hexadecimal. A fingerprint covers a machine's ID, kind and key (`keys.rs`). Both sides
//! sign the whole handshake with it, so there is a connection only if they mean the same protocol, the same two
//! machines, and the same opener. A hub that sends a circuit back, joins two or gives a wrong name gets none.
//!
//! Once the server has checked the client's key too, it sends one byte, [`TAKEN`]. After it, both sides say what they
//! like, and end with TLS's `close_notify`.
//!
//! # What may be concluded, and when
//!
//! - **What the hub says of who calls: nothing.** It tells which key to require.
//! - **When [`accept`] returns**, the other side has proved its key, and in it that it means this machine.
//! - **When [`connect`] returns**, both sides have proved their keys, and the other one has said so. In TLS 1.3 the
//!   client is done before the server has judged the client's key. So a client that spoke at once wouldn't know whether
//!   its request was taken or refused. `connect` waits for the byte, which costs one more way there and back.
//! - **When either fails**, nothing of the caller's has left, and nobody has acted on it. Why it failed is a hint for a
//!   person: the hub can cause most of these reasons.
//! - **When reading returns no bytes**, the other side has said that this is the end. When it was cut off instead, by
//!   the hub or because the other side was dropped without `shutdown`, reading fails.
//! - **What was written may not have arrived**, even after `shutdown`. Only an answer says so.

use super::frame::CircuitEnd;
use super::keys::{Fingerprint, Identity, SigningKey, VerifyKey};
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
    AlertDescription, CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName,
    Error, ServerConfig, SignatureAlgorithm, SignatureScheme,
};
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

/// For the whole beginning.
const LIMIT: Duration = Duration::from_secs(10);
/// The server's first byte: it has checked the client's key.
const TAKEN: u8 = 1;

/// Why there is no connection.
#[derive(Debug)]
pub enum Failed {
    /// The circuit is over.
    Circuit(CircuitEnd),
    /// The hub is older than circuits.
    OldHub,
    /// It would be a connection with this machine itself.
    Itself,
    /// The other side has another key than the one that is required of it.
    WrongKey,
    /// The other side requires another key of this machine.
    KeyRefused,
    /// They don't mean the same protocol, or the same two machines.
    Disagree,
    Late,
    Broken(io::Error),
}

impl Failed {
    fn of(problem: io::Error) -> Self {
        if let Some(end) = CircuitEnd::of(&problem) {
            return Self::Circuit(end);
        }
        let inner = problem.get_ref().and_then(|it| it.downcast_ref());
        match inner {
            Some(Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)) => {
                Self::WrongKey
            }
            Some(Error::AlertReceived(AlertDescription::AccessDenied)) => Self::KeyRefused,
            Some(
                Error::NoApplicationProtocol
                | Error::AlertReceived(AlertDescription::NoApplicationProtocol),
            ) => Self::Disagree,
            _ => Self::Broken(problem),
        }
    }
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Circuit(end) => return end.fmt(f),
            Self::Broken(problem) => {
                return write!(f, "no secure connection came about ({problem})");
            }
            Self::OldHub => "the hub is too old to connect two machines",
            Self::Itself => "a machine doesn't connect to itself",
            Self::WrongKey => "the other machine has another key than the one that is trusted",
            Self::KeyRefused => "the other machine trusts another key than this machine's",
            Self::Disagree => {
                "the other machine speaks another version, or takes this machine for another"
            }
            Self::Late => "the other machine doesn't answer",
        })
    }
}

impl std::error::Error for Failed {}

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

/// The one key that the other side must have.
#[derive(Debug)]
struct Required(VerifyKey);

impl Required {
    fn check_key(&self, shown: &CertificateDer<'_>) -> Result<(), Error> {
        let refused = CertificateError::ApplicationVerificationFailure;
        let is_it = shown.as_ref() == self.0.to_spki();
        is_it.then_some(()).ok_or(refused.into())
    }

    fn check_signature(
        &self,
        message: &[u8],
        shown: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.check_key(shown)?;
        let is_it = signed.scheme == SignatureScheme::ML_DSA_87
            && self.0.is_tls_signed(message, signed.signature());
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
            .map(|()| ServerCertVerified::assertion())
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
            .map(|()| ClientCertVerified::assertion())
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

fn client(key: &Arc<SigningKey>, required: &Identity, meant: Vec<u8>) -> ClientConfig {
    let required = Arc::new(Required(required.verify_key.clone()));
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

fn server(key: &Arc<SigningKey>, required: &Identity, meant: Vec<u8>) -> ServerConfig {
    let required = Arc::new(Required(required.verify_key.clone()));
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
    key: &Arc<SigningKey>,
    own: &Identity,
    required: &Identity,
) -> io::Result<TlsStream<S>> {
    let meant = meant(&own.fingerprint(), &required.fingerprint());
    let config = Arc::new(client(key, required, meant.clone()));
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
    key: &Arc<SigningKey>,
    own: &Identity,
    required: &Identity,
) -> io::Result<TlsStream<S>> {
    let meant = meant(&required.fingerprint(), &own.fingerprint());
    let config = Arc::new(server(key, required, meant.clone()));
    let mut stream = TlsAcceptor::from(config).accept(stream).await?;
    check_meant(stream.get_ref().1.alpn_protocol(), &meant)?;
    stream.write_u8(TAKEN).await?;
    stream.flush().await?;
    Ok(stream.into())
}

/// Two machines never share a key, and a hub could join the two ends of one that did.
fn check_other(own: &Identity, required: &Identity) -> Result<(), Failed> {
    let is_itself = own.machine_id == required.machine_id || own.verify_key == required.verify_key;
    (!is_itself).then_some(()).ok_or(Failed::Itself)
}

async fn within(what: impl Future<Output = io::Result<TlsStream<Stream>>>) -> Result<Peer, Failed> {
    let stream = timeout(LIMIT, what).await.map_err(|_| Failed::Late)?;
    stream.map(Peer).map_err(Failed::of)
}

/// A connection to the machine with this identity, and to no other. `own` is what this machine enrolled with `key`.
pub async fn connect(
    circuits: &Circuits,
    key: &Arc<SigningKey>,
    own: &Identity,
    required: &Identity,
) -> Result<Peer, Failed> {
    check_other(own, required)?;
    let circuit = circuits.open(&required.machine_id);
    let circuit = circuit.map_err(Failed::Circuit)?;
    match within(connect_over(circuit, key, own, required)).await {
        Err(Failed::Late) if !circuits.is_ready() => Err(Failed::OldHub),
        connected => connected,
    }
}

/// Take a circuit that came in, if whoever opened it is the machine with this identity.
pub async fn accept(
    incoming: Incoming,
    key: &Arc<SigningKey>,
    own: &Identity,
    required: &Identity,
) -> Result<Peer, Failed> {
    check_other(own, required)?;
    if incoming.from() != required.machine_id {
        return Err(Failed::WrongKey);
    }
    within(accept_over(incoming.accept(), key, own, required)).await
}

/// A connection to another machine, on which both have proved who they are. Say with `shutdown` that nothing more
/// comes: when it is only dropped, the other side takes what it has for cut off. Reading goes on after `shutdown`.
pub struct Peer(TlsStream<Stream>);

impl AsyncRead for Peer {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(context, buffer)
    }
}

impl AsyncWrite for Peer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests;
