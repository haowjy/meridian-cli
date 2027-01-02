//! What a CLI is started with, and what it is checked for before.
//!
//! **Nothing starts a CLI but by a [`Cleared`], and only [`Daemon::clear`] makes one**, so what has to be known of a launch is
//! known of the very one that starts: its recipe and its environment.
//!
//! **Nothing of a launch is on disk before it is cleared**, its instructions among them ([`Texts`]).
//!
use super::Daemon;
use super::confirmed::{unanswered, unconfirmed};
use super::launch::Texts;
use super::policy::{Held, hold};
use super::requests::{Asked, invalid};
use super::settings::Project;
use super::state::Recipe;
use super::thread::Thread;
use crate::limits::{Limits, with_configured};
use crate::stores;
use crate::wire::ClientResponse;
use meridian_engine::adapter::{Policy, Surroundings};
use std::io;
use std::path::PathBuf;

/// A launch that is asked for.
pub struct Launching {
    recipe: Recipe,
    texts: Texts,
    held: Held,
    /// The most that it was given.
    most: Limits,
    /// Of whoever asks, with the `[env]` of its project.
    env: Vec<(String, String)>,
    /// What its project sets and it goes without, for want of an answer. With somebody to give one it doesn't start.
    open: Option<String>,
    /// Of its project. A CLI finds there what the project gives it to run.
    root: Option<PathBuf>,
    /// It goes on with a conversation that may not go by its instructions.
    may_lack: bool,
}

/// The conversation that a launch goes on with, or begins as a copy of.
pub struct Before {
    handle: String,
    /// The instructions that it goes by.
    pub instructions_held: Option<String>,
    /// Absent before there is one.
    store: Option<Option<String>>,
    inputs: PathBuf,
}

impl Before {
    pub fn of(thread: &Thread) -> Self {
        let state = &thread.state;
        let store = state.native_id.as_ref();
        Self {
            handle: state.handle.clone(),
            instructions_held: state.instructions_held.clone(),
            store: store.map(|_| state.native_store.clone()),
            inputs: thread.inputs().to_owned(),
        }
    }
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
    recipe: Recipe,
    texts: Texts,
    env: Vec<(String, String)>,
    pub policy: Policy,
    /// The most that a process of a thread which it begins ever gets.
    pub at_birth: Limits,
    /// Of its project.
    pub root: Option<PathBuf>,
    /// Its conversation is given its instructions anew.
    pub instructions_changed: bool,
    /// For whoever starts it.
    pub warnings: Vec<String>,
    /// The same, of what its agent is and isn't held to. That doesn't change with each message.
    pub policy_notes: Vec<String>,
}

type Parts = (Recipe, Vec<(String, String)>);

impl Launching {
    /// **A conversation is only gone on with where it is.** Elsewhere the CLI would find none with its ID, or another one.
    pub fn new(
        (mut recipe, mut texts): (Recipe, Texts),
        before: Option<&Before>,
        project: &Project,
        env: &[(String, String)],
    ) -> io::Result<Self> {
        let cli = recipe.harness;
        if !cli.is_known() {
            let cli = cli.name();
            return Err(invalid(format!("this build of Meridian can't run {cli}")));
        }
        let env = with_configured(env.to_vec(), &project.config.effective_config.env);
        let surroundings = Surroundings {
            env: &env,
            directory: &recipe.places.cwd,
        };
        let here = stores::of_launch(cli, surroundings);
        if let Some(Before {
            handle,
            store: Some(store),
            ..
        }) = before
            && !stores::is_same(store.as_deref(), here.as_deref())
        {
            return Err(invalid(stores::not_there(
                handle,
                cli,
                store.as_deref(),
                surroundings,
            )));
        }
        recipe.native_store = here;
        let inputs = before.map(|it| &*it.inputs);
        let rules = recipe.policy_hash.as_ref();
        let rules = rules.map(|it| texts.rules(it, inputs)).transpose()?;
        let most = recipe.limits;
        let held = hold(&mut recipe, &mut texts, rules.as_ref(), project)?;
        let goes_by = before.and_then(|it| it.instructions_held.as_deref());
        Ok(Self {
            may_lack: recipe.may_miss_in(goes_by),
            recipe,
            texts,
            open: unconfirmed(
                project.root.as_deref(),
                &project.config,
                !held.policy.approval.is_open(),
            ),
            held,
            most,
            env,
            root: project.root.clone(),
        })
    }

    fn let_through(self) -> Cleared {
        Cleared {
            recipe: self.recipe,
            texts: self.texts,
            env: self.env,
            policy: self.held.policy,
            at_birth: self.most,
            root: self.root,
            instructions_changed: self.may_lack,
            warnings: self.open.into_iter().collect(),
            policy_notes: self.held.notes,
        }
    }
}

impl Cleared {
    pub fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    /// For a start that is only shown.
    pub fn into_unkept(self) -> (Texts, Parts) {
        (self.texts, (self.recipe, self.env))
    }

    /// Once its thread is known. What its recipe names is on disk from then on.
    pub fn into_parts(self, thread: &Thread) -> io::Result<Parts> {
        self.texts.keep(thread)?;
        Ok((self.recipe, self.env))
    }
}

impl Daemon {
    /// What is asked for, once all is known that has to be. `look` says what that is as things stand; after a wait of its own
    /// it identifies whoever asks again.
    pub async fn clear<T>(
        &self,
        asked: &mut Asked,
        look: impl AsyncFnOnce(&mut Asked) -> io::Result<Seen<Launching, T>>,
    ) -> io::Result<Seen<Cleared, T>> {
        self.identify_again(asked)?;
        let (launching, found) = match look(asked).await? {
            Seen::Answer(answer) => return Ok(Seen::Answer(answer)),
            Seen::Launch(launching, found) => (launching, found),
        };
        if let (Some(why), Some(root)) = (&launching.open, &launching.root)
            && asked.has_person()
        {
            return Err(unanswered(root, why.clone()));
        }
        Ok(Seen::Launch(launching.let_through(), found))
    }
}
