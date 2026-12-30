//! What a process is started with beyond what its caller says: an agent's profile and skills, which Mars works out, and
//! the settings that say what may be started at all.
//!
//! **Mars is asked only for a thread with an agent or skills**, in the environment that the CLI gets (`environment.rs`) and never the daemon's
//! (`daemon/launch.rs`). It may take seconds: afterwards the caller is identified, and a repeated request looked for,
//! again. What it answers is kept in `inputs/` and stays the same until the model changes or `config reload --force`
//! has asked for a new one, so that the prompt cache survives. The harness and the conversation never change with it.
//!
//! **A profile narrows what the caller gives, and a sandbox that can't be enforced is refused.** What else of its
//! profile isn't applied yet is said in `Accepted::warnings`: take a name off that list once it is.

use super::confirmed::mars_directory;
use super::from::Chosen;
use super::requests::{Asked, invalid};
use super::settings::Project;
use super::state::{CallerRecord, Recipe};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::config::schema::MeridianConfig;
use crate::limits::{Cap, Claim, Sandbox, as_it_was, is_meridians, refused};
use crate::mars::{
    Inherited, LaunchBundle, LaunchBundleArgs, MarsError, gives_spawns, harnesses_that,
    models_equivalent, run_launch_bundle,
};
use crate::places::Places;
use crate::transport::{error, hash};
use mars_schema::network::{self, NetworkHost};
use meridian_engine::adapter::{HarnessKind, NetworkPolicy, tui_takes_instructions};
use meridian_engine::{LaunchMode, plain_path};
use serde_json::json;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::task::spawn_blocking;

const LONGEST_NAME: usize = 200;
/// Of asking Mars, when its files change meanwhile.
const TRIES: usize = 3;

/// An agent by its profile, or one that is nothing but some skills, as Mars resolved it for one launch.
pub struct Profile {
    agent: Option<String>,
    skills: Vec<String>,
    pub harness: HarnessKind,
    model_override: Option<String>,
    harness_chosen: bool,
    /// What of the thread that this one starts `--from` it goes by.
    inherited: Vec<String>,
    cap: Cap,
    bundle: LaunchBundle,
}

/// The large texts that a recipe names by their hash. They go to `inputs/` once a launch by it is let through.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Texts(Vec<String>);

impl Texts {
    fn add(&mut self, text: String) -> String {
        let name = hash(&text);
        self.0.push(text);
        name
    }

    pub fn keep(&self, thread: &Thread) -> io::Result<()> {
        self.0.iter().try_for_each(|it| thread.keep_input(it))
    }
}

/// What to ask Mars for.
pub struct Wanted {
    pub chosen: Chosen,
    pub skills: Vec<String>,
    /// And not only what it has already, or starts in by default.
    pub harness_chosen: bool,
    pub mode: LaunchMode,
    pub inherited: Inherited,
}

/// What a text calls it.
fn name_of(agent: Option<&String>) -> &str {
    agent.map_or("the agent", String::as_str)
}

/// Of a profile's sandbox. Without a word of it there is none.
fn network_of(bundle: &LaunchBundle, sandbox: Sandbox) -> NetworkPolicy {
    let network = &bundle.execution_policy.network;
    // The two that Mars writes as `**.x`.
    let hosts = |all: &[NetworkHost]| {
        let all = all.iter().map(NetworkHost::as_str);
        let each = all.flat_map(|it| match it.strip_prefix("**.") {
            Some(domain) => vec![domain.to_owned(), format!("*.{domain}")],
            None => vec![it.to_owned()],
        });
        each.collect()
    };
    match network.mode {
        Some(network::NetworkPolicy::Allow) => NetworkPolicy::Open,
        Some(network::NetworkPolicy::Allowlist) => NetworkPolicy::Filtered {
            allow_hosts: hosts(&network.allow),
            deny_hosts: hosts(&network.deny),
        },
        Some(network::NetworkPolicy::Deny) => NetworkPolicy::Off,
        None => sandbox.network(),
    }
}

impl Profile {
    /// Whether it says something of the network that nothing holds it to, as there is no sandbox.
    fn has_loose_network(&self) -> bool {
        self.bundle.execution_policy.network.mode.is_some() && !self.cap.sandbox.is_limited()
    }

    /// A sandbox opens everything or some hosts, but not all but some.
    fn open_though_denied(&self) -> Option<String> {
        let rules = &self.bundle.execution_policy.network;
        let is_open = rules.mode == Some(network::NetworkPolicy::Allow);
        if !is_open || rules.deny.is_empty() || !self.cap.sandbox.is_limited() {
            return None;
        }
        let hosts: Vec<_> = rules.deny.iter().map(NetworkHost::as_str).collect();
        Some(format!(
            "{} can reach every host, also what its `network-deny` names ({}): beside `network: allow` that isn't held. Set \
             `network: allowlist` and name the hosts that it needs in `network-allow`",
            name_of(self.agent.as_ref()),
            hosts.join(", ")
        ))
    }

    pub fn inherited(&self) -> Vec<String> {
        self.inherited.clone()
    }

    /// Into the recipe, whose cap it brings.
    pub fn apply(&self, recipe: &mut Recipe, texts: &mut Texts) {
        recipe.cap = Some(self.cap.clone());
        let bundle = &self.bundle;
        let policy = json!({ "execution": bundle.execution_policy, "tools": bundle.tools });
        let name = |text: &String| Some(text.clone()).filter(|it| !it.is_empty());
        recipe.policy_hash = Some(texts.add(policy.to_string()));
        // What is appended and the skills' texts are in there, though the bundle has them by themselves too.
        let told = bundle.prompt_surface.system_instruction.trim();
        give_instructions(recipe, texts, name(&told.to_owned()));
        recipe.agent = self.agent.clone();
        recipe.skills = self.skills.clone();
        recipe.model = name(&bundle.routing.model);
        recipe.harness_model = name(&bundle.routing.harness_model);
        recipe.model_override = self.model_override.clone();
        recipe.harness_chosen = self.harness_chosen;
        recipe.effort = bundle.execution_policy.effort.clone();
    }

    /// What Mars had to say, and what of the profile the agent isn't held to.
    pub fn warnings(&self) -> Vec<String> {
        let policy = &self.bundle.execution_policy;
        let is_set = |it: &Option<String>| it.as_ref().is_some_and(|it| it != "default");
        let tools = &self.bundle.tools;
        let has_tool_rules = !tools.rules.is_empty()
            || !tools.allowed.is_empty()
            || !tools.disallowed.is_empty()
            || !tools.mcp.is_empty();
        let ignored = [
            ("effort", is_set(&policy.effort)),
            ("approval mode", is_set(&policy.approval)),
            ("tool rules", has_tool_rules),
            ("network rules", self.has_loose_network()),
            (
                "compaction limit",
                policy.autocompact.is_some() || policy.autocompact_pct.is_some(),
            ),
        ];
        let ignored = ignored.into_iter().filter(|(_, is_ignored)| *is_ignored);
        let ignored: Vec<_> = ignored.map(|(what, _)| what).collect();
        let mut warnings = self.bundle.warnings.clone();
        let notices = self.bundle.diagnostics.iter();
        warnings.extend(notices.map(|it| it.message.clone()));
        warnings.extend(self.open_though_denied());
        let missing = &self.bundle.skills.missing;
        if !missing.is_empty() {
            warnings.push(format!(
                "{} starts without these skills, which aren't installed: {}",
                name_of(self.agent.as_ref()),
                missing.join(", ")
            ));
        }
        if !ignored.is_empty() {
            warnings.push(format!(
                "this build doesn't apply {}'s {} yet",
                name_of(self.agent.as_ref()),
                ignored.join(", ")
            ));
        }
        warnings
    }
}

/// Also a directory's name, or an argument to another program.
fn check_name(what: &str, name: &str) -> io::Result<()> {
    let is_plain = |it: char| !it.is_control() && !matches!(it, '/' | '\\');
    if name.is_empty()
        || name.len() > LONGEST_NAME
        || name.starts_with(['-', '.'])
        || !name.chars().all(is_plain)
    {
        return Err(invalid(format!("{name:?} can't be the name of {what}")));
    }
    Ok(())
}

pub fn check_work(name: &str) -> io::Result<()> {
    check_name("a work item", name)
}

pub fn check_description(text: &str) -> io::Result<()> {
    if text.chars().count() > LONGEST_NAME || text.chars().any(char::is_control) {
        let problem = format!("a description is one line of {LONGEST_NAME} characters at most");
        return Err(invalid(problem));
    }
    Ok(())
}

/// `spawn.deny_headless`: a harness that a person wants to be used in a terminal only.
pub fn check_headless(config: &MeridianConfig, harness: HarnessKind) -> io::Result<()> {
    match denies_headless(config, harness.name()) {
        false => Ok(()),
        true => Err(refused(format!(
            "`spawn.deny_headless` rules out spawns with {}",
            harness.name()
        ))),
    }
}

fn denies_headless(config: &MeridianConfig, harness: &str) -> bool {
    let mut denied = config.spawn.deny_headless.iter();
    denied.any(|it| it.eq_ignore_ascii_case(harness))
}

/// What the agent is told ahead of everything: its own instructions, and where it works. It stays in `inputs/`, so that a
/// process that goes on and a fork get the same bytes.
pub fn give_instructions(recipe: &mut Recipe, texts: &mut Texts, own: Option<String>) {
    let is_tui = recipe.mode == LaunchMode::NativeTui;
    let places = recipe.places.instructions();
    let places = places.filter(|_| !is_tui || tui_takes_instructions(recipe.harness));
    let all: Vec<_> = own.into_iter().chain(places).collect();
    let all = Some(all.join("\n\n")).filter(|it| !it.is_empty());
    recipe.system_prompt_hash = all.map(|it| texts.add(it));
}

/// For a chat's person, before it starts, when its CLI starts elsewhere than it works.
pub fn where_a_chat_works(recipe: &Recipe) -> Option<String> {
    let Places { task_dir, cwd } = &recipe.places;
    if task_dir == cwd {
        return None;
    }
    let (task_dir, cwd) = (plain_path(task_dir), plain_path(cwd));
    let (task_dir, cwd, name) = (task_dir.display(), cwd.display(), recipe.harness.name());
    Some(match tui_takes_instructions(recipe.harness) {
        true => format!(
            "{name} starts in {cwd}, the root of the project, and its agent is told to work in {task_dir}. A path or a \
             command that you type there yourself means {cwd}"
        ),
        false => format!(
            "{name} starts in {cwd}, the root of the project, and not in {task_dir}. Meridian can't tell its agent to work \
             there, so tell it yourself, or run {name} in {task_dir} without Meridian"
        ),
    })
}

fn mars_failed(problem: MarsError) -> io::Error {
    let kind = match &problem {
        MarsError::NotInstalled => io::ErrorKind::NotFound,
        MarsError::Bundle(_) => io::ErrorKind::InvalidData,
        MarsError::CommandFailed { .. } => io::ErrorKind::InvalidInput,
        MarsError::Refused(_) | MarsError::Io(_) => io::ErrorKind::Other,
    };
    let hint = match &problem {
        MarsError::NotInstalled => {
            ". It works out what --agent and --skills mean; without those, name a --harness"
        }
        _ => "",
    };
    error(kind, format!("{problem}{hint}"))
}

impl Daemon {
    /// Ask Mars, in the environment that the CLI gets, for an agent or skills of this project's. Its answer may take seconds, so
    /// whoever calls this has to look again at who asks and at what it acts on.
    pub async fn profile(
        &self,
        project: &Project,
        directory: &Path,
        wanted: Wanted,
        env: &[(String, String)],
    ) -> io::Result<Profile> {
        // For nothing else is Mars asked, and it takes too long for an answer that is known already.
        self.takes_new_work()?;
        let config = &project.config.effective_config;
        let Wanted {
            chosen:
                Chosen {
                    agent,
                    harness,
                    model,
                },
            skills,
            harness_chosen,
            mode,
            inherited,
        } = wanted;
        let named = agent.iter().map(|it| ("an agent", it));
        let mut named = named.chain(skills.iter().map(|it| ("a skill", it)));
        named.try_for_each(|(what, it)| check_name(what, it))?;
        let is_here = |name: &str| HarnessKind::named(name).is_some();
        let is_denied = |name: &str| mode == LaunchMode::Contained && denies_headless(config, name);
        let args = LaunchBundleArgs {
            agent: agent.clone(),
            skills: skills.clone(),
            model: model.clone(),
            harness: harness.map(|it| it.name().to_owned()),
            excluded_harnesses: harnesses_that(|name| !is_here(name) || is_denied(name)),
            inherited: inherited.clone(),
        };
        // Mars too belongs to the caller, and must not take this for a session of Python Meridian's.
        let mut env = as_it_was(env.to_vec());
        env.retain(|(name, _)| !is_meridians(name));
        env.push(("MERIDIAN_MANAGED".to_owned(), "1".to_owned()));
        let root = project.root.clone();
        let root = root.unwrap_or_else(|| mars_directory(directory));
        let (bundle, may_spawn) = self.ask_mars(root, args, mode, env).await?;
        let name = name_of(agent.as_ref());
        let routed = HarnessKind::named(&bundle.routing.harness);
        let routed = routed.ok_or_else(|| {
            invalid(format!(
                "{name} runs in {}, which this build can't start",
                bundle.routing.harness
            ))
        })?;
        if let Some(wanted) = harness.filter(|it| *it != routed) {
            return Err(invalid(format!(
                "Mars picked {} for {name}, not {}",
                routed.name(),
                wanted.name()
            )));
        }
        let sandbox = bundle
            .execution_policy
            .sandbox
            .as_deref()
            .unwrap_or("default");
        let sandbox: Sandbox = serde_json::from_value(json!(sandbox)).map_err(|_| {
            // Whatever it means, the agent couldn't be held to it.
            refused(format!("{name}'s sandbox is {sandbox}, which is unknown"))
        })?;
        let is_inherited = |what: &str| {
            let source = bundle.provenance.get(what);
            source.is_some_and(|it| it == "inherited")
        };
        let from_harness = inherited.harness.filter(|_| is_inherited("harness_source"));
        let from_model = inherited.model.filter(|_| is_inherited("model_source"));
        let named = |what: &str, it: &Option<String>| it.as_ref().map(|it| format!("{what} {it}"));
        let used = [named("harness", &from_harness), named("model", &from_model)];
        Ok(Profile {
            agent,
            skills,
            harness: routed,
            harness_chosen: harness_chosen || from_harness.is_some(),
            inherited: used.into_iter().flatten().collect(),
            model_override: model.or(from_model),
            cap: Cap {
                may_spawn,
                sandbox,
                network: network_of(&bundle, sandbox),
            },
            bundle,
        })
    }

    /// With whether that gives the right to start spawns.
    /// **What it goes by has to be what the owner has confirmed, also at the moment when it reads that** (`confirmed.rs`).
    async fn ask_mars(
        &self,
        root: PathBuf,
        args: LaunchBundleArgs,
        mode: LaunchMode,
        env: Vec<(String, String)>,
    ) -> io::Result<(LaunchBundle, bool)> {
        let mut before = self.confirmed_for_mars(&root)?;
        let ask = Arc::new(move || {
            let answer = run_launch_bundle(Path::new("mars"), &root, &args, &env);
            let answer = answer.map(|it| {
                let may_spawn = gives_spawns(&it, mode);
                (it, may_spawn)
            });
            (answer, root.clone())
        });
        for _ in 0..TRIES {
            let ask = ask.clone();
            let (answer, root) = spawn_blocking(move || ask()).await?;
            let after = self.confirmed_for_mars(&root)?;
            if after == before {
                return answer.map_err(mars_failed);
            }
            before = after;
        }
        Err(refused(
            "the files that say what this agent is held to change while Mars reads them. Wait until whoever writes them is done",
        ))
    }

    /// The profile that an ended thread's next process needs anew: after `config reload --force`, or for
    /// another model. `mode` is that of the next process. Everything else about it stays, above all its harness and conversation.
    pub async fn profile_again(
        &self,
        thread: &Shared,
        project: &Project,
        mode: LaunchMode,
        model: Option<&str>,
        env: &[(String, String)],
    ) -> io::Result<Option<Profile>> {
        let (recipe, is_due) = {
            let thread = thread.borrow();
            let state = &thread.state;
            let Some(recipe) = state.process.recipe().cloned() else {
                return Ok(None);
            };
            let is_due = state.rebuild_recipe_on_next_start;
            (recipe, is_due)
        };
        let model = model.filter(|it| !is_model_of(&recipe, it));
        let has_one = recipe.agent.is_some() || !recipe.skills.is_empty();
        if !has_one || !(is_due || model.is_some()) {
            return Ok(None);
        }
        let wanted = Wanted {
            chosen: Chosen {
                agent: recipe.agent.clone(),
                harness: Some(recipe.harness),
                model: model.map(str::to_owned).or(recipe.model_override.clone()),
            },
            skills: recipe.skills.clone(),
            harness_chosen: recipe.harness_chosen,
            mode,
            inherited: Inherited::default(),
        };
        let profile = self.profile(project, &recipe.places.cwd, wanted, env);
        let profile = profile.await?;
        // Another name for the model it has is no reason to give up its cache.
        let is_same = !is_due && is_model_of(&recipe, &profile.bundle.routing.model);
        Ok((!is_same).then_some(profile))
    }

    /// For a thread's journal. Only a token proves which one asks.
    pub fn caller_record(&self, asked: &Asked) -> CallerRecord {
        if let Some(machine) = &asked.caller.machine {
            let machine = machine.machine_id.clone();
            return CallerRecord::Remote { machine };
        }
        let token = match &asked.origin.claim {
            Claim::Token(token) | Claim::PythonWithin { token, .. } => Some(token),
            _ => None,
        };
        match token.and_then(|it| self.token_process(it).ok()) {
            Some((_, proc_num)) => CallerRecord::Thread {
                handle: asked.caller.key(),
                proc_num,
            },
            None => CallerRecord::Local {
                program: asked.caller.parent_name(),
            },
        }
    }

    /// The work item of a new thread: what is asked for, else its caller's.
    pub fn work_of(&self, asked: &Asked, wanted: Option<String>) -> io::Result<Option<String>> {
        if let Some(work) = &wanted {
            check_work(work)?;
            return Ok(wanted);
        }
        let caller = self.calling_thread(asked)?;
        Ok(caller.and_then(|it| it.borrow().state.work.clone()))
    }
}

/// Whether going on with this model changes nothing, by any of the names that the thread's own has.
pub fn is_model_of(recipe: &Recipe, model: &str) -> bool {
    let own = [&recipe.model, &recipe.harness_model, &recipe.model_override];
    let mut own = own.into_iter().flatten();
    own.any(|it| models_equivalent(it, model))
}
