//! What a CLI is started with, and what it is asked before.
//!
//! **Nothing starts a CLI but by a [`Cleared`], and only [`Daemon::clear`] makes one**, so what has to be known of a launch is
//! known of the very one that starts: its recipe and its environment. To ask takes a while, and both may be others by then.
//! So whoever starts something says how to look at what is asked for, and that is done again after each question, until nothing is
//! left to ask.
//!
//! **Nothing of a launch is on disk before it is cleared**, its instructions among them ([`Texts`]).
//!
//! **A limited agent's launch is planned here as its shim will plan it** ([`Confinement::plan`]), with all that its CLI reads by then,
//! and whoever asked hears what doesn't hold. The policy goes into the journal, so that a daemon that starts later knows it too.

use super::Daemon;
use super::confirmed::{open_env, unanswered};
use super::instructions::Renewal;
use super::launch::Texts;
use super::requests::Asked;
use super::settings::Project;
use super::state::{Recipe, State};
use super::thread::Thread;
use crate::limits::{Audience, Caller, child_environment, refused, with_configured};
use crate::sandbox::{Bounds, Confinement, temporary};
use crate::transport::other_homes;
use crate::version;
use crate::wire::{ClientResponse, Part};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::{Axis, HarnessKind, NewInstructions, capabilities};
use meridian_engine::plain_path;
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
    /// Its limits aren't its owner's wish: a limited agent asks for it, or it was started by one.
    must_hold: bool,
    /// It goes on with a conversation that may not go by its instructions.
    may_lack: bool,
}

/// What a launch goes on from.
pub enum Before<'a> {
    Nothing,
    /// A copy of a conversation that goes by these instructions.
    Copy(Option<&'a str>),
    /// The last process of this thread. What a limited agent has started stays held to its limits when its owner sends it something.
    /// Once they take it over themselves, these are their wish.
    Thread {
        state: &'a State,
        is_taken_over: bool,
    },
}

/// What has come of looking at a request.
#[allow(clippy::large_enum_variant, reason = "there is one of them at a time")]
pub enum Seen<L, T> {
    /// There is nothing to start.
    Answer(ClientResponse),
    /// With what else was found.
    Launch(L, T),
}

/// What was learned of one launch. **Of any other it says nothing.**
#[derive(Default)]
struct Checked {
    about: Option<Launching>,
    /// What its CLI says of its version. **Nobody asked is no answer**, and counts as one that is too old.
    version: Option<String>,
    /// Of a limited agent, with what its sandbox doesn't hold.
    confined: Option<(Confinement, Vec<String>)>,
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
    confinement: Option<Confinement>,
    /// Its conversation is given its instructions anew.
    pub instructions_changed: bool,
}

type Parts = (Recipe, Vec<(String, String)>, Option<Confinement>);

impl Launching {
    pub fn new(
        (recipe, texts): (Recipe, Texts),
        before: &Before,
        project: &Project,
        caller: &Caller,
        env: &[(String, String)],
    ) -> Self {
        let (held, was_held) = match before {
            Before::Nothing => (None, false),
            Before::Copy(held) => (*held, false),
            Before::Thread {
                state,
                is_taken_over,
            } => {
                let last = state.process.confinement.as_ref();
                let was_held = last.is_some_and(|it| it.must_hold());
                (
                    state.instructions_held.as_deref(),
                    was_held && !is_taken_over,
                )
            }
        };
        Self {
            may_lack: recipe.may_miss_in(held),
            recipe,
            texts,
            env: with_configured(env.to_vec(), &project.config.effective_config.env),
            open_env: open_env(project),
            root: project.root.clone(),
            must_hold: caller.is_limited() || was_held,
        }
    }

    fn is_limited(&self) -> bool {
        self.recipe.limits().sandbox().is_limited()
    }

    /// What no CLI could be held to, whatever it says.
    fn must_fit(&self) -> io::Result<()> {
        let recipe = &self.recipe;
        if !self.is_limited() {
            return Ok(());
        }
        let sandbox = serde_json::json!(recipe.limits().sandbox());
        // Of the conversations that go on, only a spawn's has limits.
        if recipe.mode == LaunchMode::NativeTui && recipe.resume.is_some() {
            return Err(refused(format!(
                "this conversation is held to the {sandbox} sandbox, and its CLI's own screen can't be: Meridian does that only for \
                 spawns. `{} attach <handle>`, without --tui, shows it and takes your messages",
                Audience::Person.program()
            )));
        }
        if recipe.mode == LaunchMode::NativeTui {
            return Err(refused(format!(
                "a chat can't be held to the {sandbox} sandbox: Meridian does that only for spawns. Start a spawn of this agent, or \
                 a chat without it"
            )));
        }
        if !recipe.args.is_empty() {
            return Err(refused(format!(
                "it would run in the {sandbox} sandbox, and an argument of its own for the CLI (--arg) could undo that. Start it \
                 without one"
            )));
        }
        // Its settings, and what is protected of them, go by where it starts.
        let starts_in = self.root.as_ref().unwrap_or(&recipe.places.task_dir);
        if recipe.places.cwd != *starts_in {
            return Err(refused(format!(
                "its CLI starts in {}, as an earlier Meridian had it, and a sandbox holds only from {} on. Start a new spawn",
                plain_path(&recipe.places.cwd).display(),
                plain_path(starts_in).display()
            )));
        }
        Ok(())
    }
}

impl Checked {
    /// Whether the CLI has to be asked before this launch: for an agent with limits, or where its instructions may not be held. For
    /// any other it isn't, as some have to be run for that.
    fn is_needed(&self, launching: &Launching) -> bool {
        (launching.may_lack || launching.is_limited()) && self.about.as_ref() != Some(launching)
    }
}

impl Launch {
    pub fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    /// Once its thread is known. What its recipe names is on disk from then on.
    pub fn into_parts(self, thread: &Thread) -> io::Result<Parts> {
        self.texts.keep(thread)?;
        Ok((self.recipe, self.env, self.confinement))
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
        let mut checked = Checked::default();
        loop {
            self.identify_again(asked)?;
            let (launching, found) = match look(asked).await? {
                Seen::Answer(answer) => return Ok(Seen::Answer(answer)),
                Seen::Launch(launching, found) => (launching, found),
            };
            // Before the question: an answer couldn't let it start.
            launching.must_fit()?;
            if let (Some(why), Some(root)) = (&launching.open_env, &launching.root)
                && asked.has_person()
            {
                return Err(unanswered(root, Part::Env, why.clone()));
            }
            if !checked.is_needed(&launching) {
                return Ok(Seen::Launch(self.let_through(launching, checked)?, found));
            }
            checked = self.check(launching).await?;
        }
    }

    /// What takes a while and leaves no trace. A limited agent is refused here where its CLI can't be held to its limits.
    async fn check(&self, launching: Launching) -> io::Result<Checked> {
        if launching.is_limited() {
            return self.confine(launching).await;
        }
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
            confined: None,
        })
    }

    async fn confine(&self, launching: Launching) -> io::Result<Checked> {
        let home = self.home.clone();
        let password_file = self.configuration(None)?;
        let password_file = &password_file.user_config.notify.smtp_password_file;
        let password_file = password_file.clone();
        let projects: Vec<_> = self.agents_roots()?.into_iter().collect();
        let env = launching.env.clone();
        // The token isn't there yet, and nothing goes by what it is.
        let env = child_environment(
            env,
            &home.root,
            &home.launchers(),
            launching.root.as_deref(),
            String::new(),
        )?;
        let plan = move || {
            let recipe = &launching.recipe;
            let confinement = Confinement::new(&Bounds {
                limits: &recipe.limits(),
                project_root: launching.root.as_deref(),
                task_dir: &recipe.places.task_dir,
                cwd: &recipe.places.cwd,
                home: &home,
                other_homes: &other_homes(),
                password_file: password_file.as_deref(),
                projects: &projects,
                must_hold: match launching.must_hold {
                    true => &Axis::ALL,
                    false => &[],
                },
            })?;
            let confinement = confinement.expect("it has limits");
            let directory = temporary::Borrowed::new(&home)?;
            let mut request = recipe.request();
            // It has no thread yet, and nothing goes by which directory of them it gets.
            request.own_dir = Some(home.root.join("state/instructions"));
            let planned = confinement.plan(&mut request, directory.path().to_owned(), &env)?;
            Ok(Checked {
                version: planned.version,
                confined: Some((confinement, planned.warnings)),
                about: Some(launching),
            })
        };
        spawn_blocking(plan).await?
    }

    /// `checked` is about this launch, or it needed no check.
    fn let_through(&self, launching: Launching, checked: Checked) -> io::Result<Cleared> {
        let mut warnings = Vec::new();
        let mut confinement = None;
        if launching.is_limited() {
            let (policy, unheld) = checked.confined.expect("a limited launch is checked");
            warnings = unheld;
            warnings.extend(self.led_astray(launching.recipe.harness, &policy)?);
            self.remember_projects(&launching.recipe.limits())?;
            confinement = Some(policy);
        }
        let Launching {
            recipe,
            texts,
            env,
            open_env,
            root,
            may_lack,
            ..
        } = launching;
        let renewal = Renewal::new(may_lack, &recipe, checked.version.as_deref());
        warnings.splice(..0, renewal.warning);
        warnings.extend(open_env);
        Ok(Cleared {
            launch: Launch {
                recipe,
                texts,
                env,
                root,
                confinement,
                instructions_changed: renewal.is_due,
            },
            warnings,
        })
    }

    /// Whether this agent or one that runs could have the other write where it may not. It is refused where one of the two is
    /// held to its limits, and else is for their owner to know.
    fn led_astray(&self, cli: HarnessKind, new: &Confinement) -> io::Result<Vec<String>> {
        let mut warnings = Vec::new();
        for thread in self.in_memory() {
            let thread = thread.borrow();
            for process in thread.state.running() {
                let (Some(running), Some(recipe)) = (&process.confinement, process.recipe()) else {
                    continue;
                };
                let place = new.can_lead_astray(running, recipe.harness);
                let Some(place) = place.or_else(|| running.can_lead_astray(new, cli)) else {
                    continue;
                };
                let handle = &thread.handle;
                let why = format!(
                    "either it or {handle}, which runs now, could put a link in the place of {}, and the other one's sandbox \
                     would then let it write wherever that leads",
                    plain_path(&place).display()
                );
                if new.must_hold() || running.must_hold() {
                    return Err(refused(format!(
                        "{why}. Wait until {handle} has ended, or give this one another directory"
                    )));
                }
                warnings.push(why);
            }
        }
        Ok(warnings)
    }
}
