//! Which of our instructions a conversation goes by, and how a process that goes on with it gets others.
//!
//! **What a conversation holds is journaled with its thread** (`State::instructions_held`, by the name in `inputs/`), and
//! [`State::may_lack`] alone decides by it whether a process has to give them anew. The adapter knows how its CLI is given
//! them, and says once a conversation has them for good (`HarnessEvent::InstructionsHeld`). Until that is on disk, and
//! where nothing is known, they are given again.
//!
//! **A session whose instructions stay the same is started as ever.** Giving them anew also has some CLIs make their own
//! part of the prompt anew, and that costs the provider's cache with each upgrade.

use super::Daemon;
use super::settings::{Project, cache_ttl_ms};
use super::state::{Recipe, State};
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

/// What the CLI of one recipe says of its version. **Nobody asked is no answer**, and counts as one that is too old.
#[derive(Default)]
pub struct Version {
    about: Option<Recipe>,
    said: Option<String>,
}

impl Version {
    /// Whether the CLI of the recipe that is about to start has to be asked first. It isn't where its instructions are held:
    /// some have to be run for that.
    pub fn is_needed(&self, may_lack: bool, recipe: &Recipe) -> bool {
        may_lack && self.about.as_ref() != Some(recipe)
    }
}

impl Renewal {
    pub fn new(may_lack: bool, recipe: &Recipe, version: &Version) -> Self {
        let said = version.said.as_deref();
        let said = said.filter(|_| version.about.as_ref() == Some(recipe));
        let too_old = match capabilities(recipe.harness).new_instructions {
            NewInstructions::Replaced { since } if !is_version_from(said, since) => Some(since),
            _ => None,
        };
        let warning = too_old.filter(|_| may_lack).map(|since| {
            let name = recipe.harness.name();
            format!(
                "this session's instructions have changed, but it may keep its old ones: {name} doesn't say that it is \
                 version {since} or later, which can be given others"
            )
        });
        Self {
            is_due: may_lack && too_old.is_none(),
            warning,
        }
    }

    /// For the next process of a thread, by this recipe.
    pub fn of_next(state: &State, recipe: &Recipe, project: &Project, version: &Version) -> Self {
        let mut renewal = Self::new(state.may_lack(recipe), recipe, version);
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
    /// Asked of the program itself, where the version matters for new instructions.
    pub async fn version_of(
        &self,
        recipe: Recipe,
        project: &Project,
        caller: &Caller,
        env: &[(String, String)],
    ) -> Version {
        let new = capabilities(recipe.harness).new_instructions;
        let said = match new {
            NewInstructions::Replaced { .. } => {
                let program = recipe.program.clone();
                let program = program.unwrap_or_else(|| PathBuf::from(recipe.harness.name()));
                let (cwd, records) = (recipe.places.cwd.clone(), self.home.root.join("run"));
                let env = with_configured(env.to_vec(), project.env_for(caller)).into_iter();
                let env = env.map(|(name, value)| (name.into(), value.into()));
                let env = env.collect();
                let ask = move || version::ask(&program, &cwd, env, &records);
                // One that can't even say it fails to start in its own words.
                let said = spawn_blocking(ask).await.ok().and_then(Result::ok);
                said.flatten()
            }
            NewInstructions::Taken | NewInstructions::Added => None,
        };
        Version {
            about: Some(recipe),
            said,
        }
    }
}
