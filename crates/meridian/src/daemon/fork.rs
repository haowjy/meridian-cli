//! A spawn that begins as a copy of a conversation: `spawn --fork`. It is started as any other is, by its parent's
//! recipe, and differs in that and in what it is told first.
//!
//! **Its recipe is its parent's in all that nobody names another for**: the provider's cache is hit only while what a harness makes the
//! beginning of its prompt from stays the same. So what is the fork's own in any case goes into its first message.

use super::Daemon;
use super::clearance::Before;
use super::environment::Environment;
use super::from::Handoff;
use super::launch::Profile;
use super::requests::{Asked, invalid};
use super::run_there::name_there;
use super::settings::Project;
use super::spawn_start::Prepared;
use super::state::Recipe;
use crate::limits::{Audience, Limits, refused};
use crate::places::Place;
use crate::wire::{ClientResponse, LaunchOptions, Task, ThreadRef};
use meridian_engine::LaunchMode;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

/// What is taken over from the parent, as it stands when the fork begins.
pub struct Copied {
    pub parent: String,
    pub work: Option<String>,
    pub task_dir_named: Option<PathBuf>,
    pub recipe: Recipe,
    pub before: Before,
    calling: Calling,
    moves: bool,
}

/// Whether the parent was in a tool call. The harness ends that in the copy with a result of its own making, which says
/// that it failed.
#[derive(Clone, Copy, PartialEq)]
enum Calling {
    No,
    /// Nothing tells what a person's TUI does.
    Perhaps,
    Yes,
}

impl Copied {
    /// For a process of the fork's own, which gets no more than its parent has.
    pub fn recipe_within(&self, limits: Limits) -> Recipe {
        let mut recipe = self.recipe.clone();
        recipe.limits = recipe.limits.and(limits);
        recipe
    }

    /// What the fork is told before all else.
    pub fn introduction(&self, handle: &str) -> String {
        let parent = &self.parent;
        let mut text = format!(
            "[Meridian] You are {handle}, a fork of {parent}: all of the conversation above is a copy of {parent}'s, \
             which goes on without you. What {parent} was working on stays its work. Yours is only the task below."
        );
        if self.moves {
            text += &format!(" You work in another directory than {parent}, which is named below.");
        }
        let real = format!(
            "is not real: copying put it there. The call goes on in {parent}, which gets the real result. Don't wait \
             for it, and don't do it again."
        );
        let shown = "interrupted, cancelled, failed or of unknown outcome";
        text += &match self.calling {
            Calling::No => String::new(),
            Calling::Perhaps => format!(
                " {parent} may have been in a tool call when it was copied. If so, a last result above that calls it \
                 {shown} {real}"
            ),
            Calling::Yes => format!(
                " {parent} was in a tool call when it was copied, and Meridian sees that call still running. A last \
                 result above that calls it {shown} {real}"
            ),
        };
        text
    }
}

impl Daemon {
    /// A spawn that begins as a copy of a thread, if the caller may have that. **Nothing is awaited between the last look at
    /// the thread and the fork's journal**, so all of it is of one moment.
    pub async fn fork(
        self: &Rc<Self>,
        asked: &mut Asked,
        task: Task,
        parent: ThreadRef,
        options: LaunchOptions,
        env: Environment,
    ) -> io::Result<ClientResponse> {
        // First without an environment, which can take a login shell to read.
        let (copied, project, place) = self.to_copy(asked, &parent, &options)?;
        let harness = Some(copied.recipe.harness);
        self.may_begin(&asked.caller, &project, &place, &task, harness)?;
        let env = env.read().await?;
        let profile = {
            let project = project.with_variables(&asked.caller, &env)?;
            let is_due = copied.recipe.policy_hash.is_none();
            let last = (copied.recipe, is_due);
            self.profile_again(
                &copied.parent,
                &last,
                &project,
                LaunchMode::Contained,
                &options,
                &env,
            )
            .await?
        };
        self.identify_again(asked)?;
        if let Some(answer) = self.repeated(asked)? {
            return Ok(answer);
        }
        let (copied, project, place) = self.to_copy(asked, &parent, &options)?;
        let prepared = Prepared {
            project: project.with_variables(&asked.caller, &env)?,
            warnings: profile.iter().flat_map(Profile::warnings).collect(),
            place,
            is_named: options.task_dir.is_some(),
            options,
            profile: profile.map(Box::new),
            copied: Some(Box::new(copied)),
            env,
            handoff: Handoff::default(),
        };
        let cleared = self.clear_spawn(asked, &prepared, &task)?;
        self.begin_or_show(asked, &task, prepared, cleared).await
    }

    fn to_copy(
        &self,
        asked: &Asked,
        parent: &ThreadRef,
        options: &LaunchOptions,
    ) -> io::Result<(Copied, Project, Place)> {
        let ThreadRef::Thread(parent) = parent else {
            unreachable!("`asked` names the caller's thread")
        };
        let copied = self.copied(asked, parent, options)?;
        let project = self.project_of(&self.thread(parent)?)?;
        let place = Place::Saved(copied.recipe.places.works_in().to_owned());
        Ok((copied, project, place))
    }

    fn copied(&self, asked: &Asked, parent: &str, options: &LaunchOptions) -> io::Result<Copied> {
        // A copy knows all that was said there.
        if asked.caller.handle() != Some(parent) && !self.is_own(&asked.caller, parent)? {
            return Err(refused(format!(
                "{parent} isn't one of this session's spawns, and an agent forks only those and itself"
            )));
        }
        let parent = self.thread(parent)?;
        let parent = parent.borrow();
        let (handle, state) = (&parent.handle, &parent.state);
        if let Some(remote) = state.process.remote() {
            let name = self.machine_name(&remote.asked.machine);
            let there = name_there(&state.process);
            return Err(invalid(match (there, &state.process.ended) {
                (None, Some(_)) => {
                    format!("{name} has nothing of {handle}, so there is nothing to fork")
                }
                _ => format!(
                    "{handle}'s conversation is on {name}, and can be forked only there. On {name}: {} spawn \
                     --fork {} --prompt <text>",
                    Audience::Person.program(),
                    there.map_or("<its handle there>", String::as_str)
                ),
            }));
        }
        let recipe = state.recipe_to_go_on()?.clone();
        let native_id = state.native_id.clone().ok_or_else(|| {
            invalid(format!(
                "{handle} hasn't got as far as a conversation, so there is nothing to fork"
            ))
        })?;
        let mut recipe = Recipe {
            mode: LaunchMode::Contained,
            terminal: None,
            resume: None,
            fork: Some(native_id),
            ..recipe
        };
        let cli = recipe.harness;
        if let Some(other) = options.harness.filter(|it| *it != cli) {
            return Err(invalid(format!(
                "{handle}'s conversation is {}'s, and {} can't read it. `spawn --from {handle} --harness {}` starts one there that is \
                 told where the work stands",
                cli.name(),
                other.name(),
                other.name()
            )));
        }
        let mut moves = false;
        if let Some(named) = &options.task_dir {
            let task_dir = Place::Named(named.clone()).look()?;
            moves = task_dir != recipe.places.task_dir;
            recipe.places.task_dir = task_dir;
        }
        recipe.places.settle()?;
        let execution = state.process.execution.as_ref();
        let calls = execution.is_some_and(|it| !it.tools.is_empty());
        let calling = match asked.caller.handle() == Some(handle) || calls {
            true => Calling::Yes,
            false if state.is_chat() && !self.open_in(handle).is_empty() => Calling::Perhaps,
            false => Calling::No,
        };
        Ok(Copied {
            parent: handle.clone(),
            work: state.work_dir_name.clone(),
            task_dir_named: state.task_dir_named.clone(),
            recipe,
            before: Before::of(&parent),
            calling,
            moves,
        })
    }
}
