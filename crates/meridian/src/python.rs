//! What Python Meridian recorded of the sessions it ran, as its own code reads that: `src/meridian/lib/state/`, in
//! `session_fold.py` and `spawn/`. **Nothing here writes or locks**: other programs use that home meanwhile, and a file's times may be
//! what one of them goes by.
//!
//! The records are of many builds, and some are damaged. What can't be read is named in [`Project::problems`] and passed over.

mod sessions;
mod spawns;
mod time;

use crate::transport::names_in;
use meridian_engine::adapter::{HarnessKind, Surroundings, native_store};
use meridian_engine::{HOME_VARIABLE, running_since};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
pub use sessions::Chat;
pub use spawns::{Launch, Spawn, State};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

/// One of the directories in `projects/`.
pub struct Project {
    /// The directory's name, which is the project's ID.
    pub id: String,
    pub chats: BTreeMap<String, Chat>,
    pub spawns: BTreeMap<String, Spawn>,
    pub problems: Vec<String>,
}

/// The directories in `projects/`, whatever they hold.
pub fn projects(home: &Path) -> io::Result<Vec<String>> {
    let mut names = names_in(&home.join("projects"))?;
    names.sort();
    Ok(names)
}

pub fn read(home: &Path, id: String) -> Project {
    let directory = home.join("projects").join(&id);
    let mut project = Project {
        id,
        chats: BTreeMap::new(),
        spawns: BTreeMap::new(),
        problems: Vec::new(),
    };
    let journal = directory.join("sessions.jsonl");
    match sessions::read(&journal, &mut project.problems) {
        Ok(chats) => project.chats = chats,
        Err(why) => project
            .problems
            .push(format!("{}: {why}", journal.display())),
    }
    let spawns = directory.join("spawns");
    match spawns::read(&spawns, &mut project.problems) {
        Ok(found) => project.spawns = found,
        Err(why) => project
            .problems
            .push(format!("{}: {why}", spawns.display())),
    }
    let policies = Policies {
        directory: directory.join("policies"),
        read: BTreeMap::new(),
    };
    project.settle(&directory, policies);
    project
}

impl Project {
    /// What needs more than one record: how each was started, and which still run.
    fn settle(&mut self, directory: &Path, mut policies: Policies) {
        for spawn in self.spawns.values_mut() {
            policies.resolve(&mut spawn.policy, &mut self.problems);
        }
        for chat in self.chats.values_mut() {
            policies.resolve(&mut chat.policy, &mut self.problems);
        }
        for id in with_live_owner(directory) {
            if let Some(chat) = self.chats.get_mut(&id) {
                chat.runs = true;
            }
        }
        // The one that such a process has gone on with has no owner of its own.
        for spawn in self.spawns.values().filter(|it| it.runs) {
            let shown = [&spawn.chat_id, &spawn.current_chat_id];
            for chat in shown.into_iter().flatten() {
                if let Some(chat) = self.chats.get_mut(chat) {
                    chat.runs = true;
                }
            }
        }
    }
}

/// The chats that a program has open, by the leases that those wrote.
fn with_live_owner(directory: &Path) -> Vec<String> {
    #[derive(Deserialize)]
    struct Lease {
        owner_pid: Option<u32>,
        owner_created_at_epoch: Option<f64>,
    }
    let directory = directory.join("sessions");
    // Without them nothing says who has a chat open.
    let mut chats = names_in(&directory).unwrap_or_default();
    chats.retain_mut(|name| {
        let Some(chat) = name.strip_suffix(".lease.json").map(str::to_owned) else {
            return false;
        };
        let lease = fs::read(directory.join(&*name)).ok();
        *name = chat;
        let lease = lease.and_then(|it| serde_json::from_slice::<Lease>(&it).ok());
        lease.is_some_and(|it| runs(it.owner_pid, it.owner_created_at_epoch))
    });
    chats
}

/// Whether the process that was born then still runs. It is taken to where nothing tells: whoever says that a session has ended while it
/// runs would have it opened twice.
fn runs(pid: Option<u32>, born: Option<f64>) -> bool {
    /// The clock may have been set since.
    const TOLERANCE: Duration = Duration::from_secs(1);
    let Some(pid) = pid else {
        return false;
    };
    let Ok(Some(since)) = running_since(pid) else {
        return false;
    };
    let Some(born) = born.and_then(|it| Duration::try_from_secs_f64(it).ok()) else {
        return true;
    };
    since.abs_diff(born) <= TOLERANCE
}

/// How a session was started, as far as it was recorded: Python's `LaunchPolicySnapshot`, of which this is what a session can be
/// started from again. Its environment isn't here, which can hold secrets.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Policy {
    #[serde(deserialize_with = "or_default")]
    pub agent: Option<String>,
    #[serde(deserialize_with = "or_default")]
    pub agent_opt_out: bool,
    #[serde(deserialize_with = "or_default")]
    agent_profile: AgentProfile,
    #[serde(deserialize_with = "or_default")]
    pub skills: Vec<String>,
    /// As they were asked for. Absent where an older build recorded only what they came to.
    #[serde(deserialize_with = "or_default")]
    pub requested_skills: Option<Vec<String>>,
    #[serde(deserialize_with = "or_default")]
    pub subagents: Vec<String>,
    #[serde(deserialize_with = "or_default")]
    pub extra_args: Vec<String>,
    #[serde(deserialize_with = "or_default")]
    pub execution_policy: ExecutionPolicy,
    #[serde(deserialize_with = "or_default")]
    pub model_selection_requested_token: Option<String>,
    #[serde(deserialize_with = "or_default")]
    pub model_selection_canonical_id: Option<String>,
    #[serde(deserialize_with = "or_default")]
    pub model_selection_harness_model_id: Option<String>,
    /// Which of them were chosen, and by what: `model_source` is `cli`, `overlay`, `profile`, `unset` or another.
    #[serde(deserialize_with = "or_default")]
    pub field_provenance: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ExecutionPolicy {
    #[serde(deserialize_with = "or_default")]
    pub effort: Option<String>,
    #[serde(deserialize_with = "or_default")]
    pub approval: Option<String>,
    #[serde(deserialize_with = "or_default")]
    pub sandbox: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct AgentProfile {
    #[serde(deserialize_with = "or_default")]
    name: Option<String>,
    #[serde(deserialize_with = "or_default")]
    path: Option<PathBuf>,
    #[serde(deserialize_with = "or_default")]
    mode: Option<String>,
}

impl Policy {
    /// By the name that Mars finds it by, which is its file's. An older build recorded the one that the profile gives itself.
    pub fn agent(&self) -> Option<&str> {
        let recorded = self.agent.as_deref()?;
        let profile = &self.agent_profile;
        let file = profile.path.as_deref().and_then(Path::file_stem);
        let file = file.and_then(|it| it.to_str());
        match profile.name.as_deref() == Some(recorded) {
            true => file.or(Some(recorded)),
            false => Some(recorded),
        }
    }

    /// Whether its profile let it start spawns. `None` where it had none, which didn't forbid it.
    pub fn may_spawn(&self) -> Option<bool> {
        self.agent()?;
        let is_primary = self.agent_profile.mode.as_deref() == Some("primary");
        Some(is_primary || !self.subagents.is_empty())
    }
}

/// One of another type than this build knows counts as none, and the rest is still read.
fn or_default<'de, D: serde::Deserializer<'de>, T: DeserializeOwned + Default>(
    from: D,
) -> Result<T, D::Error> {
    let value = Value::deserialize(from)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// Where a record says how its session was started.
#[derive(Debug, Clone)]
pub enum PolicyRef {
    /// In `policies/`, by this name.
    Kept(String),
    Read(Rc<Policy>),
}

impl PolicyRef {
    pub fn read(&self) -> Option<&Policy> {
        match self {
            Self::Read(policy) => Some(policy),
            Self::Kept(_) => None,
        }
    }

    fn of(hash: Option<String>, inline: Option<Box<Policy>>) -> Option<Self> {
        hash.map(Self::Kept)
            .or(inline.map(|it| Self::Read(it.into())))
    }
}

/// Many sessions have the same.
struct Policies {
    directory: PathBuf,
    read: BTreeMap<String, Option<Rc<Policy>>>,
}

impl Policies {
    fn resolve(&mut self, policy: &mut Option<PolicyRef>, problems: &mut Vec<String>) {
        let Some(PolicyRef::Kept(name)) = policy else {
            return;
        };
        let read = self.read.entry(name.clone()).or_insert_with_key(|name| {
            let path = self.directory.join(format!("{name}.json"));
            let read = || io::Result::Ok(serde_json::from_slice(&fs::read(&path)?)?);
            match read() {
                Ok(policy) => Some(Rc::new(policy)),
                Err(why) => {
                    problems.push(format!("{}: {why}", path.display()));
                    None
                }
            }
        });
        if let Some(read) = read {
            *policy = Some(PolicyRef::Read(read.clone()));
        }
    }
}

/// Where the conversation is, in the terms of [`crate::stores`]: Python records the directory that its file is in, which is below that.
/// An old record says nothing. Then it is where that CLI keeps them when nothing says otherwise, the first of these that has it.
pub fn stores_of(
    home: &Path,
    cli: HarnessKind,
    recorded: Option<&str>,
    account: Option<&str>,
) -> Vec<PathBuf> {
    let above = |path: &Path, levels: usize| path.ancestors().nth(levels).map(Path::to_owned);
    // Of the conversations that Python's Pi had for itself, some are in this directory and some in one of it for each project.
    let own_of_pi = Path::new("meridian-pi").join("sessions");
    if let Some(recorded) = recorded.map(Path::new) {
        let store = match cli {
            HarnessKind::Claude | HarnessKind::Agy => above(recorded, 2),
            HarnessKind::Codex => above(recorded, 1),
            HarnessKind::Pi if !recorded.ends_with(&own_of_pi) => above(recorded, 1),
            _ => None,
        };
        return vec![store.unwrap_or_else(|| recorded.to_owned())];
    }
    if let (HarnessKind::Claude, Some(account)) = (cli, account) {
        return vec![account.into()];
    }
    let person = std::env::home_dir().unwrap_or_default();
    let env = [(
        HOME_VARIABLE.to_owned(),
        person.to_string_lossy().into_owned(),
    )];
    let surroundings = Surroundings {
        env: &env,
        directory: &person,
    };
    let mut stores = Vec::new();
    if cli == HarnessKind::Pi {
        stores.push(home.join(own_of_pi));
    }
    stores.extend(native_store(cli, surroundings));
    stores
}
