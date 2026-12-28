//! What is asked of this machine's own place at a hub, and what the daemon answers. Times are seconds since
//! 1970, and a fingerprint is in hexadecimal.

use crate::config::schema::HubKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubEnrolled {
    pub hub_id: String,
    pub kind: HubKind,
    /// The daemon that answers is the home's service.
    pub supervised: bool,
}

/// Something the owner should know, and what to do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HubProblem {
    /// For a program.
    pub code: String,
    pub message: String,
    pub next_step: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HubConnection {
    NotJoined,
    /// Until the hub has named every machine.
    Connecting,
    Connected,
    /// It will try again by itself, at `next_try`.
    Waiting,
    /// What the configuration says of the hub can't be used.
    Unusable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HubAdmission {
    #[default]
    Accepting,
    /// It finishes what it has and takes nothing new.
    Draining,
    /// It has finished, and takes nothing new until its owner says otherwise.
    Drained,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubStatus {
    pub connection: HubConnection,
    pub url: Option<String>,
    pub hub_id: Option<String>,
    pub connected_since: Option<u64>,
    pub next_try: Option<u64>,
    /// What the others know this machine by: what the hub calls it, once it has said so.
    pub name: String,
    pub machine_id: String,
    /// What it joined as. Until then, what it would.
    pub kind: HubKind,
    /// Absent until it has joined.
    pub fingerprint: Option<String>,
    pub admission: HubAdmission,
    pub retire_at: Option<u64>,
    /// Spawns and chats that aren't over.
    pub running: usize,
    /// How many machines. Absent when the file that says so can't be read.
    pub trusted: Option<usize>,
    /// The connection's own first.
    pub problems: Vec<HubProblem>,
}

/// What a machine leaves behind at a hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HubPlace {
    /// Nothing: its key is refused from now on.
    GivenUp,
    /// Another home may be this machine too, by a copy, so its key stays good for that one.
    Kept,
    /// The same, and nobody with this key is let in before the hub's owner says so.
    ShutOut,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubLeft {
    /// False when there was nothing to leave.
    pub was_joined: bool,
    /// There was a key from a join that didn't finish, and it is deleted.
    pub was_unfinished: bool,
    /// What this machine was at the hub. After leaving one of several homes that were it, this home gets another ID.
    pub machine_id: String,
    /// Absent when the hub couldn't be told.
    pub place: Option<HubPlace>,
    /// Why the hub couldn't be told, if it couldn't.
    pub hub_not_told: Option<String>,
    /// Machines that this one goes on trusting. Absent when the file that says so can't be read.
    pub trusted: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubMachines {
    pub connection: HubConnection,
    pub machines: Vec<HubMachine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubMachine {
    /// Of a trusted machine, the name it was trusted under. Absent when the hub's name for it would mean
    /// another machine here.
    pub name: Option<String>,
    /// Where that is another.
    pub hub_name: Option<String>,
    pub machine_id: String,
    /// Unknown while the hub shows no record that the trusted key has signed.
    pub kind: Option<HubKind>,
    pub trusted: bool,
    pub approved_at: Option<u64>,
    /// Of a trusted machine, the one that was approved.
    pub fingerprint: Option<String>,
    pub presence: HubPresence,
    pub last_seen: Option<u64>,
    pub admission: Option<HubAdmission>,
    pub retire_at: Option<u64>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub tags: Vec<String>,
    pub problem: Option<HubProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubCandidate {
    pub machine_id: String,
    pub name: String,
    pub kind: HubKind,
    pub fingerprint: String,
    /// Of the key that is trusted now, if there is one.
    pub trusted_fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubTrust {
    pub machines: Vec<HubTrustChange>,
    /// By `trust --all`, with the reason.
    pub skipped: Vec<HubProblem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HubChange {
    Trusted,
    /// With another key than before.
    Replaced,
    Removed,
    Unchanged,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HubTrustChange {
    pub machine_id: String,
    pub name: String,
    pub fingerprint: String,
    pub change: HubChange,
}
