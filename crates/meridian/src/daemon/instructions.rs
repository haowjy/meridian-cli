//! Which of our instructions a conversation goes by, and how a process that goes on with it gets others.
//!
//! **What a conversation holds is journaled with its thread** (`State::instructions_held`, by the name in `inputs/`), and
//! [`State::may_lack`] alone decides by it whether a process has to give them anew. The adapter knows how its CLI is given
//! them, and says once a conversation has them for good (`HarnessEvent::InstructionsHeld`). Until that is on disk, and
//! where nothing is known, they are given again.
//!
//! **A session whose instructions stay the same is started as ever.** Giving them anew also has some CLIs make their own
//! part of the prompt anew, and that costs the provider's cache with each upgrade.

use super::launch::Profile;
use super::requests::Asked;
use super::settings::{Project, cache_ttl_ms};
use super::state::{Recipe, State};
use super::{Daemon, Shared};
use crate::limits::{Caller, with_configured};
use crate::sandbox::version;
use crate::wire::now_ms;
use meridian_engine::adapter::{NewInstructions, capabilities, is_version_from};
use std::path::PathBuf;
use tokio::task::spawn_blocking;

/// What a process that goes on with a conversation is to do about its instructions.
#[derive(Default)]
pub struct Renewal {
    /// It gives them anew.
    pub is_due: bool,
    /// For whoever starts it.
    pub warning: Option<String>,
}

impl Renewal {
    /// `can_be_given` is what [`Daemon::can_give_new_instructions`] said.
    pub fn new(is_due: bool, recipe: &Recipe, can_be_given: bool) -> Self {
        let warning = (is_due && !can_be_given).then(|| {
            let name = recipe.harness.name();
            let since = match capabilities(recipe.harness).new_instructions {
                NewInstructions::Replaced { since } => since,
                _ => "0",
            };
            format!(
                "this session's instructions have changed, but it may keep its old ones: {name} doesn't say that it is \
                 version {since} or later, which can be given others"
            )
        });
        Self {
            is_due: is_due && can_be_given,
            warning,
        }
    }

    /// For the next process of a thread, by this recipe.
    pub fn of_next(state: &State, recipe: &Recipe, project: &Project, can_be_given: bool) -> Self {
        let mut renewal = Self::new(state.may_lack(recipe), recipe, can_be_given);
        let last = state.process.recipe();
        let is_other = last.is_some_and(|it| it.system_prompt_hash != recipe.system_prompt_hash);
        let harness = recipe.harness;
        let ttl_ms = cache_ttl_ms(Some(&project.config.effective_config), harness.name());
        let reads_again = capabilities(harness).new_instructions != NewInstructions::Added
            && recipe.resume.is_some()
            && state.cold_at(ttl_ms) > now_ms();
        if is_other && reads_again && renewal.warning.is_none() {
            renewal.warning = Some(
                "this session's instructions have changed, so its first turn reads the whole conversation again at \
                 full price"
                    .to_owned(),
            );
        }
        renewal
    }
}

impl Daemon {
    /// The same for the next process of a thread, which may get a new profile and another program.
    pub async fn can_renew(
        &self,
        asked: &Asked,
        thread: &Shared,
        project: &Project,
        profile: Option<&Profile>,
        program: Option<&PathBuf>,
        env: &[(String, String)],
    ) -> bool {
        let recipe = {
            let thread = thread.borrow();
            let recipe = thread.state.process.recipe();
            // With a new profile only the start itself says whether they are others.
            recipe
                .filter(|it| profile.is_some() || thread.state.may_lack(it))
                .cloned()
        };
        match recipe {
            Some(mut recipe) => {
                recipe.program = program.cloned().or(recipe.program);
                let given = self.can_give_new_instructions(&recipe, project, &asked.caller, env);
                given.await
            }
            None => true,
        }
    }

    /// Whether the CLI of this recipe can be given other instructions for a conversation that goes on. Some it has to ask
    /// for their version, so call it only where that is needed.
    pub async fn can_give_new_instructions(
        &self,
        recipe: &Recipe,
        project: &Project,
        caller: &Caller,
        env: &[(String, String)],
    ) -> bool {
        let NewInstructions::Replaced { since } = capabilities(recipe.harness).new_instructions
        else {
            return true;
        };
        let program = recipe.program.clone();
        let program = program.unwrap_or_else(|| PathBuf::from(recipe.harness.name()));
        let (cwd, records) = (recipe.places.cwd.clone(), self.home.root.join("run"));
        let env = with_configured(env.to_vec(), project.env_for(caller)).into_iter();
        let env = env.map(|(name, value)| (name.into(), value.into()));
        let env = env.collect();
        let ask = move || version::ask(&program, &cwd, env, &records);
        // One that can't even say it fails to start in its own words.
        let version = spawn_blocking(ask).await.ok().and_then(Result::ok);
        is_version_from(version.flatten().as_deref(), since)
    }
}
