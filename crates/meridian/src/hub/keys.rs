//! Who a machine is, who a hub is, and the exact bytes each signature covers.
//!
//! All signatures are ML-DSA-87 (FIPS 204), pure, with an empty context. What is signed is a list of
//! fields, each as its length in four bytes, big-endian, and then its bytes. The first field names what the
//! signature is for, so none can be taken for another's:
//!
//! | First field | The others, in this order |
//! |---|---|
//! | `meridian hub v1: identity` | machine ID, kind, verify key |
//! | `meridian hub v1: challenge` | hub ID, machine's nonce, hub's nonce, protocol version |
//! | `meridian hub v1: enroll` | those four, token ID, fingerprint |
//! | `meridian hub v1: hello` | those four, machine ID, instance ID |
//! | `meridian hub v1: leave` | those four, machine ID |
//!
//! A machine ID (12 characters), an instance ID (32) and a kind (`machine` or `sandbox`) are in ASCII, a key is
//! its 2592 raw bytes, a hub ID, a nonce, a hash and a fingerprint 32 raw bytes, and the version four bytes,
//! big-endian. A **fingerprint** is the SHA-256 of what `identity` signs. A **hub ID** is the SHA-256 of the
//! fields `meridian hub v1: hub key` and the hub's key, which nothing signs.
//!
//! A **token** never leaves the machine that enrolls. Two values are made from its 32 secret bytes, each the
//! HMAC-SHA-256 of a text in ASCII with those bytes as the key: the **token ID** of `meridian hub v1: token ID`, and the
//! **token key** of `meridian hub v1: token key`. Neither gives the other. The machine sends the ID and a **proof**, the
//! HMAC-SHA-256 with the token key of what `enroll` signs. The hub keeps the ID and the token key, and whoever reads the
//! connection, as a proxy that ends TLS can, learns nothing that enrolls another key.
//!
//! A machine signs with the same key when it speaks TLS 1.3 with another (`peer.rs`). What is signed there begins with
//! 64 spaces, and what is signed here with a length whose first byte is 0, so neither counts as the other.
//! [`SigningKey::sign_tls`] signs nothing that doesn't begin so.
//!
//! `tests/fixtures/hub-vectors.json` has an example of each, for another language to check.
//!
//! **The bytes a signature covers are written down in `hub/keys.rs`**, and `tests/fixtures/hub-vectors.json` has
//! examples that another implementation (OpenSSL) has checked. After a release a field can be added to a frame, but
//! what is signed changes only together with its first field, which names the purpose and version. Otherwise an older
//! hub would ignore the new field, and anyone could change it on the way.
//!
//! **The device key signs for TLS only through `SigningKey::sign_tls`**, which refuses anything that isn't TLS's.
//! Give `rustls` no copy of the key: it would sign whatever it is asked to.

pub use crate::config::schema::HubKind as Kind;
use crate::machine::is_machine_id;
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::hmac::{self, HMAC_SHA256};
use aws_lc_rs::rand;
use aws_lc_rs::signature::{
    KeyPair, ML_DSA_87, ML_DSA_87_SIGNING, PqdsaKeyPair, VerificationAlgorithm,
};
use data_encoding::{BASE64URL_NOPAD, Encoding, HEXLOWER};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;
use std::sync::Arc;

const KEY_LENGTH: usize = 2592;
const SIGNATURE_LENGTH: usize = 4627;
/// In DER, everything that comes before the bytes of an ML-DSA-87 key.
const SPKI_HEAD: [u8; 22] = [
    0x30, 0x82, 0x0a, 0x32, 0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03,
    0x13, 0x03, 0x82, 0x0a, 0x21, 0x00,
];

/// Bytes of a fixed number. In JSON, base64url without padding.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Bytes<const N: usize>(Box<[u8; N]>);

pub type VerifyKey = Bytes<KEY_LENGTH>;
pub type Signature = Bytes<SIGNATURE_LENGTH>;
/// Random, and never used for two connections.
pub type Nonce = Bytes<32>;

/// What a hub keeps to check who has a token.
pub type TokenKey = Bytes<32>;

/// A SHA-256, or an HMAC of it. In JSON, and for people, in lower-case hexadecimal.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash([u8; 32]);

/// Names a hub by its key, so whoever knows it can tell the real one.
pub type HubId = Hash;
/// What two people compare to know that they mean the same machine and key.
pub type Fingerprint = Hash;
/// Names a token, and lets nobody use it.
pub type TokenId = Hash;
/// That whoever enrolls has the token: see [`Session::prove`].
pub type Proof = Hash;

fn decode<const N: usize>(encoding: &Encoding, text: &str) -> Option<[u8; N]> {
    let bytes = encoding.decode(text.as_bytes()).ok()?;
    bytes.try_into().ok()
}

impl<const N: usize> Bytes<N> {
    pub fn new(bytes: &[u8]) -> Option<Self> {
        let bytes: Box<[u8]> = bytes.into();
        bytes.try_into().ok().map(Self)
    }

    pub fn random() -> Self {
        let mut bytes = Box::new([0; N]);
        rand::fill(&mut *bytes).expect("the system has random numbers");
        Self(bytes)
    }
}

impl VerifyKey {
    /// `None` when it isn't exactly what [`to_spki`](Self::to_spki) makes of a key.
    pub fn from_spki(der: &[u8]) -> Option<Self> {
        Self::new(der.strip_prefix(&SPKI_HEAD)?)
    }

    /// As TLS shows it: DER of a `SubjectPublicKeyInfo` (RFC 5280, RFC 9881), always the same for one key.
    pub fn to_spki(&self) -> Vec<u8> {
        [&SPKI_HEAD[..], self.as_ref()].concat()
    }

    /// Whether whoever has this key signed this in a TLS handshake.
    pub fn is_tls_signed(&self, message: &[u8], signature: &[u8]) -> bool {
        let signature = Bytes::new(signature).filter(|_| is_tls(message));
        signature.is_some_and(|signature| is_signed(self, message, &signature))
    }
}

impl<const N: usize> AsRef<[u8]> for Bytes<N> {
    fn as_ref(&self) -> &[u8] {
        &*self.0
    }
}

impl<const N: usize> fmt::Debug for Bytes<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{N} bytes")
    }
}

impl<const N: usize> Serialize for Bytes<N> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64URL_NOPAD.encode(&*self.0))
    }
}

impl<'de, const N: usize> Deserialize<'de> for Bytes<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = decode(&BASE64URL_NOPAD, &text);
        let bytes = bytes.ok_or_else(|| de::Error::custom(format!("not {N} bytes in base64url")));
        Ok(Self(Box::new(bytes?)))
    }
}

impl Hash {
    pub fn of(bytes: &[u8]) -> Self {
        let hash = digest(&SHA256, bytes);
        Self(hash.as_ref().try_into().expect("SHA-256 has 32 bytes"))
    }

    fn hmac(key: &[u8], bytes: &[u8]) -> Self {
        let tag = hmac::sign(&hmac::Key::new(HMAC_SHA256, key), bytes);
        Self(tag.as_ref().try_into().expect("SHA-256 has 32 bytes"))
    }

    pub fn parse(text: &str) -> Option<Self> {
        decode(&HEXLOWER, text).map(Self)
    }
}

impl AsRef<[u8]> for Hash {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&HEXLOWER.encode(&self.0))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for Hash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Hash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| de::Error::custom("not a SHA-256 in hexadecimal"))
    }
}

impl Fingerprint {
    /// The kind of the machine that has this ID and this key. `None` when it isn't theirs.
    pub fn kind_of(&self, machine_id: &str, key: &VerifyKey) -> Option<Kind> {
        let mut kinds = [Kind::Machine, Kind::Sandbox].into_iter();
        kinds.find(|kind| Self::of(&Identity::signed(machine_id, *kind, key)) == *self)
    }
}

impl Kind {
    /// Part of what is signed.
    pub fn name(self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Sandbox => "sandbox",
        }
    }
}

fn fields(purpose: &str, fields: &[&[u8]]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for field in [purpose.as_bytes()].iter().chain(fields) {
        let length = u32::try_from(field.len()).expect("no field is that long");
        bytes.extend(length.to_be_bytes());
        bytes.extend(*field);
    }
    bytes
}

/// Whether it is what a side of a TLS 1.3 handshake signs (RFC 8446, 4.4.3).
fn is_tls(message: &[u8]) -> bool {
    let rest = message.strip_prefix(&[b' '; 64]);
    rest.is_some_and(|rest| rest.starts_with(b"TLS 1.3, "))
}

fn is_signed(key: &VerifyKey, message: &[u8], signature: &Signature) -> bool {
    let verified = ML_DSA_87.verify_sig(key.as_ref(), message, signature.as_ref());
    verified.is_ok()
}

fn hub_id(key: &VerifyKey) -> HubId {
    Hash::of(&fields("meridian hub v1: hub key", &[key.as_ref()]))
}

/// A private key: a machine's, or a hub's.
pub struct SigningKey {
    pair: PqdsaKeyPair,
    verify_key: VerifyKey,
}

impl SigningKey {
    pub fn generate() -> Self {
        let pair = PqdsaKeyPair::generate(&ML_DSA_87_SIGNING);
        Self::from_pair(pair.expect("the system has random numbers"))
    }

    /// `None` when it is no ML-DSA-87 key.
    pub fn from_pkcs8(der: &[u8]) -> Option<Self> {
        let pair = PqdsaKeyPair::from_pkcs8(&ML_DSA_87_SIGNING, der);
        pair.ok().map(Self::from_pair)
    }

    /// The key itself, to be kept where only its owner can read.
    pub fn to_pkcs8(&self) -> Vec<u8> {
        let der = self.pair.to_pkcs8v1();
        der.expect("the key has its seed").as_ref().to_vec()
    }

    fn from_pair(pair: PqdsaKeyPair) -> Self {
        let verify_key = Bytes::new(pair.public_key().as_ref()).expect("an ML-DSA-87 key");
        Self { pair, verify_key }
    }

    pub fn verify_key(&self) -> &VerifyKey {
        &self.verify_key
    }

    /// Of the hub whose key this is.
    pub fn hub_id(&self) -> HubId {
        hub_id(&self.verify_key)
    }

    /// For the handshake of `peer.rs`. `None` for anything else.
    pub fn sign_tls(&self, message: &[u8]) -> Option<Signature> {
        is_tls(message).then(|| self.sign(message))
    }

    /// Takes up to a few milliseconds, as all signing does.
    fn sign(&self, message: &[u8]) -> Signature {
        let mut signature = Box::new([0; SIGNATURE_LENGTH]);
        let length = self.pair.sign(message, &mut *signature);
        assert_eq!(
            length,
            Ok(SIGNATURE_LENGTH),
            "signing takes no input it refuses"
        );
        Bytes(signature)
    }
}

/// A machine's own statement of who it is. Its signature says that the owner of the key made it, and not that
/// the machine is known to anyone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub machine_id: String,
    pub kind: Kind,
    pub verify_key: VerifyKey,
    pub sig: Signature,
}

impl Identity {
    pub fn sign(key: &SigningKey, machine_id: &str, kind: Kind) -> Self {
        let verify_key = key.verify_key().clone();
        Self {
            sig: key.sign(&Self::signed(machine_id, kind, &verify_key)),
            machine_id: machine_id.to_owned(),
            kind,
            verify_key,
        }
    }

    fn signed(machine_id: &str, kind: Kind, verify_key: &VerifyKey) -> Vec<u8> {
        let parts = [
            machine_id.as_bytes(),
            kind.name().as_bytes(),
            verify_key.as_ref(),
        ];
        fields("meridian hub v1: identity", &parts)
    }

    fn own_signed(&self) -> Vec<u8> {
        Self::signed(&self.machine_id, self.kind, &self.verify_key)
    }

    pub fn is_valid(&self) -> bool {
        is_machine_id(&self.machine_id)
            && is_signed(&self.verify_key, &self.own_signed(), &self.sig)
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Hash::of(&self.own_signed())
    }

    /// Whether it says the same of the same key. Two signatures of it always differ.
    pub fn is_same(&self, other: &Self) -> bool {
        self.own_signed() == other.own_signed()
    }
}

/// The key that is this machine at any hub, and what it signed with it.
#[derive(Clone)]
pub struct Device {
    pub key: Arc<SigningKey>,
    pub identity: Identity,
}

impl Device {
    pub fn new(key: SigningKey, machine_id: &str, kind: Kind) -> Self {
        let identity = Identity::sign(&key, machine_id, kind);
        let key = Arc::new(key);
        Self { key, identity }
    }
}

/// What both ends of one connection know, and every signature made on it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub hub_id: HubId,
    pub machine_nonce: Nonce,
    pub hub_nonce: Nonce,
    pub protocol_version: u32,
}

impl Session {
    fn signed(&self, purpose: &str, more: &[&[u8]]) -> Vec<u8> {
        let version = self.protocol_version.to_be_bytes();
        let mut parts: Vec<&[u8]> = vec![
            self.hub_id.as_ref(),
            self.machine_nonce.as_ref(),
            self.hub_nonce.as_ref(),
            &version,
        ];
        parts.extend(more);
        fields(purpose, &parts)
    }

    fn challenge(&self) -> Vec<u8> {
        self.signed("meridian hub v1: challenge", &[])
    }

    fn enroll(&self, token: &TokenId, identity: &Identity) -> Vec<u8> {
        let fingerprint = identity.fingerprint();
        let more = [token.as_ref(), fingerprint.as_ref()];
        self.signed("meridian hub v1: enroll", &more)
    }

    fn hello(&self, machine_id: &str, instance_id: &str) -> Vec<u8> {
        let more = [machine_id.as_bytes(), instance_id.as_bytes()];
        self.signed("meridian hub v1: hello", &more)
    }

    fn leave(&self, machine_id: &str) -> Vec<u8> {
        self.signed("meridian hub v1: leave", &[machine_id.as_bytes()])
    }

    pub fn sign_challenge(&self, key: &SigningKey) -> Signature {
        key.sign(&self.challenge())
    }

    /// Whether the hub at the other end is the one with this session's hub ID.
    pub fn is_challenge(&self, hub_key: &VerifyKey, sig: &Signature) -> bool {
        hub_id(hub_key) == self.hub_id && is_signed(hub_key, &self.challenge(), sig)
    }

    pub fn sign_enroll(&self, key: &SigningKey, token: &TokenId, identity: &Identity) -> Signature {
        key.sign(&self.enroll(token, identity))
    }

    /// Whether whoever sent it has the key it wants to enroll.
    pub fn is_enroll(&self, token: &TokenId, identity: &Identity, sig: &Signature) -> bool {
        is_signed(&identity.verify_key, &self.enroll(token, identity), sig)
    }

    /// Good on this connection and for this identity only.
    pub fn prove(&self, token: &Token, identity: &Identity) -> Proof {
        Hash::hmac(token.key().as_ref(), &self.enroll(&token.id(), identity))
    }

    /// Whether whoever sent it has the token with this ID and key.
    pub fn is_proof(
        &self,
        (id, key): (&TokenId, &TokenKey),
        identity: &Identity,
        proof: &Proof,
    ) -> bool {
        let key = hmac::Key::new(HMAC_SHA256, key.as_ref());
        hmac::verify(&key, &self.enroll(id, identity), proof.as_ref()).is_ok()
    }

    pub fn sign_hello(&self, key: &SigningKey, machine_id: &str, instance_id: &str) -> Signature {
        key.sign(&self.hello(machine_id, instance_id))
    }

    /// Whether it comes from the machine enrolled with this identity.
    pub fn is_hello(&self, identity: &Identity, instance_id: &str, sig: &Signature) -> bool {
        let hello = self.hello(&identity.machine_id, instance_id);
        is_signed(&identity.verify_key, &hello, sig)
    }

    pub fn sign_leave(&self, key: &SigningKey, machine_id: &str) -> Signature {
        key.sign(&self.leave(machine_id))
    }

    /// Whether the machine enrolled with this identity says that it leaves.
    pub fn is_leave(&self, identity: &Identity, sig: &Signature) -> bool {
        is_signed(&identity.verify_key, &self.leave(&identity.machine_id), sig)
    }
}

const TOKEN_PREFIX: &str = "mhub_";

/// Lets a machine enroll. As text it is `mhub_`, then the hub ID and 32 secret bytes in base64url. It has no room
/// for the hub's key, which the hub shows and the hub ID proves.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    pub hub_id: HubId,
    secret: [u8; 32],
}

impl Token {
    pub fn generate(hub_id: HubId) -> Self {
        let mut secret = [0; 32];
        rand::fill(&mut secret).expect("the system has random numbers");
        Self { hub_id, secret }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let bytes: [u8; 64] = decode(&BASE64URL_NOPAD, text.strip_prefix(TOKEN_PREFIX)?)?;
        let (hub_id, secret) = bytes.split_at(32);
        Some(Self {
            hub_id: Hash(hub_id.try_into().ok()?),
            secret: secret.try_into().ok()?,
        })
    }

    pub fn id(&self) -> TokenId {
        Hash::hmac(&self.secret, b"meridian hub v1: token ID")
    }

    pub fn key(&self) -> TokenKey {
        let key = Hash::hmac(&self.secret, b"meridian hub v1: token key");
        Bytes(Box::new(key.0))
    }

    pub fn text(&self) -> String {
        let bytes = [self.hub_id.as_ref(), &self.secret].concat();
        format!("{TOKEN_PREFIX}{}", BASE64URL_NOPAD.encode(&bytes))
    }
}

/// Not the secret, which would end up in a log.
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a token of hub {}", self.hub_id)
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::{
        self, CircuitEnd, HubFrame, MachineFrame, Names, Peer, Status, Tombstone,
    };
    use super::super::peer::meant;
    use super::*;
    use data_encoding::HEXLOWER;
    use serde_json::{Value, json};

    const VECTORS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/hub-vectors.json"
    );

    fn vectors() -> Value {
        serde_json::from_str(&std::fs::read_to_string(VECTORS).unwrap()).unwrap()
    }

    fn read<T: serde::de::DeserializeOwned>(value: &Value) -> T {
        serde_json::from_value(value.clone()).unwrap()
    }

    /// Another program, or a build from years ago, made these.
    #[test]
    fn the_vectors_hold() {
        let vectors = vectors();
        let given = &vectors["given"];
        let key = |name: &str| {
            let der = BASE64URL_NOPAD.decode(given[name].as_str().unwrap().as_bytes());
            SigningKey::from_pkcs8(&der.unwrap()).unwrap()
        };
        let (machine_key, hub_key) = (key("machine_pkcs8"), key("hub_pkcs8"));
        assert_eq!(*machine_key.verify_key(), read(&given["machine_key"]));
        assert_eq!(*hub_key.verify_key(), read(&given["hub_key"]));
        let session = Session {
            hub_id: hub_key.hub_id(),
            machine_nonce: read(&given["machine_nonce"]),
            hub_nonce: read(&given["hub_nonce"]),
            protocol_version: read(&given["protocol_version"]),
        };
        let token = Token::parse(given["token"].as_str().unwrap()).unwrap();
        let instance = given["instance_id"].as_str().unwrap();
        let identity: Identity = read(&vectors["identity"]);
        assert_eq!(session.hub_id, read(&vectors["hub_id"]));
        assert_eq!(token.hub_id, session.hub_id);
        assert_eq!(token.id(), read(&vectors["token_id"]));
        assert_eq!(token.key(), read(&vectors["token_key"]));
        assert_eq!(identity.fingerprint(), read(&vectors["fingerprint"]));
        assert!(identity.is_valid());

        let machine_id = &identity.machine_id;
        let signed = |name: &str| {
            let hex = vectors["signed"][name]["bytes"].as_str().unwrap();
            let sig: Signature = read(&vectors["signed"][name]["sig"]);
            (HEXLOWER.decode(hex.as_bytes()).unwrap(), sig)
        };
        let (bytes, _) = signed("identity");
        assert_eq!(bytes, identity.own_signed());
        let (bytes, sig) = signed("challenge");
        assert_eq!(bytes, session.challenge());
        assert!(session.is_challenge(hub_key.verify_key(), &sig));
        let (bytes, sig) = signed("enroll");
        assert_eq!(bytes, session.enroll(&token.id(), &identity));
        assert!(session.is_enroll(&token.id(), &identity, &sig));
        let proof = read(&vectors["token_proof"]);
        assert_eq!(session.prove(&token, &identity), proof);
        assert!(session.is_proof((&token.id(), &token.key()), &identity, &proof));
        let (bytes, sig) = signed("hello");
        assert_eq!(bytes, session.hello(machine_id, instance));
        assert!(session.is_hello(&identity, instance, &sig));
        let (bytes, sig) = signed("leave");
        assert_eq!(bytes, session.leave(machine_id));
        assert!(session.is_leave(&identity, &sig));

        let between = &vectors["between_machines"];
        let spki = BASE64URL_NOPAD.encode(&machine_key.verify_key().to_spki());
        assert_eq!(between["opener_spki"], spki);
        let meant = meant(&identity.fingerprint(), &read(&given["other_fingerprint"]));
        assert_eq!(between["alpn"].as_str().unwrap().as_bytes(), meant);
        let message = vectors["data_message"]["bytes"].as_str().unwrap();
        let message = HEXLOWER.decode(message.as_bytes()).unwrap();
        assert_eq!(
            frame::decode_data(&message),
            Some((0x0102_0304, &b"hello"[..]))
        );
        assert_eq!(frame::decode_data(&message[..4]), None);
    }

    #[test]
    fn tls_and_the_hub_can_never_mean_the_same_signature() {
        let key = SigningKey::generate();
        // What `aws-lc-rs` makes of the key itself.
        let spki = aws_lc_rs::encoding::AsDer::as_der(key.pair.public_key());
        assert_eq!(spki.unwrap().as_ref(), key.verify_key().to_spki());
        let identity = Identity::sign(&key, "0123456789ab", Kind::Machine);
        assert_eq!(key.sign_tls(&identity.own_signed()), None);
        assert!(
            !key.verify_key()
                .is_tls_signed(&identity.own_signed(), identity.sig.as_ref())
        );
        // RFC 8446, 4.4.3.
        let message = [
            &[b' '; 64][..],
            b"TLS 1.3, client CertificateVerify\0",
            &[7; 48],
        ]
        .concat();
        let sig = key.sign_tls(&message).unwrap();
        assert!(key.verify_key().is_tls_signed(&message, sig.as_ref()));
        // Everything that is signed for a hub begins with the length of its first field.
        assert_eq!(fields("any", &[])[0], 0);
        assert!(!is_tls(&fields(&" ".repeat(64), &[b"TLS 1.3, "])));
    }

    /// What was signed for one purpose, connection, machine or key counts for no other.
    #[test]
    fn a_signature_counts_only_for_what_it_covers() {
        let (key, hub_key) = (SigningKey::generate(), SigningKey::generate());
        let identity = Identity::sign(&key, "0123456789ab", Kind::Machine);
        let session = Session {
            hub_id: hub_key.hub_id(),
            machine_nonce: Nonce::random(),
            hub_nonce: Nonce::random(),
            protocol_version: 1,
        };
        let others = [
            Session {
                hub_id: key.hub_id(),
                ..session.clone()
            },
            Session {
                machine_nonce: Nonce::random(),
                ..session.clone()
            },
            Session {
                hub_nonce: Nonce::random(),
                ..session.clone()
            },
            Session {
                protocol_version: 2,
                ..session.clone()
            },
        ];
        let instance = "0123456789abcdef0123456789abcdef";
        let other_instance = "1123456789abcdef0123456789abcdef";
        let hello = session.sign_hello(&key, &identity.machine_id, instance);
        assert!(session.is_hello(&identity, instance, &hello));
        assert!(!session.is_hello(&identity, other_instance, &hello));
        assert!(!session.is_leave(&identity, &hello));
        let challenge = session.sign_challenge(&hub_key);
        assert!(session.is_challenge(hub_key.verify_key(), &challenge));
        assert!(!session.is_challenge(key.verify_key(), &session.sign_challenge(&key)));
        for other in &others {
            assert!(!other.is_hello(&identity, instance, &hello));
            assert!(!other.is_challenge(hub_key.verify_key(), &challenge));
        }
        let (token, other) = (
            Token::generate(session.hub_id),
            Token::generate(session.hub_id),
        );
        let (id, other_id) = (token.id(), other.id());
        let enroll = session.sign_enroll(&key, &id, &identity);
        assert!(session.is_enroll(&id, &identity, &enroll));
        assert!(!session.is_enroll(&other_id, &identity, &enroll));
        let (proof, held) = (session.prove(&token, &identity), token.key());
        assert!(session.is_proof((&id, &held), &identity, &proof));
        assert!(!session.is_proof((&id, &other.key()), &identity, &proof));
        assert!(!session.is_proof((&other_id, &held), &identity, &proof));
        let another = Identity::sign(&hub_key, "0123456789ab", Kind::Machine);
        assert!(!session.is_proof((&id, &held), &another, &proof));
        for other in &others {
            assert!(!other.is_proof((&id, &held), &identity, &proof));
        }
        assert!(!session.is_hello(&identity, instance, &enroll));

        let mut sandbox = identity.clone();
        sandbox.kind = Kind::Sandbox;
        let mut renamed = identity.clone();
        renamed.machine_id = "0123456789ac".to_owned();
        assert!(identity.is_valid() && !sandbox.is_valid() && !renamed.is_valid());
        assert!(!session.is_enroll(&id, &sandbox, &enroll));
        assert!(!session.is_hello(&renamed, instance, &hello));
    }

    /// Each frame there is read, and written the same again.
    #[test]
    fn the_frames_hold() {
        fn check<T: serde::Serialize + serde::de::DeserializeOwned>(frames: &Value) {
            for value in frames.as_array().unwrap() {
                let frame: T = frame::decode(&value.to_string()).unwrap();
                let text = frame::encode(&frame).unwrap();
                assert_eq!(*value, serde_json::from_str::<Value>(&text).unwrap());
            }
        }
        let vectors = vectors();
        check::<MachineFrame>(&vectors["machine_frames"]);
        check::<HubFrame>(&vectors["hub_frames"]);
        let newer = r#"{"type":"from_a_newer_build","body":[1]}"#;
        assert_eq!(frame::decode(newer), Some(MachineFrame::Unknown));
        assert_eq!(frame::decode(newer), Some(HubFrame::Unknown));
        let newer = r#"{"type":"circuit_close","circuit":1,"reason":"from_a_newer_build"}"#;
        let (circuit, reason) = (1, CircuitEnd::Unknown);
        assert_eq!(
            frame::decode(newer),
            Some(HubFrame::CircuitClose { circuit, reason })
        );
    }

    /// `cargo test -p meridian write_the_vectors -- --ignored`, when what is signed or said changes on purpose.
    #[test]
    #[ignore = "it writes the file that the others check"]
    fn write_the_vectors() {
        let (key, hub_key) = (SigningKey::generate(), SigningKey::generate());
        let session = Session {
            hub_id: hub_key.hub_id(),
            machine_nonce: Nonce::random(),
            hub_nonce: Nonce::random(),
            protocol_version: frame::PROTOCOL_VERSION,
        };
        let token = Token::generate(session.hub_id);
        let instance_id = "00112233445566778899aabbccddeeff";
        let identity = Identity::sign(&key, "0123456789ab", Kind::Machine);
        let hello_sig = session.sign_hello(&key, &identity.machine_id, instance_id);
        let enroll_sig = session.sign_enroll(&key, &token.id(), &identity);
        let leave_sig = session.sign_leave(&key, &identity.machine_id);
        let proof = session.prove(&token, &identity);
        let challenge_sig = session.sign_challenge(&hub_key);
        let entry =
            |bytes: Vec<u8>, sig: &Signature| json!({"bytes": HEXLOWER.encode(&bytes), "sig": sig});
        let names = Names {
            name: "laptop".to_owned(),
            was: vec!["old-laptop".to_owned()],
        };
        let status: Status = read(&json!({
            "admission": "draining",
            "retires_in": 7200,
            "capabilities": {
                "os": "linux", "arch": "x86_64", "tags": ["gpu"],
            },
        }));
        let build = "0.0.0".to_owned();
        let named = frame::Named {
            name: "laptop-2".to_owned(),
            name_conflict: Some("laptop".to_owned()),
        };
        let machine_frames = [
            MachineFrame::Open {
                protocol_version: session.protocol_version,
                build: build.clone(),
                nonce: session.machine_nonce.clone(),
            },
            MachineFrame::Enroll {
                token_id: token.id(),
                proof,
                identity: identity.clone(),
                names: names.clone(),
                sig: enroll_sig.clone(),
            },
            MachineFrame::Hello {
                machine_id: identity.machine_id.clone(),
                instance_id: instance_id.to_owned(),
                names: names.clone(),
                status: status.clone(),
                sig: hello_sig.clone(),
            },
            MachineFrame::Status(status.clone()),
            MachineFrame::CircuitOpen {
                circuit: 1,
                to: "ba9876543210".to_owned(),
            },
            MachineFrame::CircuitWindow {
                circuit: 1,
                bytes: 16384,
            },
            MachineFrame::CircuitClose {
                circuit: 1,
                reason: CircuitEnd::Done,
            },
            MachineFrame::Leave {
                machine_id: identity.machine_id.clone(),
                sig: leave_sig.clone(),
            },
        ];
        let hub_frames = [
            HubFrame::Challenge {
                protocol_version: session.protocol_version,
                build,
                hub_key: hub_key.verify_key().clone(),
                nonce: session.hub_nonce.clone(),
                sig: challenge_sig.clone(),
            },
            HubFrame::Enrolled(named.clone()),
            HubFrame::Welcome(named),
            HubFrame::Peer(Box::new(Peer {
                identity: identity.clone(),
                names,
                online: false,
                connection: None,
                seen_ago: Some(3600),
                status,
            })),
            HubFrame::Tombstone(Tombstone {
                machine_id: "ba9876543210".to_owned(),
                kind: Kind::Sandbox,
                ago: 86_400,
                left: true,
            }),
            HubFrame::PeersEnd,
            HubFrame::CircuitOpen {
                circuit: 2,
                from: "ba9876543210".to_owned(),
            },
            HubFrame::CircuitWindow {
                circuit: 1,
                bytes: 65536,
            },
            HubFrame::CircuitClose {
                circuit: 2,
                reason: CircuitEnd::MachineGone,
            },
            HubFrame::Left,
        ];
        let other_fingerprint = Hash::of(b"the other machine");
        let meant = meant(&identity.fingerprint(), &other_fingerprint);
        let vectors = json!({
            "about": "What crates/meridian/src/hub/keys.rs, frame.rs and peer.rs define. The keys are for tests only.",
            "given": {
                "machine_pkcs8": BASE64URL_NOPAD.encode(&key.to_pkcs8()),
                "machine_key": key.verify_key(),
                "hub_pkcs8": BASE64URL_NOPAD.encode(&hub_key.to_pkcs8()),
                "hub_key": hub_key.verify_key(),
                "machine_nonce": session.machine_nonce,
                "hub_nonce": session.hub_nonce,
                "protocol_version": session.protocol_version,
                "token": token.text(),
                "instance_id": instance_id,
                "other_fingerprint": other_fingerprint,
            },
            "between_machines": {
                "opener_spki": BASE64URL_NOPAD.encode(&key.verify_key().to_spki()),
                "alpn": String::from_utf8(meant).unwrap(),
            },
            "data_message": { "circuit": 0x0102_0304, "bytes": HEXLOWER.encode(b"\x01\x02\x03\x04hello") },
            "hub_id": session.hub_id,
            "token_id": token.id(),
            "token_key": token.key(),
            "token_proof": proof,
            "fingerprint": identity.fingerprint(),
            "signed": {
                "identity": entry(identity.own_signed(), &identity.sig),
                "challenge": entry(session.challenge(), &challenge_sig),
                "enroll": entry(session.enroll(&token.id(), &identity), &enroll_sig),
                "hello": entry(session.hello(&identity.machine_id, instance_id), &hello_sig),
                "leave": entry(session.leave(&identity.machine_id), &leave_sig),
            },
            "identity": identity,
            "machine_frames": machine_frames,
            "hub_frames": hub_frames,
        });
        let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
        std::fs::write(VECTORS, text).unwrap();
    }
}
