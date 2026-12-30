//! A message to a thread: into the open assignment of a running one, else as a new assignment that starts its CLI
//! again, or kept for the chat that shows it (`chats.rs`), or refused and kept (`held.rs`). Every prompt is put
//! together here, a new spawn's first one too.
//!
//! **A message to a closing CLI isn't accepted until the old CLI is gone.** So when the daemon is replaced meanwhile,
//! the client asks the next one again, environment included, and nothing is lost. One whose client leaves first is
//! dropped, with nothing journaled.

use super::clearance::{Before, Cleared, Launching, Seen};
use super::deliver::{LONGEST, MOST_IN_CHAT};
use super::environment::Environment;
use super::held::HeldMessage;
use super::instructions::price;
use super::launch::{Profile, Texts, check_headless};
use super::openings::Opening;
use super::process::Start;
use super::requests::{Asked, Reader, change_model, invalid, may_control, must_be_takeable};
use super::settings::Project;
use super::state::{Fact, Message, ProcessEnd, Purpose, Recipe, State};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::{Audience, Caller, refused};
use crate::wire::{Accepted, ClientResponse, HeldBack, HeldBecause, HeldUp, now_ms, utc};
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
    pub env: Environment,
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
    env: Vec<(String, String)>,
}

/// What becomes of a message, by how its thread stands ([`Daemon::receives`]).
enum Receives {
    /// It is kept for the chat that shows the thread, which gets it by itself.
    InChat(HeldBecause),
    /// It isn't sent. Only its text is kept.
    Refuses(HeldBecause),
    /// It goes into the open assignment.
    Joins,
    /// Its CLI is started again.
    Wakes,
    /// Its CLI is about to be gone. Until then nobody can say.
    Closes,
}

impl Delivery {
    /// `notice` is what the agent is told before it.
    fn message(&self, id: String, asked: &Asked, is_note: bool, notice: Option<String>) -> Message {
        let caller = &asked.caller;
        let mut notices = Vec::from_iter(notice);
        notices.extend(is_note.then(|| caller.introduction()));
        let mut message = Message::new(
            id,
            caller.key(),
            match is_note {
                true => Purpose::Note,
                false => Purpose::Request,
            },
            !is_note && !caller.is_owner(),
            self.text.clone(),
            (!notices.is_empty()).then(|| notices.join("\n\n")),
            self.may_join,
        );
        message.text_is_held = self.held.is_some();
        message.carries.extend(self.held.clone());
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
        self.stays_there(&thread.borrow(), |there| {
            format!("spawn --continue {there} --prompt <text>")
        })?;
        let changed = thread.borrow().changed.clone();
        let answered = |answer: io::Result<_>| answer.map(Seen::Answer);
        let mut readied: Option<Rc<Readied>> = None;
        let look = async |asked: &mut Asked| {
            loop {
                let change = changed.notified();
                match self.receives(asked, &thread, &mut delivery)? {
                    Receives::InChat(because) => {
                        let kept = self.keep(asked, &thread, &delivery, because, false);
                        return answered(kept);
                    }
                    Receives::Refuses(because) => {
                        let kept = self.keep(asked, &thread, &delivery, because, true);
                        return answered(kept);
                    }
                    Receives::Joins => return answered(self.join_open(asked, &thread, &delivery)),
                    Receives::Closes => change.await,
                    Receives::Wakes => {
                        let last = thread.borrow().state.process.proc_num;
                        let ready = readied.as_ref().filter(|it| it.after == last);
                        let takeover = delivery.takeover.as_ref();
                        if let Some(ready) = ready {
                            let (project, profile) = (&ready.project, ready.profile.as_ref());
                            let (recipe, note) =
                                self.woken(asked, &thread, takeover, project, profile)?;
                            let before = Before::Thread {
                                state: &thread.borrow().state,
                                is_taken_over: takeover.is_some(),
                            };
                            let caller = &asked.caller;
                            let launching =
                                Launching::new(recipe, &before, project, caller, &ready.env);
                            return Ok(Seen::Launch(launching, (ready.clone(), note)));
                        }
                        // A login shell and Mars run only for what isn't refused already. A variable only ever narrows what it goes by.
                        let project = self.project_of(&thread)?;
                        self.woken(asked, &thread, takeover, &project, None)?;
                        let ready = self.ready(asked, &thread, &delivery, project).await?;
                        readied = Some(Rc::new(ready));
                    }
                }
                self.identify_again(asked)?;
                if let Some(answer) = self.repeated(asked)? {
                    return Ok(Seen::Answer(answer));
                }
            }
        };
        match self.clear(asked, look).await? {
            Seen::Answer(answer) => Ok(answer),
            Seen::Launch(cleared, (ready, note)) => {
                self.wake(asked, thread, delivery, &ready, cleared, note)
            }
        }
    }

    /// What becomes of a message now. **Nothing else decides that**, and whatever isn't one of these is an error. For a spawn
    /// `delivery` comes to have the text that it is to be given.
    fn receives(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &mut Delivery,
    ) -> io::Result<Receives> {
        let handle = &thread.borrow().handle.clone();
        // A spawn's conversation may be opened in one at any time.
        if self.shown_in(handle).is_some() {
            return self.chat_receives(thread, delivery);
        }
        let borrowed = thread.borrow();
        let state = &borrowed.state;
        let process = &state.process;
        if state.is_chat() {
            return Err(invalid(format!(
                "{handle} is a person's chat, and isn't open now. They continue it with `{} --continue {handle}`",
                Audience::Person.program()
            )));
        }
        if let Some(id) = &delivery.held {
            delivery.text = held_for(&asked.caller, state, id)?;
        }
        if let Some(recipe) = process.recipe() {
            must_be_takeable(recipe.harness, &delivery.text)?;
        }
        if process.cancelling || state.cancel.is_some() {
            return Err(invalid(format!("{handle} is being cancelled")));
        }
        let is_over = process.ended.is_some();
        if is_over {
            self.may_wake(asked, &borrowed, delivery)?;
            if self.is_out_of_reach(&asked.caller, &borrowed)? {
                return match &delivery.held {
                    None => Ok(Receives::Refuses(HeldBecause::WiderLimits)),
                    Some(id) => Err(refused(format!(
                        "{handle} may do more than this session, which is held to a sandbox, so only its user can wake it. {id} \
                         stays as it is"
                    ))),
                };
            }
        }
        let opening = Opening::of_spawn(state).map(|it| it.kind);
        if !delivery.wake
            && (is_over || opening.is_some())
            && let Some(because) = self.holds_back(thread, opening)?
        {
            return Ok(Receives::Refuses(because));
        }
        Ok(match is_over {
            true => Receives::Wakes,
            false if state.is_closing(process) => Receives::Closes,
            false => Receives::Joins,
        })
    }

    /// The same where a chat has it on its screen, which gets it at its next opening.
    fn chat_receives(&self, thread: &Shared, delivery: &Delivery) -> io::Result<Receives> {
        let handle = &thread.borrow().handle.clone();
        if delivery.takeover.is_some() {
            self.must_be_free(handle)?;
        }
        let held_up = self.held_up(&thread.borrow());
        if held_up == Some(HeldUp::OpenTwice) {
            return Err(self.is_open_twice(handle));
        }
        let waits_for_person = held_up.is_some_and(HeldUp::is_for_a_prompt);
        if let Some(id) = &delivery.held
            && waits_for_person
            && thread.borrow().state.held.is_waiting(id)
        {
            return Err(invalid(format!(
                "{handle} is idle, and only its person's next prompt starts a turn there. {id} goes along with that, and \
                 stays as it is"
            )));
        }
        Ok(Receives::InChat(match self.chats.opening(handle) {
            _ if matches!(held_up, Some(HeldUp::NoClient | HeldUp::NotWithThisCli)) => {
                HeldBecause::NoClient
            }
            _ if waits_for_person => HeldBecause::WaitsForPerson,
            Some(opening) if !delivery.wake => {
                let holds_back = self.holds_back(thread, Some(opening.kind))?;
                holds_back.unwrap_or(HeldBecause::InChat)
            }
            _ => HeldBecause::InChat,
        }))
    }

    /// Whether an ended thread may be started again by this at all.
    fn may_wake(&self, asked: &Asked, thread: &Thread, delivery: &Delivery) -> io::Result<()> {
        let (handle, state, caller) = (&thread.handle, &thread.state, &asked.caller);
        if caller.machine.is_some() {
            return Err(invalid(format!(
                "{handle} has ended, and so far only its own machine goes on with it. There, by its name without the \
                 machine's: {} spawn --continue <handle> --prompt <text>. `spawn --machine` starts a new one there from \
                 here",
                Audience::Person.program()
            )));
        }
        let end = state.process.ended.as_ref();
        if end.is_some_and(|end| end.cancelled) {
            if !delivery.wake {
                return Err(invalid(format!(
                    "{handle} was cancelled, so a message wakes it only with --wake"
                )));
            }
            if delivery.takeover.is_none() && !self.is_own(caller, handle)? {
                return Err(refused(format!(
                    "{handle} was cancelled, and only the person or a session above it wakes it again"
                )));
            }
        }
        conversation(state).map(drop)
    }

    /// Whether what this caller sends to an ended thread is a note that may not wake it.
    pub fn is_out_of_reach(&self, caller: &Caller, thread: &Thread) -> io::Result<bool> {
        let granted = thread.state.granted.as_ref();
        let is_too_wide = granted.is_some_and(|it| !caller.may_rouse(it));
        Ok(is_too_wide && !self.is_own(caller, &thread.handle)?)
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

    /// The text stays with the thread: for the chat that shows it, or, if it is `refused`, until its sender asks for it by its ID.
    fn keep(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &Delivery,
        because: HeldBecause,
        refused: bool,
    ) -> io::Result<ClientResponse> {
        let handle = &thread.borrow().handle.clone();
        let id = thread.borrow().state.held.next_id();
        let mut message = match &delivery.held {
            // As it was sent, whoever has it sent now.
            Some(held) => {
                let state = &thread.borrow().state;
                let kept = kept_for(&asked.caller, state, held)?;
                let (from, introduction) = (kept.from.clone(), kept.introduction.clone());
                HeldMessage::new(id, from, introduction, kept.text.clone(), !refused)
            }
            None => {
                let introduction = self.introduction(asked, thread)?;
                let text = delivery.text.clone();
                HeldMessage::new(id, asked.caller.key(), introduction, text, !refused)
            }
        };
        (message.at_once, message.instead_of) = (delivery.wake, delivery.held.clone());
        if self.shown_in(handle).is_some() {
            if message.shown().len() > MOST_IN_CHAT {
                return Err(invalid(format!(
                    "too long for a chat ({} of {} KiB). Write it to a file and send the path",
                    message.text.len().div_ceil(1 << 10),
                    LONGEST >> 10
                )));
            }
            if let Some(recipe) = thread.borrow().state.process.recipe() {
                must_be_takeable(recipe.harness, &message.text)?;
            }
        }
        let mut thread = thread.borrow_mut();
        let held = &thread.state.held;
        let expires_ms = held.expires_ms(message.instead_of.as_deref(), now_ms());
        let response = ClientResponse::Held(HeldBack {
            handle: handle.clone(),
            held: message.id.clone(),
            refused,
            because,
            expires_at: (!refused).then(|| utc(expires_ms)),
            context_tokens: thread.state.context_tokens(),
        });
        thread.record_request(vec![Fact::MessageHeld(message)], asked.record(&response)?)?;
        drop(thread);
        self.follow_up();
        Ok(response)
    }

    fn introduction(&self, asked: &Asked, thread: &Shared) -> io::Result<String> {
        let is_note = self.is_note(asked, thread)?;
        let caller = &asked.caller;
        Ok(match caller.key() {
            _ if caller.is_owner() => "[Meridian] Message from your user.".to_owned(),
            _ if is_note => caller.introduction(),
            key => format!("[Meridian] Message from {key}, whose spawn you are."),
        })
    }

    fn is_open_twice(&self, handle: &str) -> io::Error {
        let mut open_in = self.open_in(handle);
        open_in.retain(|it| it != handle);
        let others = match open_in.is_empty() {
            true => String::new(),
            false => format!(", also in the chat that began as {}", open_in.join(" and ")),
        };
        invalid(format!(
            "{handle} is open in two programs at once{others}, so it takes no messages until one of them ends"
        ))
    }

    fn join_open(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &Delivery,
    ) -> io::Result<ClientResponse> {
        let handle = &thread.borrow().handle.clone();
        if delivery.takeover.is_some() {
            return Err(invalid(format!("{handle} is running; send it a message")));
        }
        let note = self.is_note(asked, thread)?;
        let mut thread = thread.borrow_mut();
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
        let message = delivery.message(id, asked, note, None);
        thread.record_request(vec![Fact::Message(message)], asked.record(&response)?)?;
        Ok(response)
    }

    async fn ready(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &Delivery,
        project: Project,
    ) -> io::Result<Readied> {
        let after = thread.borrow().state.process.proc_num;
        let leftovers = self.leftovers(thread).await?;
        let model = delivery.takeover.as_ref();
        let model = model.and_then(|it| it.model.as_deref());
        let env = delivery.env.read().await?;
        let project = project.with_variables(&asked.caller, &env)?;
        let profile = self.profile_again(thread, &project, model, &env);
        let profile = profile.await?;
        Ok(Readied {
            after,
            leftovers,
            profile,
            project,
            env,
        })
    }

    /// What an ended thread goes on by when this caller wakes it, if it may, and whether that is only for a note.
    fn woken(
        &self,
        asked: &Asked,
        thread: &Shared,
        takeover: Option<&Takeover>,
        project: &Project,
        profile: Option<&Profile>,
    ) -> io::Result<((Recipe, Texts), bool)> {
        let is_takeover = takeover.is_some();
        self.takes_new_work()?;
        let caller = &asked.caller;
        let handle = &thread.borrow().handle.clone();
        self.must_be_free(handle)?;
        let note = !is_takeover && !self.is_own(caller, handle)?;
        let config = &project.config.effective_config;
        let mut texts = Texts::default();
        let recipe = {
            let thread = thread.borrow();
            let state = &thread.state;
            if is_takeover && !caller.is_owner() && self.is_below(&caller.key(), handle)? {
                return Err(refused(format!("{handle} is above this session")));
            }
            let native_id = conversation(state)?.clone();
            let recipe = state.process.recipe().cloned();
            let mut recipe = recipe.ok_or_else(|| invalid("no recipe"))?;
            let granted = state.granted.as_ref().ok_or_else(|| invalid("no limits"))?;
            check_headless(config, recipe.harness)?;
            recipe.limits =
                caller.waking_limits(granted, &recipe.places, note, config.spawn.max_depth)?;
            recipe.resume = Some(native_id);
            if let Some(changes) = takeover {
                recipe.program = changes.program.clone().or(recipe.program);
                if !changes.args.is_empty() {
                    recipe.args = changes.args.clone();
                }
            }
            let model = takeover.and_then(|it| it.model.as_deref());
            change_model(&mut recipe, model, profile, &mut texts);
            recipe
        };
        Ok(((recipe, texts), note))
    }

    /// Start an ended thread's CLI again.
    fn wake(
        self: &Rc<Self>,
        asked: &Asked,
        thread: Shared,
        mut delivery: Delivery,
        ready: &Readied,
        Cleared {
            launch,
            warnings: more,
        }: Cleared,
        note: bool,
    ) -> io::Result<ClientResponse> {
        let takeover = delivery.takeover.take();
        let caller = &asked.caller;
        let handle = &thread.borrow().handle.clone();
        let mut facts = Vec::new();
        if let Some(changes) = takeover {
            let parent = caller.parent_name();
            facts.push(Fact::ThreadAdopted { parent });
            if changes.work.is_some() {
                let work = self.work_of(asked, changes.work)?;
                facts.push(Fact::WorkChanged { work });
            }
        }
        let mut warnings = ready
            .profile
            .as_ref()
            .map(Profile::warnings)
            .unwrap_or_default();
        let is_renewed = launch.instructions_changed;
        warnings.extend(price(
            &thread.borrow().state,
            launch.recipe(),
            &ready.project,
            is_renewed,
        ));
        warnings.extend(more);
        let attempt = self.next_attempt(&thread);
        let response = ClientResponse::Accepted(Accepted {
            handle: handle.to_owned(),
            message: attempt.2.clone(),
            assignment: attempt.2.clone(),
            joined: false,
            note,
            warnings,
        });
        let notice = thread.borrow().notice(&ready.leftovers)?;
        let start = Start {
            facts,
            launch,
            message: delivery.message(attempt.2.clone(), asked, note, notice),
            request: asked.record(&response)?,
        };
        let over = {
            let thread = thread.borrow();
            let last = thread.state.assignments.last();
            let last = last.filter(|it| it.report_to().is_some());
            last.map(|it| it.id.clone())
        };
        if let Some(over) = over {
            let mut state = self.describe(&thread, Some(&over), Reader::Asker)?;
            // The others are still kept, and shown with what comes now.
            state.held.retain(|it| it.may_have_arrived);
            thread.borrow().leave_behind(&state)?;
        }
        self.start_process(thread, attempt, start)?;
        Ok(response)
    }
}

pub fn conversation(state: &State) -> io::Result<&String> {
    state.conversation().ok_or_else(|| {
        let handle = &state.handle;
        invalid(format!(
            "{handle} never got as far as a conversation, so there is nothing to continue"
        ))
    })
}

/// The text of a held message, which says whose it is when the person sends another's.
fn held_for(caller: &Caller, state: &State, id: &str) -> io::Result<String> {
    let held = kept_for(caller, state, id)?;
    Ok(match held.from == caller.key() {
        true => held.text.clone(),
        false => held.shown(),
    })
}

/// Only for whoever sent it, and the person.
fn kept_for<'a>(caller: &Caller, state: &'a State, id: &str) -> io::Result<&'a HeldMessage> {
    let held = state.held.named(id);
    let held = held.filter(|it| caller.is_owner() || it.from == caller.key());
    held.ok_or_else(|| {
        let handle = &state.handle;
        invalid(format!(
            "no message of yours is held for {handle} as {id}. It may have gone with another one meanwhile: \
             `{} spawn show {handle}` lists those that are held",
            caller.program()
        ))
    })
}
