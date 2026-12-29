//! A spawn that begins as a copy of a conversation: `spawn --fork`. It is started as any other is, by its parent's
//! recipe, and differs in that and in what it is told first.
//!
//! **Its recipe is its parent's whole**, since all that a harness makes the beginning of its prompt from is in there, and
//! the provider's cache is hit only while that stays the same. What is the fork's own goes into its first message.

use super::Daemon;
use super::clearance::{Checked, Launching};
use super::environment::Environment;
use super::instructions::Renewal;
use super::requests::{Asked, Prepared, Source, invalid};
use super::run_there::name_there;
use super::settings::Project;
use super::state::Recipe;
use crate::limits::{Audience, Caller, Limits, refused};
use crate::places::Place;
use crate::wire::{ClientResponse, Task};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::{forks_cold, headless_args};
use std::io;
use std::rc::Rc;

/// What is taken over from the parent, as it stands when the fork begins.
pub struct Copied {
    pub parent: String,
    pub recipe: Recipe,
    /// What the parent's conversation goes by.
    pub instructions_held: Option<String>,
    pub instructions_changed: bool,
    calling: Calling,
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
    /// For a process of the fork's own, held to what its parent was given as well.
    pub fn recipe_within(&self, limits: Limits) -> io::Result<Recipe> {
        let parent = &self.recipe.limits;
        if limits.sandbox() < parent.sandbox() {
            let (own, wanted) = (limits.sandbox(), parent.sandbox());
            let (own, wanted) = (serde_json::json!(own), serde_json::json!(wanted));
            return Err(refused(format!(
                "{} runs in the {wanted} sandbox, and what this session starts may only have {own}. A fork runs as its \
                 parent does; a plain `spawn` starts a new agent",
                self.parent
            )));
        }
        let limits = parent.and(&limits).capped(parent.sandbox());
        Ok(Recipe {
            limits,
            ..self.recipe.clone()
        })
    }

    fn lacks_instructions(&self) -> bool {
        self.recipe.may_miss_in(self.instructions_held.as_deref())
    }

    pub fn warning(&self) -> Option<String> {
        let harness = self.recipe.harness;
        forks_cold(harness, self.recipe.model_there()).then(|| {
            format!(
                "a fork in {} starts without its parent's prompt cache, so its first turn reads the whole conversation \
                 at full price",
                harness.name()
            )
        })
    }

    /// What the fork is told before its task.
    pub fn introduction(&self, handle: &str, caller: &Caller) -> String {
        let parent = &self.parent;
        let who = match caller.parent_name() {
            None => "Your user asked for you".to_owned(),
            Some(name) if name == *parent => format!("{parent} asked for you and gets your report"),
            Some(name) => format!("{name}, another agent, asked for you and gets your report"),
        };
        let mut text = format!(
            "[Meridian] You are {handle}, a fork of {parent}: all of the conversation above is a copy of {parent}'s, \
             which goes on without you. {who}. What {parent} was working on stays its work. Yours is only the task \
             below."
        );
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
        parent: &str,
        env: Environment,
    ) -> io::Result<ClientResponse> {
        // First without an environment, which can take a login shell to read.
        let (copied, project, place) = self.to_copy(asked, parent)?;
        let harness = Some(copied.recipe.harness);
        let (_, limits) = self.may_begin(&asked.caller, &project, &place, &task, harness)?;
        copied.recipe_within(limits)?;
        let env = env.read().await?;
        let mut checked = Checked::default();
        let (mut copied, project, place) = loop {
            self.identify_again(asked)?;
            if let Some(answer) = self.repeated(asked)? {
                return Ok(answer);
            }
            let (copied, project, place) = self.to_copy(asked, parent)?;
            let project = project.with_variables(&asked.caller, &env)?;
            let (_, limits) = self.may_begin(&asked.caller, &project, &place, &task, harness)?;
            let recipe = copied.recipe_within(limits)?;
            let launching = Launching::new(recipe, &project, &asked.caller, &env);
            if !checked.is_needed(copied.lacks_instructions(), &launching) {
                break (copied, project, place);
            }
            // The parent may go on by another recipe while this one's CLI is asked.
            checked = self.check(launching).await?;
        };
        let renewal = Renewal::new(
            copied.lacks_instructions(),
            &copied.recipe,
            checked.version(),
        );
        copied.instructions_changed = renewal.is_due;
        let warnings = copied.warning().into_iter().chain(renewal.warning);
        let prepared = Prepared {
            project,
            warnings: warnings.collect(),
            place,
            source: Source::Copy(Box::new(copied)),
            env,
            checked,
        };
        self.begin(asked, task, prepared, None)
    }

    fn to_copy(&self, asked: &Asked, parent: &str) -> io::Result<(Copied, Project, Place)> {
        let copied = self.copied(asked, parent)?;
        let project = self.project_of(&self.thread(parent)?)?;
        let place = Place::Saved(copied.recipe.places.task_dir.clone());
        Ok((copied, project, place))
    }

    fn copied(&self, asked: &Asked, parent: &str) -> io::Result<Copied> {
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
        let native_id = state.native_id.clone().ok_or_else(|| {
            invalid(format!(
                "{handle} hasn't got as far as a conversation, so there is nothing to fork"
            ))
        })?;
        let recipe = state.process.recipe().cloned();
        let mut recipe = Recipe {
            mode: LaunchMode::Contained,
            terminal: None,
            resume: None,
            fork: Some(native_id),
            ..recipe.ok_or_else(|| invalid("no recipe"))?
        };
        recipe.places.must_be_there()?;
        recipe.follow_model(state.model.clone());
        if state.is_chat() {
            recipe.args = headless_args(recipe.harness, &recipe.args);
        }
        let execution = state.process.execution.as_ref();
        let calls = execution.is_some_and(|it| !it.tools.is_empty());
        let calling = match asked.caller.handle() == Some(handle) || calls {
            true => Calling::Yes,
            false if state.is_chat() && !self.open_in(handle).is_empty() => Calling::Perhaps,
            false => Calling::No,
        };
        Ok(Copied {
            parent: handle.clone(),
            recipe,
            instructions_held: state.instructions_held.clone(),
            instructions_changed: false,
            calling,
        })
    }
}
