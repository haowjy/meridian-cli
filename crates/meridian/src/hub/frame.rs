//! What a machine and its hub say to each other: one JSON object in each WebSocket text message.
//!
//! ```text
//! machine                     hub
//!   open            ->
//!                   <-        challenge
//!   enroll          ->                      once, with what a token gives
//!                   <-        enrolled      and the connection is over
//!   leave           ->                      or this, at the end
//!                   <-        left          and the connection is over
//!   hello           ->                      or this, every other time
//!                   <-        welcome, then a peer or tombstone for each other machine, then peers_end
//!   status          <->       peer, tombstone      as things change
//!   circuit_*       <->       circuit_*     also from `welcome` on
//! ```
//!
//! # Circuits
//!
//! A machine takes part from the hub's `welcome` until its connection ends. A circuit is a stream of bytes in each direction between two machines. The machine that wants one says
//! `circuit_open` with a number that it chooses, odd and higher than any it chose before on this connection. The hub
//! tells the other machine with a number of its own choice, even and rising in the same way. So a circuit has
//! another number on each of its two connections, and no number is used twice. What still comes for a circuit
//! that is over is ignored; what comes for one that never was ends the connection. Nobody answers an opening: the
//! opener may send at once.
//!
//! Its bytes come in WebSocket **binary** messages, and nothing else does: the number in four bytes, big-endian,
//! then at least one byte and at most [`MAX_FRAME`] less those four. A sender should cut at [`DATA_CUT`], so that
//! other circuits get their turn. A hub gives everything about machines no more of a connection than its circuits.
//!
//! In each direction a sender may be [`WINDOW`] bytes ahead of the reader. As the reader takes bytes, its
//! machine says `circuit_window` with their number, at once. The hub passes that on, and may add several together
//! first: it can hold back up to [`WINDOW_STEP`] until there is more, so a sender must not wait for the last of its
//! window. Whoever sends more than it may, grants more than it was sent, or grants 0 bytes, loses its connection. A
//! reader may take as long as it likes, and costs one window. But a whole connection that takes no frame for 60 seconds
//! while one waits is ended, by either side.
//!
//! `circuit_close` ends a circuit in both directions, and says why ([`CircuitEnd`]). After `done` the bytes sent before
//! it still arrive, and then the `circuit_close`; after any other reason they may not. The hub passes on whatever else
//! a machine says there as `refused`. A circuit can't be closed in one direction only: that is for what is spoken
//! inside. So a side should close with `done` only once it has read there that the other one has said all it wanted.
//!
//! A circuit counts for a machine from its `circuit_open` until it is over for that machine: until the machine has said
//! `circuit_close`, or was sent it. Each may have [`MOST_CIRCUITS`], and [`MOST_FROM_ONE`] of those from one other machine;
//! one more is closed with `too_many`, which also comes once a connection has no numbers left. Whoever opens more
//! while [`MOST_UNHEARD`] are open or were closed and it hasn't taken that yet, loses its connection. The numbers here
//! are part of the protocol.
//!
//! # Times and growing
//!
//! No machine reads another's clock, so a time is said as how many seconds it is from now, and each side counts from
//! its own.
//!
//! Whether the other side lives is asked with WebSocket's own pings, by the machine.
//!
//! Neither side minds a field or a type it doesn't know, so both can be added. Anything else that changes needs
//! another [`PROTOCOL_VERSION`].

use super::keys::{Identity, Kind, Nonce, Proof, Signature, TokenId, VerifyKey};
use crate::machine::is_machine_name;
pub use crate::wire::HubAdmission as Admission;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const PROTOCOL_VERSION: u32 = 1;
pub const PATH: &str = "/v1/daemon/ws";

/// Of one frame as it is sent. Every frame fits, however many machines there are.
pub const MAX_FRAME: usize = 64 << 10;
/// Of what a machine says about itself, as JSON. With its identity it still fits in one frame.
pub const MAX_STATUS: usize = 32 << 10;
const MAX_FORMER_NAMES: usize = 16;

/// How far the sender on a circuit may be ahead of the reader.
pub const WINDOW: usize = 256 << 10;
/// The hub tells a sender of its window only once there is this much of it.
pub const WINDOW_STEP: usize = WINDOW / 4;
/// Of one machine at a time, whoever opened them.
pub const MOST_CIRCUITS: usize = 128;
/// Of those, the ones that one other machine has opened.
pub const MOST_FROM_ONE: usize = MOST_CIRCUITS / 2;
/// With those that the hub couldn't yet say are over.
pub const MOST_UNHEARD: usize = 2 * MOST_CIRCUITS;
/// What one turn of a circuit sends at most. Larger is a little faster on a fast link, and has a new circuit wait
/// longer behind busy ones on a slow one.
pub const DATA_CUT: usize = 8 << 10;

/// How often a machine pings, whatever else is said: it keeps its place, and learns whether the hub is there. This
/// and the next are part of the protocol.
pub const HEARTBEAT: Duration = Duration::from_secs(15);
/// How long a machine that isn't heard still counts as online.
pub const LEASE: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MachineFrame {
    Open {
        protocol_version: u32,
        build: String,
        nonce: Nonce,
    },
    Enroll {
        token_id: TokenId,
        proof: Proof,
        identity: Identity,
        #[serde(flatten)]
        names: Names,
        sig: Signature,
    },
    /// The hub has the identity already.
    Hello {
        machine_id: String,
        /// 32 hexadecimal digits, made anew by each daemon. It tells a machine that is back from its clone.
        instance_id: String,
        #[serde(flatten)]
        names: Names,
        status: Status,
        sig: Signature,
    },
    /// All of it again, whatever has changed.
    Status(Status),
    CircuitOpen {
        circuit: u32,
        /// The other machine's ID.
        to: String,
    },
    CircuitWindow {
        circuit: u32,
        bytes: u32,
    },
    /// The reason is `done` or `refused`.
    CircuitClose {
        circuit: u32,
        reason: CircuitEnd,
    },
    /// This home gives the machine's key up. It says nothing of any other that has it.
    Leave {
        machine_id: String,
        sig: Signature,
    },
    #[serde(other, skip_serializing)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HubFrame {
    Challenge {
        protocol_version: u32,
        build: String,
        hub_key: VerifyKey,
        nonce: Nonce,
        sig: Signature,
    },
    Enrolled(Named),
    Welcome(Named),
    /// A machine as it is now, in place of anything said of it before.
    Peer(Box<Peer>),
    Tombstone(Tombstone),
    /// Every machine has been named. One that wasn't is no longer there.
    PeersEnd,
    CircuitOpen {
        circuit: u32,
        /// Who opened it: the machine on whose connection the hub heard it.
        from: String,
    },
    CircuitWindow {
        circuit: u32,
        bytes: u32,
    },
    CircuitClose {
        circuit: u32,
        reason: CircuitEnd,
    },
    /// It is on disk.
    Left,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// Why a circuit is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitEnd {
    /// One side has said all it wanted to, and wants to hear no more.
    Done,
    /// The other machine doesn't take it.
    Refused,
    /// The other machine isn't connected.
    Offline,
    /// The hub has no such machine besides the one that asks.
    UnknownMachine,
    /// One of the two machines has as many as it may.
    TooMany,
    /// The other machine's connection to the hub ended, or it was revoked or has left.
    MachineGone,
    /// This machine's own connection to the hub ended. Never in a frame.
    #[serde(skip)]
    HubGone,
    /// From a newer build.
    #[serde(other, skip_serializing)]
    Unknown,
}

impl std::fmt::Display for CircuitEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Done => "the hub says that the other machine has closed the connection",
            Self::Refused => "the hub says that the other machine refuses the connection",
            Self::Offline => "the hub says that the other machine isn't connected to it",
            Self::UnknownMachine => "the hub says that it has no such machine",
            Self::TooMany => "the hub says that one of the two machines has too many connections",
            Self::MachineGone => {
                "the hub says that the other machine has lost its connection to it"
            }
            Self::HubGone => "the connection to the hub is gone",
            Self::Unknown => "the hub has ended the connection",
        })
    }
}

impl std::error::Error for CircuitEnd {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Names {
    pub name: String,
    /// The names it had before, the latest first, and not all of them if they are many.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub was: Vec<String>,
}

/// What the hub calls a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Named {
    pub name: String,
    /// The name it asked for, which another machine has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_conflict: Option<String>,
}

/// What a machine says about itself. Nobody vouches for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub admission: Admission,
    /// In how many seconds it goes away, whatever still runs. Below zero when that was before now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retires_in: Option<i64>,
    #[serde(default)]
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub arch: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Peer {
    pub identity: Identity,
    #[serde(flatten)]
    pub names: Names,
    pub online: bool,
    /// Another one each time that it connects: it may have been away for less than [`LEASE`]. Absent while it is lost and
    /// still counts as online.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<u64>,
    /// How many seconds ago it was last online, unless it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_ago: Option<u64>,
    pub status: Status,
}

/// A machine that was revoked on the hub, or has left it. It is a peer again once it has enrolled with another key, or
/// after it left also when another home comes with the one it had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub machine_id: String,
    pub kind: Kind,
    /// How many seconds ago.
    pub ago: u64,
    /// It said itself that it leaves.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub left: bool,
}

/// How long it is until then. Below zero when it was before now.
pub fn until(at: u64, now: u64) -> i64 {
    i64::try_from(i128::from(at) - i128::from(now)).unwrap_or(i64::MAX)
}

/// The other way round, by this machine's clock.
pub fn from_now(seconds: i64, now: u64) -> u64 {
    now.saturating_add_signed(seconds)
}

impl Names {
    /// Of all the names a machine had, the latest: the others stay in its own file.
    pub fn new(name: String, mut was: Vec<String>) -> Self {
        was.truncate(MAX_FORMER_NAMES);
        Self { name, was }
    }

    pub fn is_valid(&self) -> bool {
        self.was.len() <= MAX_FORMER_NAMES
            && is_machine_name(&self.name)
            && self.was.iter().all(|name| is_machine_name(name))
    }
}

impl Status {
    /// Whether it may be passed on: it fits, and no text in it can move a terminal's cursor.
    pub fn is_valid(&self) -> bool {
        let Capabilities { os, arch, tags } = &self.capabilities;
        let mut texts = [os, arch].into_iter().chain(tags);
        let clean = |text: &String| !text.contains(char::is_control);
        texts.all(clean) && serde_json::to_vec(self).is_ok_and(|json| json.len() <= MAX_STATUS)
    }
}

pub fn is_instance_id(text: &str) -> bool {
    let is_digit = |it| matches!(it, b'0'..=b'9' | b'a'..=b'f');
    text.len() == 32 && text.bytes().all(is_digit)
}

/// The frame as it is sent, unless it is too long.
pub fn encode(frame: &impl Serialize) -> Option<String> {
    let text = serde_json::to_string(frame).ok()?;
    (text.len() <= MAX_FRAME).then_some(text)
}

pub fn decode<T: DeserializeOwned>(text: &str) -> Option<T> {
    let fits = text.len() <= MAX_FRAME;
    fits.then(|| serde_json::from_str(text).ok()).flatten()
}

/// The circuit and its bytes, from a binary message.
pub fn decode_data(message: &[u8]) -> Option<(u32, &[u8])> {
    let (circuit, bytes) = message.split_first_chunk()?;
    let fits = message.len() <= MAX_FRAME && !bytes.is_empty();
    fits.then_some((u32::from_be_bytes(*circuit), bytes))
}

/// Why a hub ends a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Refusal {
    VersionMismatch,
    BadFrame,
    UnknownMachine,
    Revoked,
    BadSignature,
    TokenUnknown,
    TokenExpired,
    TokenUsed,
    TokenKind,
    AlreadyEnrolled,
    IdentityRevoked,
    TooSlow,
    Duplicate,
    Superseded,
    Busy,
}

/// How a connection was closed, as a WebSocket says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub code: u16,
    /// A word for a program, `: `, and a sentence for a person.
    pub reason: String,
}

impl Refusal {
    pub const ALL: [Self; 15] = [
        Self::VersionMismatch,
        Self::BadFrame,
        Self::UnknownMachine,
        Self::Revoked,
        Self::BadSignature,
        Self::TokenUnknown,
        Self::TokenExpired,
        Self::TokenUsed,
        Self::TokenKind,
        Self::AlreadyEnrolled,
        Self::IdentityRevoked,
        Self::TooSlow,
        Self::Duplicate,
        Self::Superseded,
        Self::Busy,
    ];

    /// The numbers are the protocol's: 4400 for what this pair can't speak, 4401 for a machine the hub doesn't
    /// let in, 4403 for a refused enrollment and 4409 for a clone. After the others, trying again helps.
    pub fn closed(self) -> Closed {
        let (code, reason) = match self {
            Self::VersionMismatch => {
                let build = crate::wire::BUILD;
                let reason = format!(
                    "version_mismatch: the hub speaks version {PROTOCOL_VERSION} (build {build})"
                );
                return Closed { code: 4400, reason };
            }
            Self::BadFrame => (4400, "bad_frame: the hub can't read what it was sent"),
            Self::UnknownMachine => (
                4401,
                "unknown_machine: this hub has no such machine with this key",
            ),
            Self::Revoked => (4401, "revoked: this machine was revoked on the hub"),
            Self::BadSignature => (4403, "bad_signature: the identity isn't signed by its key"),
            Self::TokenUnknown => (4403, "token_unknown: this hub made no such token"),
            Self::TokenExpired => (4403, "token_expired: the token has expired; make another"),
            Self::TokenUsed => (
                4403,
                "token_used: the token has enrolled all the machines it may",
            ),
            Self::TokenKind => (
                4403,
                "token_kind: the token is for the other kind, machine or sandbox",
            ),
            Self::AlreadyEnrolled => (
                4403,
                "machine_id_already_enrolled: it has another key; revoke that machine first",
            ),
            Self::IdentityRevoked => (
                4403,
                "identity_revoked: this key was revoked; enroll with a new one",
            ),
            Self::TooSlow => (4408, "too_slow: nothing came or went in time"),
            Self::Duplicate => (
                4409,
                "duplicate_machine: two copies of this machine connect",
            ),
            Self::Superseded => (4410, "superseded: this machine has connected again"),
            Self::Busy => (4429, "busy: the hub can't do this now"),
        };
        let reason = reason.to_owned();
        Closed { code, reason }
    }
}

impl Closed {
    /// Whether trying again soon is no use. For a clone it is: the hub's owner lets it in again, and it is to come back
    /// by itself then.
    pub fn is_lasting(&self) -> bool {
        matches!(self.code, 4400 | 4401 | 4403)
    }

    /// The word for a program, and the sentence. Without a word all of it is the sentence.
    pub fn parts(&self) -> (&str, &str) {
        self.reason.split_once(": ").unwrap_or(("", &self.reason))
    }

    pub fn is(&self, refusal: Refusal) -> bool {
        self.parts().0 == refusal.closed().parts().0
    }
}

#[cfg(test)]
mod tests {
    use super::super::keys::{Identity, Session, SigningKey, Token};
    use super::*;

    #[test]
    fn the_largest_frames_fit() {
        let key = SigningKey::generate();
        let id = "0123456789ab";
        let identity = Identity::sign(&key, id, Kind::Machine);
        let name = format!("m{}", "0".repeat(62));
        let names = Names::new(name.clone(), vec![name.clone(); 2 * MAX_FORMER_NAMES]);
        let mut status = Status {
            retires_in: Some(i64::MIN),
            admission: Admission::Accepting,
            ..Status::default()
        };
        while status.is_valid() {
            status.capabilities.tags.push("\"".repeat(100));
        }
        status.capabilities.tags.pop();
        let session = Session {
            hub_id: key.hub_id(),
            machine_nonce: Nonce::random(),
            hub_nonce: Nonce::random(),
            protocol_version: PROTOCOL_VERSION,
        };
        let token = Token::generate(session.hub_id);
        let sig = session.sign_enroll(&key, &token.id(), &identity);
        assert!(names.is_valid() && status.is_valid());
        let hello = MachineFrame::Hello {
            machine_id: id.to_owned(),
            instance_id: "0".repeat(32),
            names: names.clone(),
            status: status.clone(),
            sig: sig.clone(),
        };
        let enroll = MachineFrame::Enroll {
            token_id: token.id(),
            proof: session.prove(&token, &identity),
            identity: identity.clone(),
            names: names.clone(),
            sig,
        };
        let peer = HubFrame::Peer(Box::new(Peer {
            identity,
            names,
            online: false,
            connection: None,
            seen_ago: Some(u64::MAX),
            status,
        }));
        assert!(encode(&hello).is_some() && encode(&enroll).is_some());
        assert!(encode(&peer).is_some());
    }

    #[test]
    fn every_refusal_fits_a_close_frame_and_is_known_again() {
        for refusal in Refusal::ALL {
            let closed = refusal.closed();
            assert!(closed.reason.len() <= 123, "{closed:?}");
            let same = Refusal::ALL.into_iter().filter(|it| closed.is(*it));
            assert_eq!(same.collect::<Vec<_>>(), [refusal]);
        }
    }
}
