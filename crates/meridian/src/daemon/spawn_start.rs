//! How a new spawn begins: what it needs from its project and from Mars, what is said against it, and its first line on
//! disk. A fork (`fork.rs`) and another machine's start (`run_for.rs`) begin here too.

use super::Daemon;
use super::briefing;
use super::clearance::{Cleared, Launching, Seen};
use super::converse::first_message;
use super::environment::Environment;
use super::fork::Copied;
use super::from::{Chosen, Handoff, NOTHING_TO_RUN};
use super::launch::{
    Profile, Texts, check_description, check_headless, give_instructions, must_be_takeable,
};
use super::process::Start;
use super::requests::{Asked, invalid};
use super::settings::Project;
use super::state::{Created, Fact, Recipe, ReportTo};
use crate::limits::{Caller, Limits};
use crate::places::{Place, Places};
use crate::wire::{Accepted, ClientResponse, NewSpawn, Task};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::HarnessKind;
use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

/// What a new spawn is started by, as it was when it was asked for.
pub struct Prepared {
    pub project: Project,
    pub place: Place,
    pub source: Source,
    pub env: Vec<(String, String)>,
    pub warnings: Vec<String>,
    pub handoff: Handoff,
}

/// Where its recipe comes from.
pub enum Source {
    New(Box<NewSpawn>, Option<Box<Profile>>),
    Copy(Box<Copied>),
}

impl Daemon {
    pub async fn new_spawn(
        self: &Rc<Self>,
        asked: &mut Asked,
        task: Task,
        mut new: NewSpawn,
        env: Environment,
    ) -> io::Result<ClientResponse> {
        let (project, place) = self.placed(asked, new.caller_dir.take(), new.task_dir.take())?;
        let handoff = self.handoff(asked, &new.from, &project).await?;
        let prepared = self.prepare(&asked.caller, (project, place), &task, new, handoff, env);
        let prepared = prepared.await?;
        let look = async |asked: &mut Asked| {
            if let Some(answer) = self.repeated(asked)? {
                return Ok(Seen::Answer(answer));
            }
            Ok(Seen::Launch(
                self.launching(&asked.caller, &prepared, &task)?,
                (),
            ))
        };
        match self.clear(asked, look).await? {
            Seen::Answer(answer) => Ok(answer),
            Seen::Launch(cleared, ()) => self.begin_or_show(asked, &task, prepared, cleared).await,
        }
    }

    /// What takes a while and leaves no trace: everything that a new spawn needs from its project and Mars.
    pub async fn prepare(
        &self,
        caller: &Caller,
        (project, place): (Project, Place),
        task: &Task,
        mut new: NewSpawn,
        handoff: Handoff,
        env: Environment,
    ) -> io::Result<Prepared> {
        let asked = Chosen {
            agent: new.agent.take(),
            harness: new.harness,
            model: new.model.take(),
            effort: new.effort.take(),
            approval: new.approval,
        };
        let choice = handoff.choose(asked, std::mem::take(&mut new.skills), None);
        if !choice.asks_mars() && choice.chosen.harness.is_none() {
            return Err(handoff.nothing_to_run(caller.program()));
        }
        new.harness = choice.chosen.harness;
        // Before a login shell or Mars runs. A variable only ever narrows what these go by.
        let (task_dir, _) = self.may_begin(caller, &project, &place, task, new.harness)?;
        let env = env.read().await?;
        let project = project.with_variables(caller, &env)?;
        if let Some(agent) = choice
            .chosen
            .agent
            .as_ref()
            .filter(|_| new.system_prompt.is_some())
        {
            return Err(invalid(format!(
                "an agent brings its own instructions, and this is to be {agent}. `--agent \"\"` starts it without one"
            )));
        }
        if !choice.skills.is_empty() && new.system_prompt.is_some() {
            return Err(invalid(
                "skills are part of what an agent is instructed with, so they can't be combined with a system prompt. Put that \
                 into the prompt",
            ));
        }
        let settled = self.settle(
            &handoff,
            choice,
            (&project, &task_dir),
            LaunchMode::Contained,
            &env,
        );
        let settled = settled.await?;
        new.model = settled.model;
        (new.effort, new.approval) = (settled.effort, settled.approval);
        Ok(Prepared {
            env,
            warnings: settled.warnings,
            project,
            place,
            source: Source::New(Box::new(new), settled.profile.map(Box::new)),
            handoff,
        })
    }

    /// What can be said against it without the environment or a profile. `harness` once it is known.
    pub fn may_begin(
        &self,
        caller: &Caller,
        project: &Project,
        place: &Place,
        task: &Task,
        harness: Option<HarnessKind>,
    ) -> io::Result<(PathBuf, Limits)> {
        self.takes_new_work()?;
        let config = &project.config.effective_config;
        if let Some(harness) = harness {
            check_headless(config, harness)?;
            must_be_takeable(harness, &task.prompt)?;
        }
        if let Some(text) = &task.description {
            check_description(text)?;
        }
        let begun = caller.child(place, config.spawn.max_depth)?;
        project.check_spawn_directory(&begun.0)?;
        Ok(begun)
    }

    /// What a new spawn is started by, as things stand now.
    pub fn launching(
        &self,
        caller: &Caller,
        prepared: &Prepared,
        task: &Task,
    ) -> io::Result<Launching> {
        let Prepared {
            project,
            place,
            source,
            env,
            ..
        } = prepared;
        let harness = match source {
            Source::New(new, profile) => {
                let harness = profile.as_ref().map(|it| it.harness).or(new.harness);
                harness.ok_or_else(|| invalid(NOTHING_TO_RUN))?
            }
            Source::Copy(copied) => copied.recipe.harness,
        };
        let (task_dir, limits) = self.may_begin(caller, project, place, task, Some(harness))?;
        let mut texts = Texts::default();
        let (recipe, before) = match source {
            Source::Copy(copied) => (copied.recipe_within(limits), Some(&copied.before)),
            Source::New(new, profile) => {
                let places = Places::new(project.root.as_deref(), task_dir)?;
                let mut recipe = Recipe {
                    program: new.program.clone(),
                    args: new.args.clone(),
                    model: new.model.clone(),
                    model_override: new.model.clone(),
                    harness_chosen: new.harness.is_some(),
                    effort_override: new.effort.clone(),
                    approval_override: new.approval,
                    ..Recipe::new(harness, LaunchMode::Contained, places, limits)
                };
                match profile {
                    Some(profile) => profile.apply(&mut recipe, &mut texts, project),
                    None => {
                        let own = new.system_prompt.clone();
                        give_instructions(&mut recipe, &mut texts, own, project, None);
                    }
                }
                (recipe, None)
            }
        };
        Launching::new((recipe, texts), before, project, env)
    }

    /// What was asked for of this machine: with `--dry-run` only what it comes to.
    pub async fn begin_or_show(
        self: &Rc<Self>,
        asked: &Asked,
        task: &Task,
        prepared: Prepared,
        cleared: Cleared,
    ) -> io::Result<ClientResponse> {
        match task.dry_run {
            true => self.spawn_to_be(asked, task, prepared, cleared).await,
            false => self.begin(asked, task, prepared, cleared, None),
        }
    }

    /// Have the spawn on disk before anything of it runs. `report_to` when it is another machine's, which gets its report.
    pub fn begin(
        self: &Rc<Self>,
        asked: &Asked,
        task: &Task,
        Prepared {
            project,
            source,
            mut warnings,
            handoff,
            ..
        }: Prepared,
        mut cleared: Cleared,
        report_to: Option<ReportTo>,
    ) -> io::Result<ClientResponse> {
        let copied = match source {
            Source::Copy(copied) => Some(copied),
            Source::New(..) => None,
        };
        let wanted = task
            .work
            .clone()
            .or_else(|| copied.as_ref().and_then(|it| it.work.clone()));
        let work = self.work_of(asked, wanted)?;
        let work_dir_name = work.or_else(|| handoff.work());
        warnings.append(&mut cleared.warnings);
        warnings.append(&mut cleared.policy_notes);
        let thread = self.next_thread(&project.id, 'p')?;
        let handle = thread.handle.clone();
        let thread = Rc::new(RefCell::new(thread));
        let attempt = self.next_attempt(&thread);
        let accepted = Accepted {
            successors: Vec::new(),
            handle: handle.clone(),
            message: attempt.2.clone(),
            assignment: attempt.2.clone(),
            joined: false,
            note: false,
            warnings,
        };
        let response = ClientResponse::Accepted(accepted);
        let created_work = work_dir_name.clone();
        let created = Created {
            parent: asked.caller.parent_name(),
            work_dir_name,
            description: task.description.clone().filter(|it| !it.is_empty()),
            forked_from: copied.as_ref().map(|it| it.parent.clone()),
            from_threads: handoff.ids(),
            asked_by: Some(self.caller_record(asked)),
            ..project.created(handle.clone(), cleared.at_birth)
        };
        let mut facts = vec![Fact::ThreadCreated(Box::new(created))];
        // Those that its parent's conversation went by.
        let held = copied
            .as_ref()
            .and_then(|it| it.before.instructions_held.clone());
        facts.extend(held.map(|name| Fact::InstructionsHeld { name }));
        let recipe = cleared.recipe();
        let given = briefing::give(&project, &handle, created_work.as_deref(), recipe)?;
        let opening = briefing::opening(&handle, &asked.caller, &given, &recipe.places);
        let introduction = introduction(&handle, opening, copied.as_deref(), &handoff);
        let mut message = first_message(
            attempt.2.clone(),
            &asked.caller,
            task.prompt.clone(),
            Some(introduction),
        );
        message.report_to = report_to;
        let start = Start {
            facts,
            cleared,
            given,
            message,
            request: asked.record(&response)?,
        };
        self.start_process(thread.clone(), attempt, start)?;
        self.threads.borrow_mut().insert(handle, thread);
        Ok(response)
    }
}

/// What a new spawn is told ahead of its task.
pub fn introduction(
    handle: &str,
    opening: String,
    copied: Option<&Copied>,
    handoff: &Handoff,
) -> String {
    let (first, last) = match copied {
        Some(copied) => (Some(copied.introduction(handle)), None),
        None => (None, handoff.introduction()),
    };
    let parts = first.into_iter().chain([opening]).chain(last);
    Vec::from_iter(parts).join("\n\n")
}
