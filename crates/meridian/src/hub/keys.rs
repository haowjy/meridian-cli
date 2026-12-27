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
//! | `meridian hub v1: enroll` | those four, SHA-256 of the token, fingerprint |
//! | `meridian hub v1: hello` | those four, machine ID, instance ID |
//!
//! A machine ID (12 characters), an instance ID (32) and a kind (`machine` or `sandbox`) are in ASCII, a key is
//! its 2592 raw bytes, a hub ID, a nonce, a hash and a fingerprint 32 raw bytes, and the version four bytes,
//! big-endian. A **fingerprint** is the SHA-256 of what `identity` signs. A **hub ID** is the SHA-256 of the
//! fields `meridian hub v1: hub key` and the hub's key, which nothing signs.
//!
//! What TLS 1.3 signs begins with 64 spaces, so a key used there too gives no signature that counts here.
//!
//! `tests/fixtures/hub-vectors.json` has an example of each, for another language to check.

use crate::machine::is_machine_id;
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand;
use aws_lc_rs::signature::{
    KeyPair, ML_DSA_87, ML_DSA_87_SIGNING, PqdsaKeyPair, VerificationAlgorithm,
};
use data_encoding::{BASE64URL_NOPAD, Encoding, HEXLOWER};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::fmt;

const KEY_LENGTH: usize = 2592;
const SIGNATURE_LENGTH: usize = 4627;

/// Bytes of a fixed number. In JSON, base64url without padding.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Bytes<const N: usize>(Box<[u8; N]>);

pub type VerifyKey = Bytes<KEY_LENGTH>;
pub type Signature = Bytes<SIGNATURE_LENGTH>;
/// Random, and never used for two connections.
pub type Nonce = Bytes<32>;

/// A SHA-256. In JSON, and for people, in lower-case hexadecimal.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash([u8; 32]);

/// Names a hub by its key, so whoever knows it can tell the real one.
pub type HubId = Hash;
/// What two people compare to know that they mean the same machine and key.
pub type Fingerprint = Hash;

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

/// A sandbox lives as long as its container and never speaks for the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Machine,
    Sandbox,
}

impl Kind {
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

    fn enroll(&self, token: &Token, identity: &Identity) -> Vec<u8> {
        let (token, fingerprint) = (token.hash(), identity.fingerprint());
        let more = [token.as_ref(), fingerprint.as_ref()];
        self.signed("meridian hub v1: enroll", &more)
    }

    fn hello(&self, machine_id: &str, instance_id: &str) -> Vec<u8> {
        let more = [machine_id.as_bytes(), instance_id.as_bytes()];
        self.signed("meridian hub v1: hello", &more)
    }

    pub fn sign_challenge(&self, key: &SigningKey) -> Signature {
        key.sign(&self.challenge())
    }

    /// Whether the hub at the other end is the one with this session's hub ID.
    pub fn is_challenge(&self, hub_key: &VerifyKey, sig: &Signature) -> bool {
        hub_id(hub_key) == self.hub_id && is_signed(hub_key, &self.challenge(), sig)
    }

    pub fn sign_enroll(&self, key: &SigningKey, token: &Token, identity: &Identity) -> Signature {
        key.sign(&self.enroll(token, identity))
    }

    /// Whether whoever sent it has the key it wants to enroll.
    pub fn is_enroll(&self, token: &Token, identity: &Identity, sig: &Signature) -> bool {
        is_signed(&identity.verify_key, &self.enroll(token, identity), sig)
    }

    pub fn sign_hello(&self, key: &SigningKey, machine_id: &str, instance_id: &str) -> Signature {
        key.sign(&self.hello(machine_id, instance_id))
    }

    /// Whether it comes from the machine enrolled with this identity.
    pub fn is_hello(&self, identity: &Identity, instance_id: &str, sig: &Signature) -> bool {
        let hello = self.hello(&identity.machine_id, instance_id);
        is_signed(&identity.verify_key, &hello, sig)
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

    /// Of its text. All that a hub keeps of it, and its name there.
    pub fn hash(&self) -> Hash {
        Hash::of(self.text().as_bytes())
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

impl Serialize for Token {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text())
    }
}

impl<'de> Deserialize<'de> for Token {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| de::Error::custom("not an enrollment token"))
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::{self, HubFrame, MachineFrame, Names, Peer, Status, Tombstone};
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
        let token: Token = read(&given["token"]);
        let instance = given["instance_id"].as_str().unwrap();
        let identity: Identity = read(&vectors["identity"]);
        assert_eq!(session.hub_id, read(&vectors["hub_id"]));
        assert_eq!(token.hub_id, session.hub_id);
        assert_eq!(token.hash(), read(&vectors["token_sha256"]));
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
        assert_eq!(bytes, session.enroll(&token, &identity));
        assert!(session.is_enroll(&token, &identity, &sig));
        let (bytes, sig) = signed("hello");
        assert_eq!(bytes, session.hello(machine_id, instance));
        assert!(session.is_hello(&identity, instance, &sig));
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
        let enroll = session.sign_enroll(&key, &token, &identity);
        assert!(session.is_enroll(&token, &identity, &enroll));
        assert!(!session.is_enroll(&other, &identity, &enroll));
        assert!(!session.is_hello(&identity, instance, &enroll));

        let mut sandbox = identity.clone();
        sandbox.kind = Kind::Sandbox;
        let mut renamed = identity.clone();
        renamed.machine_id = "0123456789ac".to_owned();
        assert!(identity.is_valid() && !sandbox.is_valid() && !renamed.is_valid());
        assert!(!session.is_enroll(&token, &sandbox, &enroll));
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
        let enroll_sig = session.sign_enroll(&key, &token, &identity);
        let challenge_sig = session.sign_challenge(&hub_key);
        let entry =
            |bytes: Vec<u8>, sig: &Signature| json!({"bytes": HEXLOWER.encode(&bytes), "sig": sig});
        let names = Names {
            name: "laptop".to_owned(),
            was: vec!["old-laptop".to_owned()],
        };
        let status: Status = read(&json!({
            "admission": "draining",
            "retire_at": 1_800_000_000,
            "capabilities": {
                "os": "linux", "arch": "x86_64", "harnesses": ["claude", "codex"], "tags": ["gpu"],
            },
            "projects": ["mellow-hollow-brood"],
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
                token: token.clone(),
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
            HubFrame::Welcome {
                named,
                heartbeat_ms: 15_000,
                lease_ms: 45_000,
            },
            HubFrame::Peer(Box::new(Peer {
                identity: identity.clone(),
                names,
                online: false,
                last_seen: Some(1_790_000_000),
                status,
            })),
            HubFrame::Tombstone(Tombstone {
                machine_id: "ba9876543210".to_owned(),
                kind: Kind::Sandbox,
                at: 1_790_000_000,
            }),
            HubFrame::PeersEnd,
            HubFrame::Drain {
                retire_at: Some(1_800_000_000),
                reason: Some("it moves".to_owned()),
            },
        ];
        let vectors = json!({
            "about": "What crates/meridian/src/hub/keys.rs and frame.rs define. The keys are for tests only.",
            "given": {
                "machine_pkcs8": BASE64URL_NOPAD.encode(&key.to_pkcs8()),
                "machine_key": key.verify_key(),
                "hub_pkcs8": BASE64URL_NOPAD.encode(&hub_key.to_pkcs8()),
                "hub_key": hub_key.verify_key(),
                "machine_nonce": session.machine_nonce,
                "hub_nonce": session.hub_nonce,
                "protocol_version": session.protocol_version,
                "token": token,
                "instance_id": instance_id,
            },
            "hub_id": session.hub_id,
            "token_sha256": token.hash(),
            "fingerprint": identity.fingerprint(),
            "signed": {
                "identity": entry(identity.own_signed(), &identity.sig),
                "challenge": entry(session.challenge(), &challenge_sig),
                "enroll": entry(session.enroll(&token, &identity), &enroll_sig),
                "hello": entry(session.hello(&identity.machine_id, instance_id), &hello_sig),
            },
            "identity": identity,
            "machine_frames": machine_frames,
            "hub_frames": hub_frames,
        });
        let text = serde_json::to_string_pretty(&vectors).unwrap() + "\n";
        std::fs::write(VECTORS, text).unwrap();
    }
}
