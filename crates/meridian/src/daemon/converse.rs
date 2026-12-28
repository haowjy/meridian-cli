//! A message to a thread: into the open assignment of a running one, else as a new assignment that starts its CLI
//! again, or kept (`held.rs`). Every prompt is put together here, a new spawn's first one too.
//!
//! **A message to a closing CLI isn't accepted until the old CLI is gone.** So when the daemon is replaced meanwhile,
//! the client asks the next one again, environment included, and nothing is lost. One whose client leaves first is
//! dropped, with nothing journaled.

use super::deliver::LONGEST;
use super::held::HeldMessage;
use super::launch::{Profile, check_headless};
use super::process::Start;
use super::requests::{Asked, change_model, invalid, may_control, must_be_takeable};
use super::settings::{Project, cache_ttl_ms};
use super::state::{Fact, Message, ProcessEnd, Purpose, State};
use super::{Daemon, Shared};
use crate::config::schema::WakePolicy;
use crate::limits::{Caller, refused, with_configured};
use crate::wire::{Accepted, ClientResponse, HeldBack, HeldBecause, now_ms};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

/// What to give a thread.
pub struct Delivery {
    pub text: String,
    pub may_join: bool,
    /// Never hold it, and wake a cancelled thread too.
    pub wake: bool,
    /// The held message that `text` is taken from.
    pub held: Option<String>,
    pub env: Vec<(String, String)>,
    /// `spawn --continue`: it makes the caller the thread's parent. Absent for a message.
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
    /// `notice` is what the agent is told before it. If it begins a turn, it brings the held messages too.
    fn into_message(
        self,
        state: &State,
        id: String,
        asked: &Asked,
        is_note: bool,
        notice: Option<String>,
    ) -> Message {
        let caller = &asked.caller;
        let begins_turn = state.process.ended.is_some() || state.idle_since().is_some();
        let (mut carries, texts) = match begins_turn {
            true => {
                let room = LONGEST.saturating_sub(self.text.len());
                state.held.fitting(room, self.held.as_deref())
            }
            false => Default::default(),
        };
        let is_first = texts.is_empty();
        carries.extend(self.held);
        let mut notices: Vec<_> = notice.into_iter().chain(texts).collect();
        match is_note {
            true => notices.push(caller.introduction()),
            // Or it would read as part of the last one.
            false if !is_first => notices.push("[Meridian] And now, to you:".to_owned()),
            false => {}
        }
        let mut message = Message::new(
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
        );
        message.carries = carries;
        message
    }
}

/// What a new spawn begins with. A fork has an introduction.
pub fn first_message(
    id: String,
    caller: &Caller,
    prompt: String,
    introduction: Option<String>,
) -> Message {
    let is_owed = !caller.is_owner();
    Message::new(
        id,
        caller.key(),
        Purpose::Request,
        is_owed,
        prompt,
        introduction,
        true,
    )
}

impl Daemon {
    /// Each wait may change what there is to do: of two that find it ended, the second joins what the first woke.
    pub async fn converse(
        self: &Rc<Self>,
        asked: &mut Asked,
        handle: &str,
        mut delivery: Delivery,
    ) -> io::Result<ClientResponse> {
        let thread = self.thread(handle)?;
        if thread.borrow().state.is_chat() {
            return Err(invalid(format!(
                "{handle} is a person's chat, which takes no messages yet. They continue it with \
                 `meridian-next --continue {handle}`"
            )));
        }
        self.stays_there(&thread.borrow())?;
        let changed = thread.borrow().changed.clone();
        let mut readied: Option<Readied> = None;
        loop {
            let change = changed.notified();
            if let Some(id) = &delivery.held {
                delivery.text = held_for(&asked.caller, &thread.borrow().state, id)?;
            }
            if let Some(recipe) = thread.borrow().state.process.recipe() {
                must_be_takeable(recipe.harness, &delivery.text)?;
            }
            let (last, is_over, is_closing) = {
                let state = &thread.borrow().state;
                let process = &state.process;
                if process.cancelling || state.cancel.is_some() {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                let is_over = process.ended.is_some();
                (process.proc_num, is_over, state.is_closing(process))
            };
            if is_over {
                may_wake(asked, &thread.borrow().state, &delivery)?;
            }
            if !delivery.wake
                && (is_over || !is_closing)
                && let Some(because) = self.is_held_back(&thread)?
            {
                return self.hold(asked, &thread, delivery, because);
            }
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

    /// Whether what this caller sends to a running thread is only a note, for which no report is owed.
    fn is_note(&self, asked: &Asked, thread: &Shared) -> io::Result<bool> {
        let thread = thread.borrow();
        let is_note = !self.is_own(&asked.caller, &thread.handle)?;
        if !is_note {
            may_control(&asked.caller, &thread)?;
        }
        Ok(is_note)
    }

    /// Why a message to it is held now: only where the thread has nothing to do, so that the message would wake it.
    fn is_held_back(&self, thread: &Shared) -> io::Result<Option<HeldBecause>> {
        let config = self.project_of(thread)?.config;
        let thread = thread.borrow();
        let state = &thread.state;
        let is_over = state.process.ended.is_some();
        let Some(recipe) = state.process.recipe() else {
            return Ok(None);
        };
        if thread.behind || !is_over && state.idle_since().is_none() {
            return Ok(None);
        }
        let harness = recipe.harness.name();
        let idle = config.effective_config.idle_for(harness);
        let ttl_ms = cache_ttl_ms(Some(&config.effective_config), harness);
        let is_cold = state.cold_at(ttl_ms) <= now_ms();
        let is_small = |tokens: u64| tokens < idle.min_warm_tokens;
        let is_small = state.context_tokens().is_some_and(is_small);
        Ok(match idle.wake {
            WakePolicy::Always => None,
            WakePolicy::Never => (is_over || is_cold).then_some(HeldBecause::NeverWoken),
            WakePolicy::Warm => (is_cold && !is_small).then_some(HeldBecause::Cold),
        })
    }

    fn hold(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: Delivery,
        because: HeldBecause,
    ) -> io::Result<ClientResponse> {
        let is_note = self.is_note(asked, thread)?;
        let mut thread = thread.borrow_mut();
        let caller = &asked.caller;
        let introduction = match caller.key() {
            _ if caller.is_owner() => "[Meridian] Message from your user.".to_owned(),
            _ if is_note => caller.introduction(),
            key => format!("[Meridian] Message from {key}, whose spawn you are."),
        };
        let state = &thread.state;
        let refused = state.process.ended.is_some();
        let held = state.held.next_id();
        let response = ClientResponse::Held(HeldBack {
            handle: thread.handle.clone(),
            held: held.clone(),
            refused,
            because,
            context_tokens: state.context_tokens(),
        });
        let message = HeldMessage::new(held, caller.key(), introduction, delivery.text, !refused);
        thread.record_request(vec![Fact::MessageHeld(message)], asked.record(&response)?)?;
        Ok(response)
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
        let note = self.is_note(asked, thread)?;
        let conflicts = self.conflicts(handle);
        let mut thread = thread.borrow_mut();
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
        let message = delivery.into_message(&thread.state, id, asked, note, None);
        thread.record_request(vec![Fact::Message(message)], asked.record(&response)?)?;
        Ok(response)
    }

    async fn ready(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &Delivery,
    ) -> io::Result<Readied> {
        let after = thread.borrow().state.process.proc_num;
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
            if note && end.is_some_and(|end| end.cancelled) {
                return Err(refused(format!(
                    "{handle} was cancelled, and only the person or a session above it wakes it again"
                )));
            }
            let native_id = conversation(state)?.clone();
            let recipe = state.process.recipe().cloned();
            let mut recipe = recipe.ok_or_else(|| invalid("no recipe"))?;
            let granted = state.granted.as_ref().ok_or_else(|| invalid("no limits"))?;
            check_headless(config, recipe.harness)?;
            (recipe.cwd, recipe.limits) =
                caller.waking_limits(granted, &recipe.cwd, note, config.spawn.max_depth)?;
            recipe.resume = Some(native_id);
            recipe.follow_model(state.model.clone());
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
            message: delivery.into_message(
                &thread.borrow().state,
                attempt.2.clone(),
                asked,
                note,
                notice,
            ),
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

/// Whether an ended thread may be started again by this at all. Whether it is, is another question.
fn may_wake(asked: &Asked, state: &State, delivery: &Delivery) -> io::Result<()> {
    let handle = &state.handle;
    if asked.caller.machine.is_some() {
        return Err(invalid(format!(
            "{handle} has ended, and so far only its own machine goes on with it. There, by its name without the \
             machine's: meridian-next spawn --continue <handle> --prompt <text>. `spawn --machine` starts a new one \
             there from here"
        )));
    }
    let end = state.process.ended.as_ref();
    if end.is_some_and(|end| end.cancelled) && !delivery.wake {
        return Err(invalid(format!(
            "{handle} was cancelled, so a message wakes it only with --wake"
        )));
    }
    conversation(state).map(drop)
}

fn conversation(state: &State) -> io::Result<&String> {
    state.conversation().ok_or_else(|| {
        let handle = &state.handle;
        invalid(format!(
            "{handle} never got as far as a conversation, so there is nothing to continue"
        ))
    })
}

/// The text of a held message, for whoever sent it. The person may send another's too, which says whose it is.
fn held_for(caller: &Caller, state: &State, id: &str) -> io::Result<String> {
    let held = state.held.named(id);
    let held = held.filter(|it| caller.is_owner() || it.from == caller.key());
    let held = held.ok_or_else(|| {
        let handle = &state.handle;
        invalid(format!(
            "no message of yours is held for {handle} as {id}. It may have gone with another one meanwhile: \
             `meridian-next spawn show {handle}` lists those that are held"
        ))
    })?;
    Ok(match held.from == caller.key() {
        true => held.text.clone(),
        false => held.shown(),
    })
}
