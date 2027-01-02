//! What a process is started with beyond what its caller says: an agent's profile and skills, which Mars works out, and
//! the settings that say what may be started at all.
//!
//! **Mars is asked only for a thread with an agent or skills**, in the environment that the CLI gets (`environment.rs`) and never the daemon's
//! (`daemon/launch.rs`). It may take seconds: afterwards the caller is identified, and a repeated request looked for,
//! again. What it answers is kept in `inputs/` and stays the same until the model or effort changes or `config reload --force`
//! has asked for a new one, so that the prompt cache survives. The harness and the conversation never change with it.
//!
//! **A profile narrows what the caller gives**: `policy.rs` works out what of it holds, and says what doesn't.

use super::Daemon;
use super::briefing;
use super::policy::{Rules, chosen};
use super::requests::{Asked, invalid};
use super::settings::{Project, cache_ttl_ms};
use super::state::{CallerRecord, Recipe, State};
use super::thread::Thread;
use crate::config::load::place_in_project;
use crate::config::schema::MeridianConfig;
use crate::limits::{Caller, Claim, Limits, as_it_was, is_meridians, refused};
use crate::mars::{
    self, ForMeridian, Inherited, LaunchBundle, LaunchBundleArgs, MarsError, for_meridian,
    harnesses_that, models_equivalent, run_launch_bundle,
};
use crate::places::Places;
use crate::transport::{error, hash};
use crate::wire::{ChatStartRequest, Continued, Forked, NewSpawn, now_ms};
use meridian_engine::adapter::{
    Approval, HarnessKind, NewInstructions, OwnInFork, capabilities, forks_cold, refuses_message,
    tui_takes_instructions,
};
use meridian_engine::{LaunchMode, plain_path};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tokio::task::spawn_blocking;

const LONGEST_NAME: usize = 200;

/// An agent by its profile, or one that is nothing but some skills, as Mars resolved it for one launch.
pub struct Profile {
    agent: Option<String>,
    skills: Vec<String>,
    pub harness: HarnessKind,
    model_override: Option<String>,
    effort_override: Option<String>,
    harness_chosen: bool,
    /// What of the thread that this one starts `--from` it goes by.
    inherited: Vec<String>,
    says: ForMeridian,
    bundle: LaunchBundle,
}

/// The large texts that a recipe names by their hash. They go to `inputs/` once a launch by it is let through.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Texts {
    new: BTreeMap<String, String>,
    /// Where those of its conversation's earlier launches are, if it has any.
    kept: Option<PathBuf>,
}

impl Texts {
    /// For a launch that goes on with this thread's conversation, or with a copy.
    pub fn of(thread: &Thread) -> Self {
        Self {
            new: BTreeMap::new(),
            kept: Some(thread.inputs().to_owned()),
        }
    }

    pub fn add(&mut self, text: String) -> String {
        let name = hash(&text);
        self.new.entry(name.clone()).or_insert(text);
        name
    }

    /// Of this launch or an earlier one.
    pub fn read(&self, name: &str) -> io::Result<String> {
        if let Some(text) = self.named(name) {
            return Ok(text.clone());
        }
        let kept = self.kept.as_ref().ok_or(io::ErrorKind::NotFound)?;
        fs::read_to_string(kept.join(name))
    }

    /// The rules of a profile by this name. **Without those that it is to be held to nothing starts.**
    pub fn rules(&self, name: &str) -> io::Result<Rules> {
        let rules = self.read(name);
        let rules = rules.and_then(|it| Ok(serde_json::from_str(&it)?));
        rules.map_err(|why| {
            let problem = format!(
                "what the agent's profile allows can't be read, so it isn't started: {why}. `config reload --force` has the profile \
                 read again"
            );
            error(io::ErrorKind::InvalidData, problem)
        })
    }

    /// Of one that isn't kept yet.
    pub fn named(&self, name: &str) -> Option<&String> {
        self.new.get(name)
    }

    pub fn keep(&self, thread: &Thread) -> io::Result<()> {
        self.new
            .iter()
            .try_for_each(|(name, text)| thread.keep_input(name, text))
    }
}

/// What a text calls it.
fn name_of(agent: Option<&String>) -> &str {
    agent.map_or("the agent", String::as_str)
}

impl Profile {
    pub fn inherited(&self) -> Vec<String> {
        self.inherited.clone()
    }

    pub fn has_standing_context(&self) -> bool {
        self.says.has_standing_context
    }

    /// Those that it may start, as far as somebody has named any.
    pub fn subagents(&self) -> &[String] {
        &self.bundle.subagents
    }

    /// Where the directories of the skills are that are in its instructions.
    pub fn skill_directories(&self) -> Vec<&Path> {
        let loaded = self.bundle.skills.loaded.iter();
        let mut directories: Vec<_> = loaded
            .filter_map(|it| it.source_path.parent()?.parent())
            .collect();
        directories.sort();
        directories.dedup();
        directories
    }

    /// Into the recipe, and with it whether the agent may start spawns.
    fn apply(&self, recipe: &mut Recipe, texts: &mut Texts, project: &Project) -> io::Result<()> {
        recipe.limits.may_spawn = self.says.may_spawn;
        let bundle = &self.bundle;
        let name = |text: &String| Some(text.clone()).filter(|it| !it.is_empty());
        let rules = serde_json::to_string(&self.rules()).expect("Mars wrote it as JSON");
        recipe.policy_hash = Some(texts.add(rules));
        // What is appended and the skills' texts are in there, though the bundle has them by themselves too.
        let told = without_report(&bundle.prompt_surface.system_instruction);
        recipe.agent = self.agent.clone();
        give_instructions(recipe, texts, name(&told.to_owned()), project, Some(self))?;
        recipe.skills = self.skills.clone();
        recipe.model = name(&bundle.routing.model);
        recipe.harness_model = name(&bundle.routing.harness_model);
        recipe.model_override = self.model_override.clone();
        recipe.harness_chosen = self.harness_chosen;
        recipe.effort_override = self.effort_override.clone();
        Ok(())
    }

    fn rules(&self) -> Rules {
        Rules {
            execution: self.bundle.execution_policy.clone(),
            tools: self.bundle.tools.clone(),
        }
    }

    pub fn approval(&self) -> io::Result<Option<Approval>> {
        self.rules().approval()
    }

    /// What Mars had to say.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = self.bundle.warnings.clone();
        let notices = self.bundle.diagnostics.iter();
        warnings.extend(notices.map(|it| it.message.clone()));
        let missing = &self.bundle.skills.missing;
        if !missing.is_empty() {
            warnings.push(format!(
                "{} starts without these skills, which aren't installed: {}",
                name_of(self.agent.as_ref()),
                missing.join(", ")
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

/// Asked before anything is journaled: a message the CLI refuses fails the assignment it joins.
pub fn must_be_takeable(harness: HarnessKind, message: &str) -> io::Result<()> {
    refuses_message(harness, message).map_or(Ok(()), |why| Err(invalid(why)))
}

fn denies_headless(config: &MeridianConfig, harness: &str) -> bool {
    let mut denied = config.spawn.deny_headless.iter();
    denied.any(|it| it.eq_ignore_ascii_case(harness))
}

/// Mars ends every agent's text with how to report, which is false in a chat. A spawn is told that in its first message.
fn without_report(told: &str) -> &str {
    const REPORT: &str =
        "# Report\n\n**IMPORTANT - Your final assistant message must be the run report.**";
    let told = told.trim();
    match told.rsplit_once(REPORT) {
        Some((before, rest)) if !rest.contains("\n#") => before.trim_end(),
        _ => told,
    }
}

/// What the agent is told ahead of everything: its profile's instructions, those that were given by hand, and then Meridian's. It stays
/// in `inputs/`, so that a process that goes on and a fork get the same bytes.
fn give_instructions(
    recipe: &mut Recipe,
    texts: &mut Texts,
    of_profile: Option<String>,
    project: &Project,
    profile: Option<&Profile>,
) -> io::Result<()> {
    let is_tui = recipe.mode == LaunchMode::NativeTui;
    let takes_them = !is_tui || tui_takes_instructions(recipe.harness);
    let ours = takes_them.then(|| briefing::instructions(recipe, project, profile));
    let by_hand = recipe.by_hand_hash.as_ref();
    let by_hand = by_hand.map(|it| texts.read(it)).transpose()?;
    let all: Vec<_> = of_profile.into_iter().chain(by_hand).chain(ours).collect();
    let all = Some(all.join("\n\n")).filter(|it| !it.is_empty());
    recipe.system_prompt_hash = all.map(|it| texts.add(it));
    Ok(())
}

/// How an ended thread is started again.
#[derive(Clone, Copy)]
pub enum ResumeAs {
    Chat,
    /// `note` is true when a non-parent agent wakes it without asking for work.
    Spawn {
        note: bool,
    },
}

/// What a launch overrides on a recipe, whether that is new, goes on, or is a copy's.
#[derive(Debug, Clone, Copy, Default)]
pub struct Overrides<'a> {
    pub program: Option<&'a Path>,
    pub args: &'a [String],
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub approval: Option<Approval>,
    /// In the place of the recipe's, or none where it is empty. A new thread's is in its profile by then.
    pub agent: Option<&'a str>,
    /// Beside those of the recipe.
    pub skills: &'a [String],
    pub system_prompt: Option<&'a str>,
}

impl<'a> From<&'a ChatStartRequest> for Overrides<'a> {
    fn from(request: &'a ChatStartRequest) -> Self {
        Self {
            program: request.program.as_deref(),
            args: &request.args,
            model: request.model.as_deref(),
            effort: request.effort.as_deref(),
            approval: request.approval,
            ..Self::default()
        }
    }
}

impl<'a> From<&'a Continued> for Overrides<'a> {
    fn from(continued: &'a Continued) -> Self {
        Self {
            program: continued.program.as_deref(),
            args: &continued.args,
            model: continued.model.as_deref(),
            effort: continued.effort.as_deref(),
            approval: continued.approval,
            ..Self::default()
        }
    }
}

impl<'a> From<&'a Forked> for Overrides<'a> {
    fn from(forked: &'a Forked) -> Self {
        Self {
            program: forked.program.as_deref(),
            args: &forked.args,
            model: forked.model.as_deref(),
            effort: forked.effort.as_deref(),
            approval: forked.approval,
            agent: forked.agent.as_deref(),
            skills: &forked.skills,
            system_prompt: forked.system_prompt.as_deref(),
        }
    }
}

impl<'a> From<&'a NewSpawn> for Overrides<'a> {
    fn from(new: &'a NewSpawn) -> Self {
        Self {
            program: new.program.as_deref(),
            args: &new.args,
            model: new.model.as_deref(),
            effort: new.effort.as_deref(),
            approval: new.approval,
            system_prompt: new.system_prompt.as_deref(),
            ..Self::default()
        }
    }
}

impl Overrides<'_> {
    /// Put these overrides, and any resolved profile, over a recipe. A model by another of its names changes nothing.
    pub fn apply(
        &self,
        recipe: &mut Recipe,
        profile: Option<&Profile>,
        texts: &mut Texts,
        project: &Project,
    ) -> io::Result<()> {
        if let Some(program) = self.program {
            recipe.program = Some(program.to_owned());
        }
        if !self.args.is_empty() {
            recipe.args = self.args.to_vec();
        }
        if let Some(effort) = self.effort {
            recipe.effort_override = Some(effort.to_owned());
        }
        if let Some(text) = self.system_prompt {
            recipe.by_hand_hash = Some(texts.add(text.to_owned()));
        }
        if let Some(profile) = profile {
            profile.apply(recipe, texts, project)?;
        } else {
            if let Some(model) = self.model {
                if !is_model_of(recipe, model) {
                    recipe.model = Some(model.to_owned());
                    recipe.harness_model = None;
                }
                recipe.model_override = Some(model.to_owned());
            }
            if self.agent.is_some_and(str::is_empty) && recipe.agent.take().is_some() {
                (recipe.policy_hash, recipe.system_prompt_hash) = (None, None);
                recipe.limits.may_spawn = true;
            }
            if recipe.system_prompt_hash.is_none() || self.system_prompt.is_some() {
                give_instructions(recipe, texts, None, project, None)?;
            }
        }
        recipe.approval_override = self.approval.or(recipe.approval_override);
        Ok(())
    }

    /// Of this recipe's, and whether that is another one.
    fn agent_of(&self, recipe: &Recipe) -> (Option<String>, bool) {
        let named = self
            .agent
            .map(|it| Some(it.to_owned()).filter(|it| !it.is_empty()));
        let agent = named.unwrap_or_else(|| recipe.agent.clone());
        let is_other = agent != recipe.agent;
        (agent, is_other)
    }

    /// What of its own a copy of this recipe's conversation goes by.
    pub fn own_in_copy(&self, recipe: &Recipe) -> OwnInFork {
        let (_, is_other_agent) = self.agent_of(recipe);
        OwnInFork {
            model: self.model.is_some() || is_other_agent,
            effort: self.effort.is_some() || is_other_agent,
        }
    }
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

/// Where Mars is asked about an agent whose start belongs to no project, by the directory it works in. For a linked worktree that is the
/// main checkout, as for a project's own agents.
fn mars_directory(directory: &Path) -> PathBuf {
    let real = directory.canonicalize();
    let directory = real.unwrap_or_else(|_| directory.to_owned());
    match place_in_project(&directory) {
        Some((root, below)) if root.join(&below) != directory => root,
        _ => directory,
    }
}

impl Daemon {
    /// Ask Mars, in the environment that the CLI gets, for an agent or skills of this project's. Its answer may take seconds, so
    /// whoever calls this has to look again at who asks and at what it acts on.
    pub async fn profile(
        &self,
        project: &Project,
        directory: &Path,
        mut args: LaunchBundleArgs,
        (mode, harness_chosen): (LaunchMode, bool),
        env: &[(String, String)],
    ) -> io::Result<Profile> {
        // For nothing else is Mars asked, and it takes too long for an answer that is known already.
        self.takes_new_work()?;
        let config = &project.config.effective_config;
        let named = args.agent.iter().map(|it| ("an agent", it));
        let mut named = named.chain(args.skills.iter().map(|it| ("a skill", it)));
        named.try_for_each(|(what, it)| check_name(what, it))?;
        let is_here = |name: &str| HarnessKind::named(name).is_some();
        let is_denied = |name: &str| mode == LaunchMode::Contained && denies_headless(config, name);
        args.config_effort = (mode == LaunchMode::NativeTui)
            .then_some(&config.primary)
            .and_then(|it| it.effort)
            .map(|it| it.as_str().to_owned());
        args.excluded_harnesses = harnesses_that(|name| !is_here(name) || is_denied(name));
        // Mars too belongs to the caller, and must not take this for a session of Python Meridian's.
        let mut env = as_it_was(env.to_vec());
        env.retain(|(name, _)| !is_meridians(name));
        env.push(("MERIDIAN_MANAGED".to_owned(), "1".to_owned()));
        let root = project.root.clone();
        let root = root.unwrap_or_else(|| mars_directory(directory));
        let mars = mars::beside(&self.image.path);
        let ask = move || {
            let bundle = run_launch_bundle(&mars, &root, &args, &env)?;
            let says = for_meridian(&bundle, mode);
            Ok((bundle, says, args))
        };
        let (bundle, says, args) = spawn_blocking(ask).await?.map_err(mars_failed)?;
        let name = name_of(args.agent.as_ref());
        let routed = HarnessKind::named(&bundle.routing.harness);
        let routed = routed.ok_or_else(|| {
            let names = harnesses_that(is_here).join(", ");
            let wrong = &bundle.routing.harness;
            invalid(format!(
                "the harness of {name} is one of {names}, not {wrong}"
            ))
        })?;
        if let Some(wanted) = args
            .harness
            .as_deref()
            .and_then(HarnessKind::named)
            .filter(|it| *it != routed)
        {
            return Err(invalid(format!(
                "Mars picked {} for {name}, not {}",
                routed.name(),
                wanted.name()
            )));
        }
        let is_inherited = |what: &str| {
            let source = bundle.provenance.get(what);
            source.is_some_and(|it| it == "inherited")
        };
        let from_harness = args
            .inherited
            .harness
            .filter(|_| is_inherited("harness_source"));
        let from_model = args
            .inherited
            .model
            .filter(|_| is_inherited("model_source"));
        let named = |what: &str, it: &Option<String>| it.as_ref().map(|it| format!("{what} {it}"));
        let from_effort = args
            .inherited
            .effort
            .filter(|_| is_inherited("effort_source"));
        let used = [
            named("harness", &from_harness),
            named("model", &from_model),
            named("effort", &from_effort),
        ];
        Ok(Profile {
            agent: args.agent,
            skills: args.skills,
            harness: routed,
            harness_chosen: harness_chosen || from_harness.is_some(),
            inherited: used.into_iter().flatten().collect(),
            model_override: args.model.or(from_model),
            effort_override: args.effort.or(from_effort),
            says,
            bundle,
        })
    }

    /// What an ended thread's next process starts by: its last recipe, held to the caller's limits, with `overrides` and any
    /// renewed `profile` over it.
    pub fn resume_recipe(
        &self,
        caller: &Caller,
        thread: &Thread,
        how: ResumeAs,
        overrides: Overrides<'_>,
        project: &Project,
        profile: Option<&Profile>,
    ) -> io::Result<(Recipe, Texts)> {
        self.must_be_free(&thread.handle)?;
        let state = &thread.state;
        let mut recipe = state.recipe_to_go_on()?.clone();
        let config = &project.config.effective_config;
        let (mode, note) = match how {
            ResumeAs::Chat => (LaunchMode::NativeTui, false),
            ResumeAs::Spawn { note } => {
                check_headless(config, recipe.harness)?;
                project.check_spawn_directory(&recipe.places.task_dir)?;
                (LaunchMode::Contained, note)
            }
        };
        recipe.mode = mode;
        let most = caller.waking(
            state.at_birth(),
            &recipe.places,
            note,
            overrides.approval.is_some(),
            config.spawn.max_depth,
        )?;
        recipe.limits = Limits {
            may_spawn: recipe.limits.may_spawn,
            ..most
        };
        let mut texts = Texts::of(thread);
        overrides.apply(&mut recipe, profile, &mut texts, project)?;
        Ok((recipe, texts))
    }

    /// The profile that the next process of a conversation with this recipe needs anew, also a copy's: where it `is_due`, after `config
    /// reload --force`, or for other `overrides`. `mode` is that of the next process. Everything else stays, above all the harness.
    pub async fn profile_again(
        &self,
        (recipe, is_due): &(Recipe, bool),
        project: &Project,
        mode: LaunchMode,
        overrides: Overrides<'_>,
        env: &[(String, String)],
    ) -> io::Result<Option<Profile>> {
        let (agent, is_other_agent) = overrides.agent_of(recipe);
        let mut skills = recipe.skills.clone();
        let more = overrides
            .skills
            .iter()
            .filter(|it| !recipe.skills.contains(it));
        skills.extend(more.cloned());
        let is_due = *is_due
            || is_other_agent
            || skills.len() > recipe.skills.len()
            || overrides.system_prompt.is_some();
        let model = overrides.model.filter(|it| !is_model_of(recipe, it));
        let effort = overrides.effort.filter(|it| !is_effort_of(recipe, it));
        let has_one = agent.is_some() || !skills.is_empty();
        if !has_one || !(is_due || model.is_some() || effort.is_some()) {
            return Ok(None);
        }
        let chosen_model = recipe.model_override.clone();
        let chosen_effort = recipe.effort_override.clone();
        let mut args = LaunchBundleArgs {
            agent,
            skills,
            harness: Some(recipe.harness.name().to_owned()),
            ..LaunchBundleArgs::default()
        };
        match is_other_agent {
            // What it names itself goes before what the conversation ran on.
            true => {
                args.inherited = Inherited {
                    harness: None,
                    model: chosen_model.or(recipe.model.clone()),
                    effort: chosen_effort.or(recipe.effort.clone()),
                    outranks_profile: false,
                };
                (args.model, args.effort) = (
                    overrides.model.map(str::to_owned),
                    overrides.effort.map(str::to_owned),
                );
            }
            false => {
                args.model = model.map(str::to_owned).or(chosen_model);
                args.effort = effort.map(str::to_owned).or(chosen_effort);
            }
        }
        let profile = self.profile(
            project,
            &recipe.places.cwd,
            args,
            (mode, recipe.harness_chosen),
            env,
        );
        let profile = profile.await?;
        let routing = &profile.bundle.routing;
        let says = profile.bundle.execution_policy.effort.as_deref();
        // Another name for the model and effort it has is no reason to give up its cache. Some models have the effort in the CLI's name for
        // them. What nobody asked to change is no reason either: a chat's effort may be from settings that a spawn doesn't go by.
        let is_same = !is_due
            && is_model_of(recipe, &routing.model)
            && recipe.harness_model.as_deref().unwrap_or_default() == routing.harness_model
            && (effort.is_none() || recipe.effort.as_deref() == says.and_then(chosen));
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

    /// The directory's name of a new thread's Work: that of the one asked for, else of its caller's. A Work is asked for by it too, so far.
    pub fn work_of(&self, asked: &Asked, wanted: Option<String>) -> io::Result<Option<String>> {
        if wanted.is_some() {
            return Ok(wanted);
        }
        let caller = self.calling_thread(asked)?;
        Ok(caller.and_then(|it| it.borrow().state.work_dir_name.clone()))
    }
}

/// What it costs to go on by this recipe with the conversation that has this `state`, or with a copy of it, where the prompt cache of what
/// came before is of no use for that. A conversation that is cold already costs the same with each recipe.
pub fn price(state: &State, recipe: &Recipe, project: &Project) -> Option<String> {
    let last = state.process.recipe()?;
    let harness = recipe.harness;
    let name = harness.name();
    let ttl_ms = cache_ttl_ms(Some(&project.config.effective_config), name);
    if !recipe.goes_on() || state.cold_at(ttl_ms) <= now_ms() {
        return None;
    }
    let is_told_anew = last.system_prompt_hash != recipe.system_prompt_hash
        && capabilities(harness).new_instructions != NewInstructions::Added;
    let why = if last.model_there() != recipe.model_there() {
        "another model has no prompt cache of this conversation".to_owned()
    } else if is_told_anew {
        "this conversation's instructions have changed".to_owned()
    } else if recipe.fork.is_some() && forks_cold(harness, recipe.model_there()) {
        format!("a fork in {name} starts without its parent's prompt cache")
    } else {
        return None;
    };
    Some(format!(
        "{why}, so the first turn reads all of it at full price"
    ))
}

/// Whether going on with this model changes nothing, by any of the names that the thread's own has.
fn is_model_of(recipe: &Recipe, model: &str) -> bool {
    let own = [&recipe.model, &recipe.harness_model, &recipe.model_override];
    let mut own = own.into_iter().flatten();
    own.any(|it| models_equivalent(it, model))
}

/// Whether going on with this effort surely changes nothing. One that was asked for may be in the model's name, which only Mars can tell.
fn is_effort_of(recipe: &Recipe, effort: &str) -> bool {
    let asked = recipe.effort_override.as_deref().and_then(chosen);
    match chosen(effort) {
        Some(effort) => recipe.effort.as_deref() == Some(effort),
        None => recipe.effort.is_none() && asked.is_none(),
    }
}
