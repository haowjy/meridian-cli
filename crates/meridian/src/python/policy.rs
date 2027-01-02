//! How a session was started, as far as it was recorded: of Python's `LaunchPolicySnapshot` what a session can be started from again.
//! Its environment isn't here, which can hold secrets.

use meridian_engine::adapter::Approval;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Where a record has it.
#[derive(Debug, Clone)]
pub enum PolicyRef {
    /// In `policies/`, by this name.
    Kept(String),
    Inline(Rc<Policy>),
}

impl PolicyRef {
    pub fn of(hash: Option<String>, inline: Option<Box<Policy>>) -> Option<Self> {
        let inline = inline.map(|it| Self::Inline(it.into()));
        hash.map(Self::Kept).or(inline)
    }
}

/// Many sessions have the same.
pub struct Policies {
    home: PathBuf,
    read: HashMap<(String, String), Option<Rc<Policy>>>,
}

impl Policies {
    pub fn new(home: &Path) -> Self {
        Self {
            home: home.to_owned(),
            read: HashMap::new(),
        }
    }

    pub fn directory_of(&self, project: &str) -> PathBuf {
        self.home.join("projects").join(project)
    }

    /// `None` where the record names one that can't be read.
    pub fn read(
        &mut self,
        project: &str,
        recorded: &PolicyRef,
        problems: &mut Vec<String>,
    ) -> Option<Rc<Policy>> {
        let name = match recorded {
            PolicyRef::Inline(policy) => return Some(policy.clone()),
            PolicyRef::Kept(name) => name,
        };
        let key = (project.to_owned(), name.clone());
        let policies = self.directory_of(project).join("policies");
        let read = self.read.entry(key).or_insert_with(|| {
            let path = policies.join(format!("{name}.json"));
            let read = || io::Result::Ok(Rc::new(serde_json::from_slice(&fs::read(&path)?)?));
            let problem = |why| problems.push(format!("{}: {why}", path.display()));
            read().map_err(problem).ok()
        });
        read.clone()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Policy {
    #[serde(deserialize_with = "or_default")]
    agent: Option<String>,
    #[serde(deserialize_with = "or_default")]
    agent_profile: AgentProfile,
    /// With all that they and the agent bring along.
    #[serde(deserialize_with = "or_default")]
    skills: Vec<String>,
    /// Absent where an older build recorded only what they came to.
    #[serde(deserialize_with = "or_default")]
    requested_skills: Option<Vec<String>>,
    #[serde(deserialize_with = "or_default")]
    subagents: Vec<String>,
    #[serde(deserialize_with = "or_default")]
    pub extra_args: Vec<String>,
    #[serde(deserialize_with = "or_default")]
    execution_policy: ExecutionPolicy,
    #[serde(deserialize_with = "or_default")]
    model: String,
    #[serde(deserialize_with = "or_default")]
    model_selection_requested_token: Option<String>,
    #[serde(deserialize_with = "or_default")]
    model_selection_canonical_id: Option<String>,
    #[serde(deserialize_with = "or_default")]
    pub model_selection_harness_model_id: Option<String>,
    /// By what each was chosen: `model_source` is `cli`, `overlay`, `unset` or another.
    #[serde(deserialize_with = "or_default")]
    field_provenance: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct ExecutionPolicy {
    #[serde(deserialize_with = "or_default")]
    effort: Option<String>,
    #[serde(deserialize_with = "or_default")]
    approval: Option<String>,
    #[serde(deserialize_with = "or_default")]
    sandbox: Option<String>,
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
    #[serde(deserialize_with = "or_default")]
    subagents: Vec<String>,
    #[serde(deserialize_with = "or_default")]
    meridian_capabilities: Capabilities,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct Capabilities {
    #[serde(deserialize_with = "or_default")]
    spawn: Option<bool>,
}

impl Policy {
    /// For one of which no policy was recorded.
    pub fn of_record(agent: Option<&String>, model: Option<&String>) -> Self {
        Self {
            agent: agent.cloned(),
            model: model.cloned().unwrap_or_default(),
            ..Self::default()
        }
    }

    /// By the name that Mars finds it by, which is its file's. An older build recorded the one that the profile gives itself.
    pub fn agent(&self) -> Option<&str> {
        let recorded = self.agent.as_deref().filter(|it| !it.is_empty())?;
        let profile = &self.agent_profile;
        let file = profile.path.as_deref().and_then(Path::file_stem);
        let file = file.and_then(|it| it.to_str());
        match profile.name.as_deref() == Some(recorded) {
            true => file.or(Some(recorded)),
            false => Some(recorded),
        }
    }

    /// Those that were asked for. Where only what they came to is known, an agent brings its own along again.
    pub fn skills(&self) -> Vec<String> {
        let all = || match self.agent() {
            Some(_) => Vec::new(),
            None => self.skills.clone(),
        };
        self.requested_skills.clone().unwrap_or_else(all)
    }

    /// Whether it might start spawns, by Python's `resolve_spawn_access`. Where its agent's profile wasn't recorded, nothing says that it
    /// mightn't.
    pub fn might_spawn(&self, is_chat: bool) -> bool {
        let profile = &self.agent_profile;
        let is_recorded = profile.path.as_ref().is_some_and(|it| it.is_absolute());
        if self.agent().is_some() && !is_recorded {
            return true;
        }
        let is_primary = profile
            .mode
            .as_deref()
            .map_or(is_chat, |it| it == "primary");
        let names_some = !self.subagents.is_empty() || !profile.subagents.is_empty();
        let said = profile.meridian_capabilities.spawn;
        said.unwrap_or(is_primary || names_some)
    }

    /// Whether a person, or the agent that started it, asked for this.
    pub fn is_chosen(&self, what: &str) -> bool {
        let by = self.field_provenance.get(&format!("{what}_source"));
        by.is_some_and(|it| matches!(it.as_str(), "cli" | "env" | "inherited"))
    }

    pub fn model(&self) -> Option<&str> {
        let model = self.model_selection_canonical_id.as_deref();
        model.or(Some(&self.model)).filter(|it| !it.is_empty())
    }

    pub fn chosen_model(&self) -> Option<&str> {
        let asked = self.model_selection_requested_token.as_deref();
        let asked = asked.filter(|it| !it.is_empty()).or(self.model());
        asked.filter(|_| self.is_chosen("model"))
    }

    pub fn effort(&self) -> Option<&str> {
        self.execution_policy.effort.as_deref()
    }

    /// One that this build doesn't know may be stricter than any.
    pub fn approval(&self) -> Approval {
        let named = self.execution_policy.approval.as_deref();
        named.map_or(Approval::Open, |it| {
            Approval::named(it).unwrap_or(Approval::Confirm)
        })
    }

    /// One that held it to something.
    pub fn sandbox(&self) -> Option<&str> {
        let named = self.execution_policy.sandbox.as_deref();
        named.filter(|it| !matches!(*it, "" | "default" | "danger-full-access" | "full-access"))
    }
}

/// One of another type than this build knows counts as none, and the rest is still read.
pub fn or_default<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    from: D,
) -> Result<T, D::Error> {
    let value = Value::deserialize(from)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy(text: Value) -> Policy {
        serde_json::from_value(text).unwrap()
    }

    #[test]
    fn only_what_was_chosen_by_hand_outlasts_the_profile() {
        let by = |source: &str| {
            policy(json!({
                "model": "claude-opus-5-5", "model_selection_requested_token": "opus",
                "field_provenance": { "model_source": source },
            }))
        };
        for (source, chosen) in [
            ("cli", Some("opus")),
            ("inherited", Some("opus")),
            ("profile", None),
            ("overlay", None),
            ("unset", None),
        ] {
            assert_eq!(by(source).chosen_model(), chosen, "{source}");
            assert_eq!(by(source).model(), Some("claude-opus-5-5"));
        }
    }

    #[test]
    fn a_permission_is_never_read_as_more_than_it_was() {
        for (named, approval) in [
            (json!("yolo"), Approval::Open),
            (json!("auto"), Approval::Auto),
            (json!("confirm"), Approval::Confirm),
            (json!("of-a-later-build"), Approval::Confirm),
            (Value::Null, Approval::Open),
        ] {
            let it = policy(json!({ "execution_policy": { "approval": named } }));
            assert_eq!(it.approval(), approval, "{named}");
        }
        let path = &std::env::temp_dir().join("a.md");
        let agent = |profile: Value| policy(json!({ "agent": "a", "agent_profile": profile }));
        for (profile, is_chat, might) in [
            (json!({ "path": path }), false, false),
            (json!({ "path": path }), true, true),
            (json!({ "path": path, "mode": "subagent" }), true, false),
            (json!({ "path": path, "mode": "primary" }), false, true),
            (json!({ "path": path, "subagents": ["b"] }), false, true),
            (
                json!({ "path": path, "subagents": ["b"], "meridian_capabilities": { "spawn": false } }),
                false,
                false,
            ),
            (Value::Null, false, true),
        ] {
            assert_eq!(
                agent(profile.clone()).might_spawn(is_chat),
                might,
                "{profile}"
            );
        }
    }
}
