//! What a CLI is started with, and what it is asked before.
//!
//! **Nothing starts a CLI but by a [`Cleared`], and only [`Daemon::clear`] makes one**, so what has to be known of a launch is
//! known of the very one that starts: its recipe and its environment. To ask takes a while ([`Daemon::check`]), and both
//! may be others by then. So whoever starts something asks [`Checked::is_needed`] once more after its last `await`, and asks again
//! until it isn't.
//!
//! **A limited agent's launch is planned here as its shim will plan it** ([`Confinement::plan`]), with all that its CLI reads by then,
//! and whoever asked hears what doesn't hold before anything is on disk. The policy goes into the journal, so that a daemon that
//! starts later knows it too.

use super::settings::Project;
use super::state::Recipe;
use super::{Daemon, Shared};
use crate::limits::{Caller, child_environment, refused, with_configured};
use crate::sandbox::{Bounds, Confinement, temporary, version};
use crate::transport::other_homes;
use crate::wire::{NOT_NOW, refused_as};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::{Axis, HarnessKind, NewInstructions, capabilities};
use meridian_engine::plain_path;
use std::io;
use std::path::PathBuf;
use tokio::task::spawn_blocking;

/// A launch that is asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Launching {
    pub recipe: Recipe,
    /// Of whoever asks, with the `[env]` that counts for them.
    env: Vec<(String, String)>,
    /// Of its project. A CLI finds there what the project gives it to run.
    root: Option<PathBuf>,
    /// Its limits aren't its owner's wish: a limited agent asks for it, or it was started by one.
    must_hold: bool,
}

/// What was learned of one launch. **Of any other it says nothing.**
#[derive(Default)]
pub struct Checked {
    about: Option<Launching>,
    /// What its CLI says of its version. **Nobody asked is no answer**, and counts as one that is too old.
    version: Option<String>,
    /// Of a limited agent, with what its sandbox doesn't hold.
    confined: Option<(Confinement, Vec<String>)>,
}

/// A launch that may start now. Don't keep it across an `await`.
pub struct Cleared {
    pub launch: Launch,
    /// For whoever starts it.
    pub warnings: Vec<String>,
}

/// All of it but what its thread adds.
pub struct Launch {
    recipe: Recipe,
    env: Vec<(String, String)>,
    confinement: Option<Confinement>,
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
            root: project.root.clone(),
            must_hold: caller.is_limited(),
        }
    }

    /// The next process of a thread. What a limited agent has started stays held to its limits when its owner sends it something. Once
    /// they take it over themselves (`adopts`), these are their wish.
    pub fn again(self, thread: &Shared, adopts: bool) -> Self {
        let thread = thread.borrow();
        let before = thread.state.process.confinement.as_ref();
        let was_held = before.is_some_and(|it| it.must_hold());
        Self {
            must_hold: self.must_hold || was_held && !adopts,
            ..self
        }
    }

    fn is_limited(&self) -> bool {
        self.recipe.limits.sandbox().is_limited()
    }

    /// What no CLI could be held to, whatever it says.
    fn must_fit(&self) -> io::Result<()> {
        let recipe = &self.recipe;
        if !self.is_limited() {
            return Ok(());
        }
        let sandbox = serde_json::json!(recipe.limits.sandbox());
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
    pub fn is_needed(&self, may_lack: bool, launching: &Launching) -> bool {
        (may_lack || launching.is_limited()) && self.about.as_ref() != Some(launching)
    }

    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }
}

impl Launch {
    pub fn recipe(&self) -> &Recipe {
        &self.recipe
    }

    pub fn into_parts(self) -> (Recipe, Vec<(String, String)>, Option<Confinement>) {
        (self.recipe, self.env, self.confinement)
    }
}

impl Daemon {
    /// What takes a while and leaves no trace. A limited agent is refused here where its CLI can't be held to its limits.
    pub async fn check(&self, launching: Launching) -> io::Result<Checked> {
        launching.must_fit()?;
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
        let env = launching.env.clone();
        // The token isn't there yet, and nothing goes by what it is.
        let env = child_environment(env, &home.root, &home.launchers(), String::new())?;
        let plan = move || {
            let recipe = &launching.recipe;
            let confinement = Confinement::new(&Bounds {
                limits: &recipe.limits,
                project_root: launching.root.as_deref(),
                task_dir: &recipe.places.task_dir,
                cwd: &recipe.places.cwd,
                home: &home,
                other_homes: &other_homes(),
                password_file: password_file.as_deref(),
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

    /// `checked` is about this launch, or it needed no check. Nothing may be awaited between this and its line in the journal: of
    /// two launches that may not run together the second has to find the first.
    pub fn clear(&self, launching: Launching, checked: Checked) -> io::Result<Cleared> {
        launching.must_fit()?;
        let mut warnings = Vec::new();
        let mut confinement = None;
        if launching.is_limited() {
            let confined = checked.confined;
            let confined = confined.filter(|_| checked.about.as_ref() == Some(&launching));
            let (policy, unheld) = confined.ok_or_else(|| {
                let why =
                    "what this agent may do, or how it is started, has changed just now. Ask again";
                refused_as(NOT_NOW, why)
            })?;
            warnings = unheld;
            warnings.extend(self.led_astray(launching.recipe.harness, &policy)?);
            confinement = Some(policy);
        }
        let Launching { recipe, env, .. } = launching;
        Ok(Cleared {
            launch: Launch {
                recipe,
                env,
                confinement,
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
