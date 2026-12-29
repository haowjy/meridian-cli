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
}

/// What a thread's next process costs whoever starts it by this recipe, where that has other instructions. `is_renewed` when it
/// gives them anew. One whose CLI can't do that keeps its old ones, and the prompt cache.
pub fn price(
    state: &State,
    recipe: &Recipe,
    project: &Project,
    is_renewed: bool,
) -> Option<String> {
    let last = state.process.recipe()?;
    let harness = recipe.harness;
    let ttl_ms = cache_ttl_ms(Some(&project.config.effective_config), harness.name());
    let reads_again = last.system_prompt_hash != recipe.system_prompt_hash
        && (is_renewed || !state.may_lack(recipe))
        && capabilities(harness).new_instructions != NewInstructions::Added
        && recipe.resume.is_some()
        && state.cold_at(ttl_ms) > now_ms();
    reads_again.then(|| {
        "this session's instructions have changed, so its first turn reads the whole conversation again at full price".to_owned()
    })
}
