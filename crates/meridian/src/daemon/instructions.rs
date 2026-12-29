//! Which of our instructions a conversation goes by, and how a process that goes on with it gets others.
//!
//! **What a conversation holds is journaled with its thread** (`State::instructions_held`, by the name in `inputs/`), and
//! [`State::may_lack`] alone decides by it whether a process has to give them anew. The adapter knows how its CLI is given
//! them, and says once a conversation has them for good (`HarnessEvent::InstructionsHeld`). Until that is on disk, and
//! where nothing is known, they are given again.
//!
//! **A session whose instructions stay the same is started as ever.** Giving them anew also has some CLIs make their own
//! part of the prompt anew, and that costs the provider's cache with each upgrade.

use super::settings::{Project, cache_ttl_ms};
use super::state::{Recipe, State};
use crate::wire::now_ms;
use meridian_engine::adapter::{NewInstructions, capabilities, is_version_from};

/// What a process that goes on with a conversation is to do about its instructions.
#[derive(Default)]
pub struct Renewal {
    /// It gives them anew.
    pub is_due: bool,
    /// For whoever starts it.
    pub warning: Option<String>,
}

impl Renewal {
    /// `said` is what the CLI of this very recipe says of its version.
    pub fn new(may_lack: bool, recipe: &Recipe, said: Option<&str>) -> Self {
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
    pub fn of_next(state: &State, recipe: &Recipe, project: &Project, said: Option<&str>) -> Self {
        let mut renewal = Self::new(state.may_lack(recipe), recipe, said);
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
