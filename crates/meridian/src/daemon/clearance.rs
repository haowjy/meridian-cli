//! What a CLI is started with, and what it is asked before.
//!
//! **Nothing starts a CLI but by a [`Cleared`], and only [`Daemon::clear`] makes one**, so what has to be known of a launch is
//! known of the very one that starts: its recipe and its environment. To ask takes a while ([`Daemon::check`]), and both
//! may be others by then. So whoever starts something asks [`Checked::is_needed`] once more after its last `await`, and asks again
//! until it isn't.

use super::Daemon;
use super::settings::Project;
use super::state::Recipe;
use crate::limits::{Caller, with_configured};
use crate::sandbox::version;
use meridian_engine::adapter::{NewInstructions, capabilities};
use std::io;
use std::path::PathBuf;
use tokio::task::spawn_blocking;

/// A launch that is asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Launching {
    pub recipe: Recipe,
    /// Of whoever asks, with the `[env]` that counts for them.
    env: Vec<(String, String)>,
}

/// What was learned of one launch. **Of any other it says nothing.**
#[derive(Default)]
pub struct Checked {
    about: Option<Launching>,
    /// What its CLI says of its version. **Nobody asked is no answer**, and counts as one that is too old.
    version: Option<String>,
}

/// A launch that may start now. Don't keep it across an `await`.
pub struct Cleared {
    recipe: Recipe,
    env: Vec<(String, String)>,
}

impl Launching {
    pub fn new(
        recipe: Recipe,
        project: &Project,
        caller: &Caller,
        env: &[(String, String)],
    ) -> Self {
        Self {
            recipe,
            env: with_configured(env.to_vec(), project.env_for(caller)),
        }
    }
}

impl Checked {
    /// Whether the CLI has to be asked before this launch. It isn't where its instructions are held: some have to be run for
    /// that.
    pub fn is_needed(&self, may_lack: bool, launching: &Launching) -> bool {
        may_lack && self.about.as_ref() != Some(launching)
    }

    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }
}

impl Cleared {
    pub fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    pub fn into_parts(self) -> (Recipe, Vec<(String, String)>) {
        (self.recipe, self.env)
    }
}

impl Daemon {
    /// Asked of the program itself, where the version matters for new instructions.
    pub async fn check(&self, launching: Launching) -> io::Result<Checked> {
        let recipe = &launching.recipe;
        let version = match capabilities(recipe.harness).new_instructions {
            NewInstructions::Replaced { .. } => {
                let program = recipe.program.clone();
                let program = program.unwrap_or_else(|| PathBuf::from(recipe.harness.name()));
                let (cwd, records) = (recipe.places.cwd.clone(), self.home.root.join("run"));
                let env = launching.env.iter();
                let env = env.map(|(name, value)| (name.into(), value.into()));
                let env = env.collect();
                let ask = move || version::ask(&program, &cwd, env, &records);
                // One that can't even say it fails to start in its own words.
                let said = spawn_blocking(ask).await.ok().and_then(Result::ok);
                said.flatten()
            }
            NewInstructions::Taken | NewInstructions::Added => None,
        };
        Ok(Checked {
            about: Some(launching),
            version,
        })
    }

    pub fn clear(&self, launching: Launching) -> io::Result<Cleared> {
        let Launching { recipe, env } = launching;
        Ok(Cleared { recipe, env })
    }
}
