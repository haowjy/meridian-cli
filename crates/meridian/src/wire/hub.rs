//! What is asked of this machine's own place at a hub, and what the daemon answers. Times are seconds since
//! 1970, and a fingerprint is in hexadecimal.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Only [`Status`](Self::Status) and [`List`](Self::List) are for anyone but the owner. Each can be repeated:
/// it finishes what an earlier one began.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "hub", rename_all = "snake_case")]
pub enum HubRequest {
    Join {
        url: String,
        token: String,
        /// Of a certificate to trust besides the system's.
        ca_cert: Option<PathBuf>,
    },
    Leave,
    Status,
    List,
    /// Answered once it is known how that went.
    Reconnect,
    /// What would be trusted, for a person to compare.
    Candidate {
        machine: String,
    },
    Trust {
        machine: String,
        /// What the person has compared, or was told by the machine's own owner.
        fingerprint: String,
        /// In place of the key that was trusted before.
        replace: bool,
    },
    TrustAll,
    Distrust {
        machine: String,
    },
    Drain {
        retire_at: Option<u64>,
    },
    CancelDrain,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "hub", rename_all = "snake_case")]
pub enum HubAnswer {
    /// After joining, reconnecting and draining too.
    Status(Box<HubStatus>),
    Left(HubLeft),
    Machines(HubMachines),
    Candidate(HubCandidate),
    Trust(HubTrust),
}

/// Something the owner should know, and what to do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubProblem {
    /// For a program.
    pub code: String,
    pub message: String,
    pub next_step: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubConnection {
    NotJoined,
    Connecting,
    Connected,
    /// It will try again by itself, at `next_try`.
    Waiting,
    /// What the configuration says of the hub can't be used.
    Unusable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubStatus {
    pub connection: HubConnection,
    pub url: Option<String>,
    pub hub_id: Option<String>,
    pub connected_since: Option<u64>,
    pub next_try: Option<u64>,
    /// What the others know this machine by: what the hub calls it, once it has said so.
    pub name: String,
    pub machine_id: String,
    /// `machine` or `sandbox`.
    pub kind: String,
    /// Absent until it has a key, which joining makes.
    pub fingerprint: Option<String>,
    /// `accepting`, `draining` or `drained`.
    pub admission: String,
    pub retire_at: Option<u64>,
    /// Spawns and chats that aren't over.
    pub running: usize,
    /// How many machines. Absent when the file that says so can't be read.
    pub trusted: Option<usize>,
    /// The connection's own first.
    pub problems: Vec<HubProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubLeft {
    /// False when there was nothing to leave.
    pub was_joined: bool,
    /// Why the hub couldn't be told, if it couldn't.
    pub hub_not_told: Option<String>,
    /// Machines that this one goes on trusting. Absent when the file that says so can't be read.
    pub trusted: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubMachines {
    pub connection: HubConnection,
    pub machines: Vec<HubMachine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubPresence {
    Online,
    Offline,
    Revoked,
    Left,
    /// The hub knows no such machine.
    Absent,
    /// There is no connection to the hub to say so.
    Unknown,
}

/// Another machine. All but whether it is trusted, and what it was trusted as, is only what the hub says.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubMachine {
    /// Of a trusted machine, the name it was trusted under. Absent when the hub's name for it would mean
    /// another machine here.
    pub name: Option<String>,
    /// Where that is another.
    pub hub_name: Option<String>,
    pub machine_id: String,
    pub kind: Option<String>,
    pub trusted: bool,
    pub approved_at: Option<u64>,
    /// Of a trusted machine, the one that was approved.
    pub fingerprint: Option<String>,
    pub presence: HubPresence,
    pub last_seen: Option<u64>,
    pub admission: Option<String>,
    pub retire_at: Option<u64>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub tags: Vec<String>,
    pub problem: Option<HubProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubCandidate {
    pub machine_id: String,
    pub name: String,
    pub kind: String,
    pub fingerprint: String,
    /// Of the key that is trusted now, if there is one.
    pub trusted_fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubTrust {
    /// `trusted`, `replaced`, `removed` or `unchanged`.
    pub machines: Vec<HubTrustChange>,
    /// By `trust --all`, with the reason.
    pub skipped: Vec<HubProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubTrustChange {
    pub machine_id: String,
    pub name: String,
    pub fingerprint: String,
    pub change: String,
}
