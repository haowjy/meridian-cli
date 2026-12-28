//! A message to a thread: into the open assignment of a running one, else as a new assignment that starts its CLI
//! again. Every prompt after a spawn's first is put together here.
//!
//! **A message to a closing CLI isn't accepted until the old CLI is gone.** So when the daemon is replaced meanwhile,
//! the client asks the next one again, environment included, and nothing is lost. One whose client leaves first is
//! dropped, with nothing journaled.

use super::launch::{Profile, check_headless};
use super::process::Start;
use super::requests::{Asked, change_model, follow_model, invalid, may_control, must_be_takeable};
use super::settings::Project;
use super::state::{Fact, Message, ProcessEnd, Purpose};
use super::{Daemon, Shared};
use crate::limits::{refused, with_configured};
use crate::wire::{Accepted, ClientResponse};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

/// What to give a thread.
pub struct Delivery {
    pub text: String,
    pub may_join: bool,
    pub env: Vec<(String, String)>,
    /// `spawn --continue`: it makes the caller the thread's parent, and wakes a cancelled one. Absent for a
    /// message.
    pub takeover: Option<Takeover>,
}

/// What a continued spawn is started with instead of what it had.
pub struct Takeover {
    pub program: Option<PathBuf>,
    pub args: Vec<String>,
    pub model: Option<String>,
    pub work: Option<String>,
}

/// What takes a while to learn before an ended thread's CLI is started again.
struct Readied {
    /// The process that had ended by then.
    after: u32,
    /// Looked at again now: some may have ended since, and it is what the agent is told.
    leftovers: ProcessEnd,
    project: Project,
    profile: Option<Profile>,
}

impl Delivery {
    /// `notice` is what the agent is told before it.
    fn into_message(
        self,
        id: String,
        asked: &Asked,
        is_note: bool,
        notice: Option<String>,
    ) -> Message {
        let caller = &asked.caller;
        let notices = [notice, is_note.then(|| caller.introduction())];
        let notices: Vec<_> = notices.into_iter().flatten().collect();
        Message::new(
            id,
            caller.key(),
            match is_note {
                true => Purpose::Note,
                false => Purpose::Request,
            },
            !is_note && !caller.is_owner(),
            self.text,
            (!notices.is_empty()).then(|| notices.join("\n\n")),
            self.may_join,
        )
    }
}

impl Daemon {
    /// Each wait may change what there is to do: of two that find it ended, the second joins what the first woke.
    pub async fn converse(
        self: &Rc<Self>,
        asked: &mut Asked,
        handle: &str,
        delivery: Delivery,
    ) -> io::Result<ClientResponse> {
        let thread = self.thread(handle)?;
        if thread.borrow().state.is_chat() {
            return Err(invalid(format!(
                "{handle} is a person's chat, which takes no messages yet. They continue it with \
                 `meridian-next --continue {handle}`"
            )));
        }
        if let Some(recipe) = thread.borrow().state.process.recipe() {
            must_be_takeable(recipe.harness, &delivery.text)?;
        }
        self.stays_there(&thread.borrow())?;
        let changed = thread.borrow().changed.clone();
        let mut readied: Option<Readied> = None;
        loop {
            let change = changed.notified();
            let (last, is_over, is_closing) = {
                let state = &thread.borrow().state;
                let process = &state.process;
                if process.cancelling || state.cancel.is_some() {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                let is_over = process.ended.is_some();
                (process.proc_num, is_over, state.is_closing(process))
            };
            if !is_over && !is_closing {
                return self.join_open(asked, &thread, delivery);
            }
            if !is_over {
                change.await;
            } else if let Some(readied) = readied.take().filter(|it| it.after == last) {
                return self.wake(asked, thread, delivery, readied);
            } else {
                readied = Some(self.ready(asked, &thread, &delivery).await?);
            }
            self.identify_again(asked)?;
            if let Some(answer) = self.repeated(asked)? {
                return Ok(answer);
            }
        }
    }

    fn join_open(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: Delivery,
    ) -> io::Result<ClientResponse> {
        let handle = &thread.borrow().handle.clone();
        if delivery.takeover.is_some() {
            return Err(invalid(format!("{handle} is running; send it a message")));
        }
        let note = !self.is_own(&asked.caller, handle)?;
        let conflicts = self.conflicts(handle);
        let mut thread = thread.borrow_mut();
        if !note {
            may_control(&asked.caller, &thread)?;
        }
        if let Some(other) = conflicts.first() {
            return Err(invalid(format!(
                "{handle} is open in two programs at once, its own and the chat that began as {other}, so it takes no \
                 messages until one of them ends"
            )));
        }
        let id = thread.state.next_id();
        let assignment = thread.state.open_assignment().map(|it| it.id.clone());
        let response = ClientResponse::Accepted(Accepted {
            handle: handle.to_owned(),
            message: id.clone(),
            assignment: assignment.unwrap_or_default(),
            joined: true,
            note,
            warnings: Vec::new(),
        });
        let message = delivery.into_message(id, asked, note, None);
        thread.record_request(vec![Fact::Message(message)], asked.record(&response)?)?;
        Ok(response)
    }

    async fn ready(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &Delivery,
    ) -> io::Result<Readied> {
        let (handle, after) = {
            let thread = thread.borrow();
            (thread.handle.clone(), thread.state.process.proc_num)
        };
        if asked.caller.machine.is_some() {
            return Err(invalid(format!(
                "{handle} has ended, and so far only its own machine goes on with it. There, by its name without the \
                 machine's: meridian-next spawn --continue <handle> --prompt <text>. `spawn --machine` starts a new one \
                 there from here"
            )));
        }
        let leftovers = self.leftovers(thread).await?;
        let model = delivery.takeover.as_ref();
        let model = model.and_then(|it| it.model.as_deref());
        let project = self.project_of(thread)?;
        let project = project.with_variables(&asked.caller, &delivery.env)?;
        let profile = self.profile_again(thread, &project, model, &delivery.env);
        Ok(Readied {
            after,
            leftovers,
            profile: profile.await?,
            project,
        })
    }

    /// Start an ended thread's CLI again.
    fn wake(
        self: &Rc<Self>,
        asked: &Asked,
        thread: Shared,
        mut delivery: Delivery,
        Readied {
            leftovers,
            project,
            profile,
            ..
        }: Readied,
    ) -> io::Result<ClientResponse> {
        self.takes_new_work()?;
        let takeover = delivery.takeover.take();
        let is_takeover = takeover.is_some();
        let caller = &asked.caller;
        let handle = &thread.borrow().handle.clone();
        self.must_be_free(handle)?;
        let note = !is_takeover && !self.is_own(caller, handle)?;
        let config = &project.config.effective_config;
        let mut recipe = {
            let thread = thread.borrow();
            let state = &thread.state;
            if is_takeover && !caller.is_owner() && self.is_below(&caller.key(), handle)? {
                return Err(refused(format!("{handle} is above this session")));
            }
            let end = state.process.ended.as_ref();
            if end.is_some_and(|end| end.cancelled) && !is_takeover {
                return Err(invalid(format!(
                    "{handle} was cancelled; `spawn --continue {handle}` wakes it"
                )));
            }
            let native_id = state.conversation().cloned().ok_or_else(|| {
                invalid(format!(
                    "{handle} never got as far as a conversation, so there is nothing to continue"
                ))
            })?;
            let recipe = state.process.recipe().cloned();
            let mut recipe = recipe.ok_or_else(|| invalid("no recipe"))?;
            let granted = state.granted.as_ref().ok_or_else(|| invalid("no limits"))?;
            check_headless(config, recipe.harness)?;
            (recipe.cwd, recipe.limits) =
                caller.waking_limits(granted, &recipe.cwd, note, config.spawn.max_depth)?;
            recipe.resume = Some(native_id);
            follow_model(&mut recipe, state.model.clone());
            recipe
        };
        let mut facts = Vec::new();
        let mut model = None;
        if let Some(changes) = takeover {
            let parent = caller.parent_name();
            facts.push(Fact::ThreadAdopted { parent });
            if changes.work.is_some() {
                let work = self.work_of(asked, changes.work)?;
                facts.push(Fact::WorkChanged { work });
            }
            recipe.program = changes.program.or(recipe.program);
            model = changes.model;
            if !changes.args.is_empty() {
                recipe.args = changes.args;
            }
        }
        let warnings = profile.as_ref().map(Profile::warnings).unwrap_or_default();
        change_model(&mut recipe, model, profile, &thread.borrow())?;
        let attempt = self.next_attempt(&thread);
        let response = ClientResponse::Accepted(Accepted {
            handle: handle.to_owned(),
            message: attempt.2.clone(),
            assignment: attempt.2.clone(),
            joined: false,
            note,
            warnings,
        });
        let env = std::mem::take(&mut delivery.env);
        let notice = thread.borrow().notice(&leftovers)?;
        let start = Start {
            facts,
            recipe,
            message: delivery.into_message(attempt.2.clone(), asked, note, notice),
            request: asked.record(&response)?,
            env: with_configured(env, project.env_for(caller)),
        };
        let over = {
            let thread = thread.borrow();
            let last = thread.state.assignments.last();
            let last = last.filter(|it| it.report_to().is_some());
            last.map(|it| it.id.clone())
        };
        if let Some(over) = over {
            let state = self.describe(&thread, Some(&over))?;
            thread.borrow().leave_behind(&state)?;
        }
        self.start_process(thread, attempt, start)?;
        Ok(response)
    }
}
