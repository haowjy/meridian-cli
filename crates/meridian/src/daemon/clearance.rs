//! What a CLI is started with, and what it is asked before.
//!
//! **Nothing starts a CLI but by a [`Cleared`], and only [`Daemon::clear`] makes one**, so what has to be known of a launch is
//! known of the very one that starts: its recipe and its environment. To ask takes a while, and both may be others by then.
//! So whoever starts something says how to look at what is asked for, and that is done again after each question, until nothing is
//! left to ask.
//!
//! **Nothing of a launch is on disk before it is cleared**, its instructions among them ([`Texts`]).
//!
use super::Daemon;
use super::confirmed::{open_env, unanswered};
use super::instructions::Renewal;
use super::launch::Texts;
use super::requests::Asked;
use super::settings::Project;
use super::state::Recipe;
use super::thread::Thread;
use crate::limits::with_configured;
use crate::version;
use crate::wire::ClientResponse;
use meridian_engine::adapter::{NewInstructions, capabilities};
use std::io;
use std::path::PathBuf;
use tokio::task::spawn_blocking;

/// A launch that is asked for.
#[derive(Clone, PartialEq)]
pub struct Launching {
    recipe: Recipe,
    texts: Texts,
    /// Of whoever asks, with the `[env]` of its project.
    env: Vec<(String, String)>,
    /// Which variables of its project it goes without, for want of an answer. With somebody to give one it doesn't start.
    open_env: Option<String>,
    /// Of its project. A CLI finds there what the project gives it to run.
    root: Option<PathBuf>,
    /// It goes on with a conversation that may not go by its instructions.
    may_lack: bool,
}

/// What has come of looking at a request.
#[allow(clippy::large_enum_variant, reason = "there is one of them at a time")]
pub enum Seen<L, T> {
    /// There is nothing to start.
    Answer(ClientResponse),
    /// With what else was found.
    Launch(L, T),
}

/// A launch that may start now. **Nothing may be awaited between this and its line in the journal**: of two launches that may not run
/// together the second has to find the first.
pub struct Cleared {
    pub launch: Launch,
    /// For whoever starts it.
    pub warnings: Vec<String>,
}

/// All of it but what its thread adds.
pub struct Launch {
    recipe: Recipe,
    texts: Texts,
    env: Vec<(String, String)>,
    /// Of its project.
    pub root: Option<PathBuf>,
    /// Its conversation is given its instructions anew.
    pub instructions_changed: bool,
}

type Parts = (Recipe, Vec<(String, String)>);

impl Launching {
    /// `held` are the instructions that the conversation it goes on with, or begins as a copy of, goes by.
    pub fn new(
        (recipe, texts): (Recipe, Texts),
        held: Option<&str>,
        project: &Project,
        env: &[(String, String)],
    ) -> Self {
        Self {
            may_lack: recipe.may_miss_in(held),
            recipe,
            texts,
            env: with_configured(env.to_vec(), &project.config.effective_config.env),
            open_env: open_env(project),
            root: project.root.clone(),
        }
    }

    fn let_through(self, version: Option<String>) -> Cleared {
        let renewal = Renewal::new(self.may_lack, &self.recipe, version.as_deref());
        Cleared {
            launch: Launch {
                recipe: self.recipe,
                texts: self.texts,
                env: self.env,
                root: self.root,
                instructions_changed: renewal.is_due,
            },
            warnings: renewal.warning.into_iter().chain(self.open_env).collect(),
        }
    }

    /// Only then is the CLI asked, as some have to be run for that.
    fn goes_by_version(&self) -> bool {
        let new = capabilities(self.recipe.harness).new_instructions;
        self.may_lack && matches!(new, NewInstructions::Replaced { .. })
    }
}

impl Launch {
    pub fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    /// Once its thread is known. What its recipe names is on disk from then on.
    pub fn into_parts(self, thread: &Thread) -> io::Result<Parts> {
        self.texts.keep(thread)?;
        Ok((self.recipe, self.env))
    }
}

impl Daemon {
    /// What is asked for, once all is known that has to be. `look` says what that is as things stand, and is called again after each
    /// wait here, with whoever asks identified again. After a wait of its own it does that itself.
    pub async fn clear<T>(
        &self,
        asked: &mut Asked,
        mut look: impl AsyncFnMut(&mut Asked) -> io::Result<Seen<Launching, T>>,
    ) -> io::Result<Seen<Cleared, T>> {
        // What a CLI says of its version, for one launch. **Of any other it says nothing.**
        let mut said: Option<(Launching, Option<String>)> = None;
        loop {
            self.identify_again(asked)?;
            let (launching, found) = match look(asked).await? {
                Seen::Answer(answer) => return Ok(Seen::Answer(answer)),
                Seen::Launch(launching, found) => (launching, found),
            };
            if let (Some(why), Some(root)) = (&launching.open_env, &launching.root)
                && asked.has_person()
            {
                return Err(unanswered(root, why.clone()));
            }
            let version = match said {
                Some((about, version)) if about == launching => version,
                _ if launching.goes_by_version() => {
                    let version = self.version_of(&launching).await;
                    said = Some((launching, version));
                    continue;
                }
                _ => None,
            };
            return Ok(Seen::Launch(launching.let_through(version), found));
        }
    }

    /// `None` where the CLI doesn't say it, which counts as one that is too old.
    async fn version_of(&self, launching: &Launching) -> Option<String> {
        let recipe = &launching.recipe;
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
}
