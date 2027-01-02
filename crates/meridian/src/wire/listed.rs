//! Answers that list things or say how Meridian is set up. `--json` prints them as they are, so a name here
//! is one that scripts read.

use super::{ChatReports, HubPresence, HubProblem, RemoteScope};
use crate::config::load::EnvStanding;
use crate::git::PROJECT_FILE;
use meridian_engine::adapter::HarnessKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Which spawns to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpawnView {
    /// The latest, whatever their status.
    Recent,
    /// Those that may still change by themselves.
    Active,
    All,
}

/// Threads, the latest first.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ThreadList {
    /// This one's name.
    pub machine: String,
    /// The one project listed. Absent for every project here.
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    #[serde(rename = "spawns")]
    pub threads: Vec<ThreadSummary>,
    /// How many there are, when these aren't all.
    pub total_count: Option<usize>,
    pub truncated: bool,
    /// The other machines that this list is of too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_machines: Vec<OtherMachine>,
    /// Why other machines aren't in it, or it isn't known how something on one is now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<HubProblem>,
}

/// How well it is known what another machine runs.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OtherMachine {
    pub name: String,
    pub machine_id: String,
    pub presence: HubPresence,
    /// Seconds since 1970, of one that isn't online.
    pub last_seen: Option<u64>,
    /// How long ago it said what it runs. Absent if it never has.
    pub heard_seconds_ago: Option<u64>,
    /// It hadn't answered yet when this list was made.
    pub being_asked: bool,
    /// Why nothing new comes from it.
    pub problem: Option<HubProblem>,
}

impl ThreadSummary {
    pub(super) fn names_mut(&mut self) -> impl Iterator<Item = &mut String> {
        let others = [
            &mut self.spawn_id,
            &mut self.chat_id,
            &mut self.parent,
            &mut self.forked_from,
        ];
        let reports = self.chat_reports.iter_mut();
        let reports = reports.flat_map(|it| it.ready.iter_mut().chain(&mut it.on_their_way));
        std::iter::once(&mut self.handle)
            .chain(others.into_iter().flatten())
            .chain(reports.map(|it| &mut it.handle))
    }
}

/// One thread in a list. Times are UTC, as RFC 3339 has them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSummary {
    pub handle: String,
    /// `chat` or `spawn`.
    pub kind: String,
    /// The handle again, of a spawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_id: Option<String>,
    /// The handle again, of a chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    pub status: String,
    /// It asks for a permission.
    pub waiting_permission: bool,
    /// Whoever asks was given a report of it before, and nobody can tell whether that arrived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_not_have_arrived: bool,
    /// Of a chat that this machine runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_reports: Option<ChatReports>,
    pub idle: Option<IdleSummary>,
    pub harness: Option<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub work_id: Option<String>,
    pub desc: Option<String>,
    pub parent: Option<String>,
    pub forked_from: Option<String>,
    pub project_id: String,
    /// The project has the same ID on every machine. Never compare one that hasn't across machines.
    pub project_shared: bool,
    pub project_name: Option<String>,
    pub project_root: Option<PathBuf>,
    pub task_dir: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    /// What a person calls its terminal.
    pub terminal: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// Of its last process, once that has ended.
    pub duration_secs: Option<f64>,
    /// Of its last process, so far too.
    pub elapsed_secs: Option<f64>,
    /// The one that runs it. Absent for this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Nothing comes from that machine now. The list's `problems` say why.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreachable: bool,
    /// The machine that it runs for, when that is another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_for: Option<String>,
    /// Only between machines: the key of the start by which it runs for the other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// How long ago another machine said this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_age_seconds: Option<u64>,
    /// Whether that one is there now. If it isn't, the rest is as it was then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_presence: Option<HubPresence>,
}

/// Since when a thread has had nothing to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdleSummary {
    pub since: String,
    pub seconds: u64,
    /// Until when its provider keeps its prompt cache.
    pub warm_until: String,
    pub warm: bool,
    /// Its provider doesn't say that, so it is a guess.
    pub ttl_estimated: bool,
}

/// Conversations of threads, in groups, as what they share would else be said ten thousand times.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ConversationList {
    pub groups: Vec<ConversationGroup>,
    /// There are more: ask again with this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConversationGroup {
    #[schemars(with = "String")]
    pub harness: HarnessKind,
    /// Where the CLI kept them.
    pub store: PathBuf,
    /// The project's root, or its ID where it has none.
    pub project: String,
    /// The project's folder on disk, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<PathBuf>,
    /// It is the caller's own project. In another one a handle may mean another thread to them.
    pub is_own: bool,
    pub conversations: Vec<Conversation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Conversation {
    pub handle: String,
    /// What its CLI calls it.
    pub id: String,
    /// When anything last happened to the thread.
    pub updated_ms: u64,
    /// The thread isn't over, so the conversation may have gone on since.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alive: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct WorkList {
    pub items: Vec<WorkItem>,
    /// Why there are none, or what couldn't be read.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct WorkItem {
    pub name: String,
    pub status: Option<String>,
    pub goal: Option<String>,
    pub description: Option<String>,
    pub created_at: Option<String>,
    pub archived_at: Option<String>,
    pub work_dir: PathBuf,
}

impl WorkItem {
    /// What its threads know it by.
    pub fn dir_name(&self) -> Option<String> {
        let name = self.work_dir.file_name()?;
        Some(name.to_string_lossy().into_owned())
    }
}

/// The orders that a project's people have for its agents, and the work of whoever asks.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct StandingOrders {
    pub project: Option<String>,
    pub project_id: Option<String>,
    pub agent: Option<String>,
    /// Of an agent that asks: whether it may start spawns.
    pub may_spawn: Option<bool>,
    pub spawn_id: Option<String>,
    pub chat_id: Option<String>,
    pub standing: Vec<StandingFile>,
    pub warnings: Vec<String>,
    pub work: Option<WorkItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct StandingFile {
    /// `project`, or `agent` for the asking agent's own.
    pub scope: String,
    pub store: String,
    pub path: PathBuf,
    pub text: String,
}

/// What reading the configuration again did, or with `dry_run` would do.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConfigReloaded {
    pub generation: u64,
    pub dry_run: bool,
    /// Keys by when their change applies: `live`, `next-spawn` or `restart`.
    pub changed: BTreeMap<String, Vec<String>>,
    pub warnings: Vec<ConfigNotice>,
    pub forced: Option<ForcedRebuild>,
    /// What of the project's `[env]` and folders its owner hasn't answered for, by name. They count once they have.
    pub unconfirmed: Vec<String>,
}

/// `[env]` and the folders in the project's `meridian.toml`, which are one question. **It has values, which may be secret**: only its owner is given
/// one, and shows it nowhere but at their terminal.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EnvReview {
    /// The project's root. Goes back with the answer.
    pub place: PathBuf,
    /// Goes back with the answer too: it is about this and nothing later.
    pub seen: String,
    pub standing: EnvStanding,
    pub variables: Vec<EnvVariable>,
    /// The folders' paths, by `workspace.<name>` and `context.<name>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<EnvVariable>,
    /// Those that the last answer was about too, and that are there no more.
    pub gone: Vec<String>,
}

impl EnvReview {
    /// What of it has no answer yet, without a value.
    pub fn open(&self) -> Vec<String> {
        let variables = self.variables.iter().map(|it| format!("[env] {}", it.name));
        let folders = self.folders.iter().map(|it| format!("[{}]", it.name));
        variables
            .chain(folders)
            .filter(|_| self.standing == EnvStanding::Unanswered)
            .map(|it| format!("`{it}` in {PROJECT_FILE}"))
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EnvVariable {
    pub name: String,
    pub value: String,
    /// Since the last answer. Absent also where there was none.
    pub change: Option<EnvChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnvChange {
    New,
    Changed,
}

/// Which threads `config reload --force` has start by the new configuration next time.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct ForcedRebuild {
    pub warning: String,
    pub marked: Vec<String>,
    /// Open chats, which only their person restarts.
    pub skipped_interactive: Vec<String>,
    /// Their account is another one now, and a conversation can't move to it.
    pub incompatible_identity: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConfigNotice {
    pub code: String,
    pub key: String,
    pub path: Option<PathBuf>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConfigShown {
    pub generation: u64,
    pub project_id: Option<String>,
    pub project_root: Option<PathBuf>,
    /// Where Mars has this project's agents and models.
    pub mars_root: Option<PathBuf>,
    /// Why the files as they are now aren't in use.
    pub last_reload_error: Option<String>,
    pub warnings: Vec<ConfigNotice>,
    pub settings: Vec<ConfigSetting>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ConfigSetting {
    pub key: String,
    /// Absent when it isn't set and has no default.
    pub value: Option<Value>,
    /// The files it comes from, lowest first.
    pub source: String,
    /// When a change of it applies.
    pub tier: String,
    /// Which files may set it.
    pub scope: String,
    pub merge: String,
    /// It is set, and only its owner is shown what to.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redacted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OperationSchemas {
    /// Meridian's version.
    pub build: String,
    pub operations: Vec<OperationSchema>,
}

/// All a client has to know to ask for one operation.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct OperationSchema {
    pub name: String,
    /// Absent for one that only Meridian's own programs use.
    pub cli_command: Option<String>,
    pub internal: bool,
    /// What another machine needs to be allowed.
    pub remote_scope: RemoteScope,
    pub caller_policy: String,
    /// Asking again without a request key does nothing more.
    pub idempotent: bool,
    pub input: Value,
    pub output: Value,
}
