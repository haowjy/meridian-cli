//! A message to a thread: into the open assignment of a running one, else as a new assignment that starts its CLI
//! again, or kept for the chat that shows it (`chats.rs`), or refused and kept (`held.rs`). Every prompt is put
//! together here, a new spawn's first one too.
//!
//! **A message to a closing CLI isn't accepted until the old CLI is gone.** So when the daemon is replaced meanwhile,
//! the client asks the next one again, environment included, and nothing is lost. One whose client leaves first is
//! dropped, with nothing journaled.

use super::briefing::{self, Given};
use super::clearance::{Before, Cleared};
use super::control::may_control;
use super::deliver::{LONGEST, MOST_IN_CHAT};
use super::describe::Reader;
use super::environment::Environment;
use super::held::HeldMessage;
use super::launch::{Profile, ResumeAs, Texts, must_be_takeable, price};
use super::openings::{Opening, OpeningKind};
use super::process::Start;
use super::requests::{Asked, invalid};
use super::settings::Project;
use super::state::{Fact, Message, ProcessEnd, Purpose, Recipe, State};
use super::successors::{NOT_RUNNING, Wanted};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::{Audience, Caller, refused};
use crate::wire::{
    Accepted, ClientResponse, HeldBack, HeldBecause, HeldUp, LaunchOptions, Refusal, Successor,
    WouldStart, now_ms, utc, why_and_how,
};
use meridian_engine::LaunchMode;
use std::io;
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
    /// Absent for a message, and from when it is known that the thread gets this as one.
    pub takeover: Option<Takeover>,
}

/// `spawn --continue`: it makes the caller the parent of an ended thread. A running one gets its prompt as a message.
pub struct Takeover {
    pub options: LaunchOptions,
    pub work: Option<String>,
    pub dry_run: bool,
}

impl Takeover {
    /// For one that runs or is shown in a chat, if nothing was asked for that only a start could bring.
    fn must_be_a_message(&self, handle: &str, in_chat: bool) -> io::Result<()> {
        self.options.check_continue("spawn").map_err(invalid)?;
        let LaunchOptions {
            program,
            args,
            model,
            effort,
            approval,
            ..
        } = &self.options;
        let given = [
            ("--model", model.is_some()),
            ("--effort", effort.is_some()),
            ("--approval", approval.is_some()),
            ("--program", program.is_some()),
            ("--arg", !args.is_empty()),
            ("--work", self.work.is_some()),
        ];
        let given: Vec<_> = given.iter().filter(|it| it.1).map(|it| it.0).collect();
        if !given.is_empty() {
            let reason = match in_chat {
                true => format!(
                    "{handle} is shown in a chat, which can't be given {}. Without that it is held for the chat",
                    given.join(", ")
                ),
                false => format!(
                    "{handle} is running, and a running program can't be given {}. Without that it gets the prompt as a message",
                    given.join(", ")
                ),
            };
            return Err(invalid(reason));
        }
        match self.dry_run {
            true => Err(invalid(match in_chat {
                true => format!(
                    "{handle} is shown in a chat, so nothing would start: it would be held for the chat"
                ),
                false => format!(
                    "{handle} is running, so nothing would start: it would get the prompt as a message"
                ),
            })),
            false => Ok(()),
        }
    }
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

/// See [`Daemon::wakes_with`].
struct Woken {
    cleared: Cleared,
    given: Given,
    facts: Vec<Fact>,
    work: Option<String>,
    /// What the agent is told before the message.
    notice: Option<String>,
    warnings: Vec<String>,
}

/// What becomes of a message, by how its thread stands ([`Daemon::receives`]).
enum Receives {
    /// It is kept for the chat that shows the thread, which gets it by itself. A cold one gets it with its person's prompt.
    InChat { because: HeldBecause, is_cold: bool },
    /// It isn't sent. Only its text is kept, and its sender is told who carries the work on.
    Refuses(HeldBecause, Vec<Successor>),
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

/// Why a text stays with a thread.
enum Kept {
    ForChat {
        is_cold: bool,
    },
    /// With those who carry the work on.
    Refused(Vec<Successor>),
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
        self.must_not_run_in_python(&thread).await?;
        let changed = thread.borrow().changed.clone();
        let mut readied: Option<Readied> = None;
        loop {
            let change = changed.notified();
            let receives = self.receives(asked, &thread, &mut delivery)?;
            if !matches!(receives, Receives::Wakes | Receives::Closes)
                && let Some(takeover) = delivery.takeover.take()
            {
                let in_chat = matches!(receives, Receives::InChat { .. });
                takeover.must_be_a_message(handle, in_chat)?;
            }
            match receives {
                Receives::InChat { because, is_cold } => {
                    let kept = Kept::ForChat { is_cold };
                    return self.keep(asked, &thread, &delivery, because, kept);
                }
                Receives::Refuses(because, successors) => {
                    let kept = Kept::Refused(successors);
                    return self.keep(asked, &thread, &delivery, because, kept);
                }
                Receives::Joins => return self.join_open(asked, &thread, &delivery),
                Receives::Closes => change.await,
                Receives::Wakes => {
                    let last = thread.borrow().state.process.proc_num;
                    let takeover = delivery.takeover.as_ref().map(|it| &it.options);
                    if let Some(ready) = readied.as_ref().filter(|it| it.after == last) {
                        let (project, profile) = (&ready.project, ready.profile.as_ref());
                        let (recipe, note) =
                            self.woken(asked, &thread, takeover, project, profile)?;
                        let before = Before::of(&thread.borrow());
                        let cleared =
                            self.clear(asked, recipe, Some(&before), project, &ready.env)?;
                        let woken = self.wakes_with(asked, &thread, &delivery, ready, cleared)?;
                        return match &delivery.takeover {
                            Some(it) if it.dry_run => {
                                self.would_wake(&thread, delivery.text, ready, woken).await
                            }
                            _ => self.wake(asked, thread, delivery, woken, note),
                        };
                    }
                    // A login shell and Mars run only for what isn't refused already. A variable only ever narrows what it goes by.
                    let project = self.project_of(&thread)?;
                    self.woken(asked, &thread, takeover, &project, None)?;
                    readied = Some(self.ready(asked, &thread, &delivery, project).await?);
                }
            }
            self.identify_again(asked)?;
            if let Some(answer) = self.repeated(asked)? {
                return Ok(answer);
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
            return self.chat_receives(asked, thread, delivery);
        }
        let borrowed = thread.borrow();
        let state = &borrowed.state;
        let process = &state.process;
        let there = self.left_there(&borrowed, |there| {
            format!("spawn --continue {there} --prompt <text>")
        });
        if let Some((why, how)) = there {
            return Err(self.not_running(asked, &borrowed, delivery, why, how));
        }
        if state.is_chat() {
            state.recipe_to_go_on()?;
            if state.native_id.is_none()
                && let Some(shown) = process.shown.as_ref().map(|it| &it.thread)
            {
                let program = asked.caller.program();
                let instead = format!("`{program} message {shown} <text>` goes there");
                return Err(only_showed(handle, shown, &instead));
            }
            let why = format!("{handle} is a person's chat, and isn't open now");
            let person = Audience::Person.program();
            // Whoever asks from elsewhere is given the name with the machine's before it, which is none there.
            let how = match asked.caller.machine {
                None => format!("They continue it with `{person} --continue {handle}`"),
                Some(_) => format!(
                    "They continue it there with `{person} --continue <handle>`, by its name without the machine's"
                ),
            };
            return Err(self.not_running(asked, &borrowed, delivery, why, Some(how)));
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
        let refuses = |because| {
            let wanted = match is_over {
                true => Wanted::LastToo,
                false => Wanted::Live,
            };
            let successors = self.successors(&asked.caller, &borrowed, wanted);
            Ok(Receives::Refuses(because, successors))
        };
        if is_over {
            self.may_wake(asked, &borrowed, delivery)?;
        }
        let opening = Opening::of_spawn(state).map(|it| it.kind);
        if !delivery.wake
            && (is_over || opening.is_some())
            && let Some(because) = self.holds_back(thread, opening)?
        {
            return refuses(because);
        }
        Ok(match is_over {
            true => Receives::Wakes,
            false if state.is_closing(process) => Receives::Closes,
            false => Receives::Joins,
        })
    }

    /// The same where a chat has it on its screen, which gets it at its next opening.
    ///
    /// **While it is cold and somebody carries its work on, it gets nothing by itself**: its person may have left it for good, and
    /// the message would wait there for days. A fork is no such one, as it was told that the work stays here.
    fn chat_receives(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &Delivery,
    ) -> io::Result<Receives> {
        let handle = &thread.borrow().handle.clone();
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
        let opening = self.chats.opening(handle, false).map(|it| it.kind);
        // Its person's next prompt opens it, and nothing works there either.
        let rests = opening.or(waits_for_person.then_some(OpeningKind::Idle { since_ms: 0 }));
        let holds_back = match rests.filter(|_| !delivery.wake) {
            Some(rests) => self.holds_back(thread, Some(rests))?,
            None => None,
        };
        if let Some(because) = holds_back {
            let caller = &asked.caller;
            let successors = self.successors(caller, &thread.borrow(), Wanted::InsteadOfChat);
            if !successors.is_empty() {
                return Ok(Receives::Refuses(because, successors));
            }
        }
        let is_cold = holds_back.is_some();
        let because = match holds_back {
            _ if matches!(held_up, Some(HeldUp::NoClient | HeldUp::NotWithThisCli)) => {
                HeldBecause::NoClient
            }
            _ if waits_for_person => HeldBecause::WaitsForPerson,
            because => because.unwrap_or(HeldBecause::InChat),
        };
        Ok(Receives::InChat { because, is_cold })
    }

    /// It has ended, or isn't open, and this message doesn't change that. `how` says what else goes on with it.
    fn not_running(
        &self,
        asked: &Asked,
        thread: &Thread,
        delivery: &Delivery,
        why: String,
        how: Option<String>,
    ) -> io::Error {
        if delivery.takeover.is_some() {
            return invalid(why_and_how(&why, how.as_deref()));
        }
        let successors = self.successors(&asked.caller, thread, Wanted::LastToo);
        io::Error::other(Refusal {
            how,
            successors,
            ..Refusal::new(NOT_RUNNING, why)
        })
    }

    /// Whether an ended thread may be started again by this at all.
    fn may_wake(&self, asked: &Asked, thread: &Thread, delivery: &Delivery) -> io::Result<()> {
        let (handle, state, caller) = (&thread.handle, &thread.state, &asked.caller);
        if caller.machine.is_some() {
            let why =
                format!("{handle} has ended, and so far only its own machine goes on with it");
            let how = format!(
                "There, by its name without the machine's: {} spawn --continue <handle> --prompt <text>. \
                 `spawn --machine` starts a new one there from here",
                Audience::Person.program()
            );
            return Err(self.not_running(asked, thread, delivery, why, Some(how)));
        }
        let end = state.process.ended.as_ref();
        if end.is_some_and(|end| end.cancelled) {
            if !delivery.wake {
                let why = format!("{handle} was cancelled");
                let how = "A message wakes it only with --wake".to_owned();
                return Err(self.not_running(asked, thread, delivery, why, Some(how)));
            }
            if delivery.takeover.is_none() && !self.is_own(caller, handle)? {
                return Err(refused(format!(
                    "{handle} was cancelled, and only the person or a session above it wakes it again"
                )));
            }
        }
        state.recipe_to_go_on()?;
        conversation(state).map(drop)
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
        kept: Kept,
    ) -> io::Result<ClientResponse> {
        let (refused, is_cold, successors) = match kept {
            Kept::ForChat { is_cold } => (false, is_cold, Vec::new()),
            Kept::Refused(successors) => (true, because == HeldBecause::Cold, successors),
        };
        let handle = &thread.borrow().handle.clone();
        let id = thread.borrow().state.held.next_id();
        let mut message = match &delivery.held {
            // As it was sent, whoever has it sent now.
            Some(held) => {
                let state = &thread.borrow().state;
                let kept = kept_for(&asked.caller, state, held)?;
                let (from, introduction) = (kept.from.clone(), kept.introduction.clone());
                let text = kept.text.clone();
                let mut message = HeldMessage::new(id, from, introduction, text, !refused);
                message.first = kept.first;
                message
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
            is_cold,
            successors,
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
            successors: Vec::new(),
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
        let none = LaunchOptions::default();
        let options = delivery.takeover.as_ref().map_or(&none, |it| &it.options);
        let env = delivery.env.read().await?;
        let project = project.with_variables(&asked.caller, &env)?;
        let handle = thread.borrow().handle.clone();
        let last = thread.borrow().state.recipe_to_renew()?;
        let profile = self.profile_again(
            &handle,
            &last,
            &project,
            LaunchMode::Contained,
            options,
            &env,
        );
        let profile = profile.await?;
        Ok(Readied {
            after,
            leftovers,
            profile,
            project,
            env,
        })
    }

    /// `spawn --continue` with `--dry-run`.
    async fn would_wake(
        &self,
        thread: &Shared,
        prompt: String,
        ready: &Readied,
        woken: Woken,
    ) -> io::Result<ClientResponse> {
        let Woken {
            cleared,
            given,
            work,
            notice,
            warnings,
            ..
        } = woken;
        let shown = self.would_start(&thread.borrow(), cleared, given, ready.project.root.clone());
        let handle = thread.borrow().handle.clone();
        Ok(ClientResponse::WouldStart(Box::new(WouldStart {
            work,
            conversation_of: Some(handle),
            prompt: Some(Vec::from_iter(notice.into_iter().chain([prompt])).join("\n\n")),
            warnings,
            ..shown?.await?
        })))
    }

    /// What an ended thread goes on by when this caller wakes it, if it may, and whether that is only for a note.
    fn woken(
        &self,
        asked: &Asked,
        thread: &Shared,
        takeover: Option<&LaunchOptions>,
        project: &Project,
        profile: Option<&Profile>,
    ) -> io::Result<((Recipe, Texts), bool)> {
        if let Some(options) = takeover {
            options.check_continue("spawn").map_err(invalid)?;
        }
        let is_takeover = takeover.is_some();
        self.takes_new_work()?;
        let caller = &asked.caller;
        let handle = &thread.borrow().handle.clone();
        let note = !is_takeover && !self.is_own(caller, handle)?;
        if is_takeover && !caller.is_owner() && self.is_below(&caller.key(), handle)? {
            return Err(refused(format!("{handle} is above this session")));
        }
        let thread = thread.borrow();
        let native_id = conversation(&thread.state)?.clone();
        let none = LaunchOptions::default();
        let options = takeover.unwrap_or(&none);
        let (mut recipe, texts) = self.resume_recipe(
            caller,
            &thread,
            ResumeAs::Spawn { note },
            options,
            project,
            profile,
        )?;
        recipe.resume = Some(native_id);
        Ok(((recipe, texts), note))
    }

    /// What an ended thread's CLI is started again with, beside the message itself.
    fn wakes_with(
        &self,
        asked: &Asked,
        thread: &Shared,
        delivery: &Delivery,
        ready: &Readied,
        mut cleared: Cleared,
    ) -> io::Result<Woken> {
        let takeover = delivery.takeover.as_ref();
        let caller = &asked.caller;
        let handle = &thread.borrow().handle.clone();
        let mut facts = Vec::new();
        let mut made = None;
        let mut work = thread.borrow().state.work_dir_name.clone();
        let mut changed = false;
        if let Some(takeover) = takeover {
            let parent = caller.parent_name();
            changed = parent != thread.borrow().state.parent;
            facts.push(Fact::ThreadAdopted { parent });
            if let Some(word) = &takeover.work {
                let (folder, note) = self.work_called(asked, &ready.project, word, false)?;
                made = note;
                if let Some(folder) = folder {
                    work = Some(folder);
                    changed = true;
                    facts.push(Fact::WorkChanged {
                        work_dir_name: work.clone(),
                    });
                }
            }
        }
        let mut warnings = ready
            .profile
            .as_ref()
            .map(Profile::warnings)
            .unwrap_or_default();
        warnings.extend(made);
        warnings.extend(price(
            &thread.borrow().state,
            cleared.recipe(),
            &ready.project,
        ));
        warnings.append(&mut cleared.warnings);
        if takeover.is_some() || ready.profile.is_some() {
            warnings.append(&mut cleared.policy_notes);
        }
        let recipe = cleared.recipe();
        let old_chat = thread.borrow().state.old_chat();
        let given = briefing::give(
            &ready.project,
            handle,
            old_chat.as_deref(),
            work.as_deref(),
            recipe,
        )?;
        warnings.extend(given.warning.clone());
        let mut notice = thread.borrow().notice(&ready.leftovers)?;
        if changed {
            let mut opening = briefing::opening(handle, caller, &given, &recipe.places);
            if let Some(work) = work.as_deref().map(|it| ready.project.name_of_work(it)) {
                opening += &format!("\n- Your work item is now {work}.");
            }
            if let Some(other) = notice {
                opening += &format!("\n\n{other}");
            }
            notice = Some(opening);
        } else {
            let place = briefing::place_notice(&recipe.places);
            let parts: Vec<_> = place.into_iter().chain(notice).collect();
            notice = (!parts.is_empty()).then(|| parts.join("\n\n"));
        }
        Ok(Woken {
            cleared,
            given,
            facts,
            work,
            notice,
            warnings,
        })
    }

    /// Start an ended thread's CLI again.
    fn wake(
        self: &Rc<Self>,
        asked: &Asked,
        thread: Shared,
        delivery: Delivery,
        woken: Woken,
        note: bool,
    ) -> io::Result<ClientResponse> {
        let Woken {
            cleared,
            given,
            facts,
            notice,
            warnings,
            ..
        } = woken;
        let successors = match delivery.takeover {
            None => self.successors(&asked.caller, &thread.borrow(), Wanted::Live),
            Some(_) => Vec::new(),
        };
        let attempt = self.next_attempt(&thread);
        let response = ClientResponse::Accepted(Accepted {
            handle: thread.borrow().handle.clone(),
            message: attempt.2.clone(),
            assignment: attempt.2.clone(),
            joined: false,
            note,
            warnings,
            successors,
        });
        let start = Start {
            facts,
            cleared,
            given,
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

/// `instead` says what to do with the other.
pub fn only_showed(handle: &str, shown: &str, instead: &str) -> io::Error {
    invalid(format!(
        "{handle} has no conversation of its own: it showed that of {shown}. {instead}"
    ))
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
