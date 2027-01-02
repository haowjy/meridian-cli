//! Who asks. A client says so itself, and everything it says is checked here: its token, and which of its
//! process's conversations it speaks for.
//!
//! **Every call from a TUI names its conversation** (`Origin::conversations`), and one that names none is refused,
//! even when the TUI has been in only one: hooks may be off, and then nobody knows that it moved. Limits come from
//! the process, whichever conversation is named, and where a spawn works from who told the agent (`Daemon::told_by`).
//!
//! **A Python session inside one of our processes calls as that process's own thread**, since the conversations its
//! harness names are its own and not ours.
//!
//! **Who shows no token is the person, unless the system shows that an agent of ours runs it**
//! (`Daemon::must_show_token`): `env -i` in an agent's shell makes nobody the owner. Where a person works at a terminal
//! below one of our CLIs, and what has detached itself, passes: `meridian_engine::agent_behind` says how that is told.

use super::deliver::Owed;
use super::index::ToolCall;
use super::process::tui_attempt;
use super::remote::Via;
use super::requests::{Asked, invalid};
use super::settings::Project;
use super::state::{Conversation, Created, Debt, Fact, ProcessEnd, ProcessState, Recipe};
use super::thread::{GoesBy, Thread, Visit, Visited};
use super::{Daemon, Shared};
use crate::limits::{Caller, Claim, Limits, Origin, TOKEN_VARIABLE, refused};
use crate::places::{Place, look_at};
use crate::platform::{ServerStream, client_pid};
use crate::registry::OperationSpec;
use crate::transport::error;
use crate::wire::{ClientHello, ClientResponse, LeftBehind, now_ms, refused_as};
use meridian_engine::adapter::{ChatClient, NewInstructions, capabilities};
use meridian_engine::events::HarnessEvent;
use meridian_engine::{
    AttemptFile, AttemptRecord, LaunchMode, agent_behind, is_child_of, read_attempt,
};
use std::io;
use std::path::PathBuf;

/// Which project whoever asks is in, and where what it starts works unless that is said. A person has neither: the
/// directory that they ask from says it.
#[derive(Default)]
pub struct Base {
    pub project: Option<Project>,
    pub place: Option<Place>,
}

/// What this thread's conversation goes by in a TUI with the recipe `own`. **Only a start that is made for it changes that**: the TUI's, where
/// it was started to show it. In any other it goes by its thread's own last start, and keeps the instructions that it is known to hold, as
/// another TUI may have given it those.
fn goes_on_by(own: &Recipe, thread: &Thread) -> Recipe {
    let state = &thread.state;
    if own.resume.is_some() && own.resume == state.native_id {
        return own.clone();
    }
    // One that nobody knows how it was started goes by the TUI, as one that no thread has.
    let Some(mut recipe) = state.process.recipe().cloned() else {
        return own.clone();
    };
    if let Some(held) = &state.instructions_held {
        recipe.system_prompt_hash = Some(held.clone()).filter(|it| !it.is_empty());
    }
    recipe
}

impl Daemon {
    /// What follows on a wait goes by this again.
    pub fn identify_again(&self, asked: &mut Asked) -> io::Result<()> {
        asked.caller = self.identify(&asked.via, &asked.origin, asked.operation)?;
        self.must_be_current(asked)
    }

    /// What another machine asks of the spawn that it had started never reaches what the thread has gone on to since.
    pub fn must_be_current(&self, asked: &Asked) -> io::Result<()> {
        let (Some(begun), Some(handle)) = (&asked.begun, &asked.target) else {
            return Ok(());
        };
        let thread = self.thread(handle)?;
        let thread = thread.borrow();
        if thread.assignment(begun)?.proc_num == thread.state.process.proc_num {
            return Ok(());
        }
        Err(refused_as(
            "superseded",
            format!(
                "what was started is over, and {handle} has gone on to something else since. The report comes by itself"
            ),
        ))
    }

    pub fn identify(
        &self,
        via: &Via,
        origin: &Origin,
        operation: &OperationSpec,
    ) -> io::Result<Caller> {
        if let Via::Machine { trusted, kind } = via {
            return self.identify_elsewhere(trusted, *kind, origin, operation);
        }
        let caller = self.identify_here(origin)?;
        if !operation.only_looks {
            caller.may_act()?;
        }
        Ok(caller)
    }

    fn identify_here(&self, origin: &Origin) -> io::Result<Caller> {
        match &origin.claim {
            Claim::Elsewhere(_) => Err(refused("only another machine asks for its callers")),
            Claim::Owner if origin.from_mcp => Err(refused(
                "the meridian tool works only in a session that Meridian started",
            )),
            Claim::Owner => Ok(Caller::owner()),
            Claim::Python(session) => Ok(Caller::python(session)),
            Claim::Token(token) => self.holder(token, Some(origin)),
            // What names a conversation there names the Python session's own.
            Claim::PythonWithin { token, session } => Ok(self.holder(token, None)?.within(session)),
        }
    }

    /// Refuse a local caller that shows no token though an agent runs it. Its connection asks once, before anything
    /// else: what the system shows of a process can't make it an agent's later.
    pub fn must_show_token(
        &self,
        hello: &mut ClientHello,
        client: &ServerStream,
    ) -> io::Result<()> {
        if !matches!(hello.origin.claim, Claim::Owner | Claim::Python(_)) {
            return Ok(());
        }
        let (threads, clis): (Vec<_>, Vec<_>) = self.running_clis().into_iter().unzip();
        let behind =
            agent_behind(client_pid(client)?, &clis).map_err(|problem| match problem.kind() {
                io::ErrorKind::NotFound => {
                    refused_as("caller_ended", "whoever asked this has ended meanwhile")
                }
                _ => problem,
            })?;
        let Some(place) = behind else {
            return Ok(());
        };
        let mut thread = threads[place].borrow_mut();
        let handle = thread.handle.clone();
        let why = refused_as(
            "token_missing",
            format!(
                "this command runs inside {handle}, a session that Meridian started, but without that session's token, \
                 so nothing was done: something removed {TOKEN_VARIABLE} from its environment, as `env -i` and `sudo` \
                 do. Run it again with the session's own environment, or with the `meridian` tool. If you are a \
                 person, run it in a terminal outside of that session"
            ),
        );
        let operation = hello.request.operation();
        let target = hello.request.target_mut().map(|it| it.as_str());
        if let Err(error) = thread.refuse(operation.name, target, &why.to_string()) {
            super::daemon_log!("can't write {handle}'s journal: {error}");
        }
        Err(why)
    }

    /// Every CLI that may run, a chat's server too, and the thread that it was started for.
    fn running_clis(&self) -> Vec<(Shared, AttemptRecord)> {
        let mut clis = Vec::new();
        for shared in self.in_memory() {
            let thread = shared.borrow();
            for process in thread.state.running() {
                let mut files = vec![thread.process_file(process.proc_num, "pid")];
                if process.has_server() {
                    files.push(tui_attempt(&thread, process).1);
                }
                // One without a record hasn't run anything yet.
                let started = files.iter().filter_map(|file| match read_attempt(file) {
                    Ok(AttemptFile::Started(record)) => Some((shared.clone(), record)),
                    _ => None,
                });
                clis.extend(started);
            }
        }
        clis
    }

    /// The thread and the number of the running process that a token was given to.
    pub fn token_process(&self, token: &str) -> io::Result<(Shared, u32)> {
        let unknown = || refused("this session's token isn't one of this Meridian's");
        let (handle, proc_num) = self.key.read_token(token).ok_or_else(unknown)?;
        let thread = self.threads.borrow().get(&handle).cloned();
        let runs = |it: &Shared| it.borrow().state.running_process(proc_num).is_some();
        let thread = thread.filter(runs);
        let ended = || refused("this session's process has ended, and its token with it");
        Ok((thread.ok_or_else(ended)?, proc_num))
    }

    /// Who calls from the process that a token was given to. The process sets the limits, whichever of its
    /// conversations the call is from. Without an `origin` to tell that, the process's own thread calls.
    fn holder(&self, token: &str, origin: Option<&Origin>) -> io::Result<Caller> {
        let (thread, proc_num) = self.token_process(token)?;
        let thread = thread.borrow();
        let process = thread.state.running_process(proc_num);
        let (process, recipe) = process
            .and_then(|it| Some((it, it.recipe()?)))
            .ok_or_else(|| refused("this session's process has ended"))?;
        if process.cancelling {
            return Err(refused("this session was cancelled"));
        }
        let caller = |handle| Caller::thread(handle, recipe.limits);
        let Some(origin) = origin else {
            return Ok(caller(thread.handle.clone()));
        };
        let mut named = origin.conversations.iter();
        let named = named.find(|(kind, _)| *kind == recipe.harness);
        let named = match (named, &origin.tool_use_id) {
            (Some((_, id)), _) => Some(id.clone()),
            (None, Some(id)) => self.index.tool_call(&ToolCall {
                handle: &thread.handle,
                proc_num,
                id,
            })?,
            (None, None) => None,
        };
        let not_held = |id: &str| {
            let why = match process.has_server() {
                true => {
                    "it is a side conversation or a subagent's, or another program's inside it. If it has only \
                     just begun, try again"
                }
                false => {
                    "the call comes from another program inside it, or the conversation has only just \
                     begun; then try again"
                }
            };
            refused(format!(
                "this process does not hold conversation {id}: {why}"
            ))
        };
        let name = match (recipe.mode, named) {
            (LaunchMode::Contained, None) => thread.handle.clone(),
            (LaunchMode::Contained, Some(id)) if thread.state.native_id.as_ref() == Some(&id) => {
                thread.handle.clone()
            }
            (LaunchMode::Contained, Some(id)) => return Err(not_held(&id)),
            (LaunchMode::NativeTui, None) => {
                return Err(refused(match process.has_server() {
                    true => {
                        "nothing says which conversation this call comes from: only what its agent runs or calls \
                         does, not a command that a person runs in this chat. Run it in a terminal outside of it"
                    }
                    false => {
                        "nothing says which conversation this call comes from: Meridian's hook did not \
                         run. Look whether hooks are turned off or fail in this session"
                    }
                }));
            }
            (LaunchMode::NativeTui, Some(id)) => {
                let held = process.held.iter().find(|it| it.native_id == id);
                held.ok_or_else(|| not_held(&id))?.thread.clone()
            }
        };
        Ok(caller(name))
    }

    /// Who told the agent of a conversation in this process where it works: the thread, and how it was started. **What an agent
    /// was told and where its children go both follow from this**, and neither is asked anywhere else.
    ///
    /// Claude and Pi are told once, as their TUI starts, so there it is the process for all of its conversations, though Claude
    /// may show the agent of one that began elsewhere its first text. Codex and OpenCode are
    /// told for each conversation, and keep to what that one's history says, Codex until it summarizes. So there it is the
    /// conversation's own thread, whichever TUI shows it.
    fn told_by(
        &self,
        thread: &Shared,
        proc_num: u32,
        conversation: Option<&str>,
    ) -> io::Result<(Shared, Recipe)> {
        let ended = || refused("this session's process has ended");
        let (own, has_server) = {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num).ok_or_else(ended)?;
            let recipe = process.recipe().cloned().ok_or_else(ended)?;
            (recipe, process.has_server())
        };
        let other = conversation.filter(|it| has_server && *it != thread.borrow().handle);
        let Some(handle) = other else {
            return Ok((thread.clone(), own));
        };
        let other = self.thread(handle)?;
        let mut recipe = goes_on_by(&own, &other.borrow());
        recipe.places.settle()?;
        Ok((other, recipe))
    }

    /// For the server behind a TUI, before a conversation goes on there, itself or as a copy. **This decides whose directories it
    /// goes by**: the log says so once it is open, and [`Daemon::visit`] keeps to that. One that no thread has goes by this
    /// TUI, and is told so whatever its history may tell.
    pub async fn chat_instructions(
        &self,
        origin: &Origin,
        native_id: &str,
    ) -> io::Result<ClientResponse> {
        let Claim::Token(token) = &origin.claim else {
            return Err(refused("only the server behind a chat's TUI asks for this"));
        };
        // It may have begun in another TUI just now.
        self.catch_up_chats().await?;
        let (thread, proc_num) = self.token_process(token)?;
        let (_, process) = self.told_by(&thread, proc_num, None)?;
        let own = thread.borrow().handle.clone();
        let found = self.index.find_by_native(
            process.harness.name(),
            process.native_store.as_deref(),
            native_id,
        )?;
        let conversation = found.map(|it| it.handle);
        let (teller, mut recipe) = self.told_by(&thread, proc_num, conversation.as_deref())?;
        recipe.places.settle()?;
        let teller = teller.borrow();
        let held = conversation.as_ref();
        let held = held.and_then(|_| teller.state.instructions_held.as_deref());
        let name = recipe.instructions().to_owned();
        let is_changed = held != Some(&name);
        let file = recipe.system_prompt_hash.as_ref();
        let file = file.map(|name| teller.input_path(name));
        let told_by = conversation.filter(|_| teller.handle != own);
        Ok(ClientResponse::ChatInstructions {
            file,
            agent: recipe.agent,
            name,
            told_by,
            is_changed,
        })
    }

    /// **An agent's is what it was told** (`Daemon::told_by`); only its limits are always its process's. Never the directory
    /// that its shell is in: it can change what is there, and with that which project the directory seems to be in.
    pub fn base(&self, asked: &Asked) -> io::Result<Base> {
        let (token, session) = match &asked.origin.claim {
            Claim::Owner | Claim::Elsewhere(_) => return Ok(Base::default()),
            Claim::Token(token) => (Some(token), None),
            Claim::PythonWithin { token, session } => (Some(token), Some(session)),
            Claim::Python(session) => (None, Some(session)),
        };
        let mut base = match token {
            Some(token) => {
                let (thread, proc_num) = self.token_process(token)?;
                let (teller, recipe) = self.told_by(&thread, proc_num, asked.caller.handle())?;
                Base {
                    project: Some(self.project_of(&teller)?),
                    place: Some(Place::Saved(recipe.places.works_in().to_owned())),
                }
            }
            None => {
                let declared = session.and_then(|it| it.project_dir.as_deref());
                let declared = declared.map(|it| {
                    look_at(it).map_err(|why| {
                        invalid(format!(
                            "{why}, and this session's project is there. Put it back first"
                        ))
                    })
                });
                let declared = declared.transpose()?;
                Base {
                    project: declared.map(|it| self.project_at(&it)).transpose()?,
                    place: None,
                }
            }
        };
        let own = session.and_then(|it| it.task_dir.clone());
        base.place = own.map(Place::Named).or(base.place);
        Ok(base)
    }

    /// The project that a new thread is to begin in, and where it is to work. **The project never follows from `--task-dir`**,
    /// which may name another repository.
    pub fn placed(
        &self,
        asked: &Asked,
        caller_dir: Option<PathBuf>,
        named: Option<PathBuf>,
    ) -> io::Result<(Project, Place)> {
        let nowhere = || invalid("no directory says where it is to work");
        let stands_in = caller_dir.or_else(|| named.clone()).ok_or_else(nowhere)?;
        let base = self.base(asked)?;
        let project = base
            .project
            .map_or_else(|| self.project_at(&stands_in), Ok)?;
        let place = named.map(Place::Named).or(base.place);
        Ok((project, place.unwrap_or(Place::Named(stands_in))))
    }

    /// A call may be here before what its process's log says of its conversation, which is on disk by then.
    pub async fn learn_conversation(&self, origin: &Origin) -> io::Result<()> {
        let Claim::Token(token) = &origin.claim else {
            return Ok(());
        };
        let Ok((thread, proc_num)) = self.token_process(token) else {
            return Ok(());
        };
        let is_known = |thread: &Thread| {
            let Some(process) = thread.state.running_process(proc_num) else {
                return true;
            };
            if !process.is_tui() {
                return thread.state.native_id.is_some();
            }
            let mut named = origin.conversations.iter();
            !process.has_server()
                || named.any(|(_, id)| process.held.iter().any(|it| it.native_id == *id))
        };
        while !is_known(&thread.borrow()) {
            self.take_in(&thread).await?;
            if !thread.borrow().behind {
                break;
            }
        }
        Ok(())
    }

    /// The TUI of this process is in that conversation. [`Daemon::own_tui`] says who may tell so.
    pub fn report_conversation(
        &self,
        (thread, proc_num): (Shared, u32),
        visit: Visit,
        tool_use_id: Option<&str>,
    ) -> io::Result<ClientResponse> {
        let (native_id, shown) = (visit.native_id.clone(), visit.shown);
        let is_said = visit.goes_by != GoesBy::Unsaid;
        let before = {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num);
            process.and_then(|it| it.shown.clone())
        };
        let visited = self.visit(&thread.borrow(), proc_num, visit);
        let Visited { handle, facts } = visited?;
        let is_new = !facts.is_empty();
        let mut borrowed = thread.borrow_mut();
        borrowed.record_visit(proc_num, facts)?;
        drop(borrowed);
        let own = thread.borrow().handle.clone();
        if let Some(id) = tool_use_id {
            let call = ToolCall {
                handle: &own,
                proc_num,
                id,
            };
            self.index.add_tool_call(&call, &native_id, now_ms())?;
        }
        if is_new {
            // A client of that chat may be ready there, or in a conversation that nothing else has open any more.
            self.follow_up();
        }
        let before = before.filter(|it| shown && it.thread != handle);
        let goes_by = match before.is_some() && !is_said {
            true => self.goes_by_another(&thread.borrow(), proc_num, &handle)?,
            false => None,
        };
        let left = before.map(|it| self.left_behind(&it.thread)).transpose()?;
        Ok(ClientResponse::ConversationReported {
            handle,
            conflicted_with: self.conflicts(&own),
            left: left.flatten(),
            goes_by,
        })
    }

    /// The chat whose instructions the agent of this older conversation goes by in the TUI of this process, where its own thread
    /// has others. **Only where the TUI is known to give every conversation its own**: otherwise the CLI keeps to what the
    /// conversation began with.
    fn goes_by_another(
        &self,
        thread: &Thread,
        proc_num: u32,
        shown: &str,
    ) -> io::Result<Option<String>> {
        let process = thread.state.running_process(proc_num);
        let process = process.filter(|it| it.instructions_changed);
        let Some(recipe) = process.and_then(ProcessState::recipe) else {
            return Ok(None);
        };
        let new = capabilities(recipe.harness).new_instructions;
        if shown == thread.handle || new != NewInstructions::Replaced {
            return Ok(None);
        }
        let shown = self.thread(shown)?;
        let shown = shown.borrow();
        let own = goes_on_by(recipe, &shown);
        let is_other = own.instructions() != recipe.instructions();
        Ok(is_other.then(|| thread.handle.clone()))
    }

    /// What the agent of this conversation is still owed.
    fn left_behind(&self, handle: &str) -> io::Result<Option<LeftBehind>> {
        let thread = self.thread(handle)?;
        let state = &thread.borrow().state;
        let mut owed = self.all_owed_to(state)?;
        owed.retain(|it| state.receipts.keeps_open(&it.debt));
        let (ready, running): (Vec<_>, Vec<_>) =
            owed.into_iter().partition(|it| it.ready_ms.is_some());
        let spawns = |owed: Vec<Owed>| {
            let debts: Vec<_> = owed.into_iter().map(|it| it.debt).collect();
            Debt::spawns(&debts)
        };
        let is_any = !ready.is_empty() || !running.is_empty();
        Ok(is_any.then(|| LeftBehind {
            handle: handle.to_owned(),
            ready: spawns(ready),
            running: spawns(running),
        }))
    }

    /// The process whose TUI this program is a direct child of, as that's hooks and plugins are. No other program may speak for
    /// it: a harness that someone runs inside this one has the same token, and would bring its own conversation in.
    pub fn own_tui(&self, origin: &Origin, program: u32) -> io::Result<(Shared, u32)> {
        if origin.from_mcp {
            return Err(refused(
                "nobody speaks for a chat's own TUI through the meridian MCP tool",
            ));
        }
        let Claim::Token(token) = &origin.claim else {
            return Err(refused("only a chat's own TUI asks for this"));
        };
        let (thread, proc_num) = self.token_process(token)?;
        let record = {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num);
            if process.and_then(ProcessState::chat_client) != Some(ChatClient::InTheTui) {
                return Err(refused(
                    "nothing inside this chat's TUI speaks for it: another program follows it",
                ));
            }
            thread.process_file(proc_num, "pid")
        };
        let is_from_tui = match read_attempt(&record)? {
            AttemptFile::Started(record) => is_child_of(program, &record)?,
            AttemptFile::Claimed(_) => false,
        };
        if !is_from_tui {
            return Err(refused(
                "this doesn't come from the chat's own TUI, but from a program inside it. If the \
                 chat was started through a wrapper script, that has to `exec` the harness",
            ));
        }
        Ok((thread, proc_num))
    }

    /// The thread of a conversation that this process's TUI is in, and what that adds to the journal of the
    /// thread the process belongs to.
    pub fn visit(
        &self,
        thread: &Thread,
        proc_num: u32,
        Visit {
            native_id,
            told_by,
            shown,
            goes_by,
            begins,
        }: Visit,
    ) -> io::Result<Visited> {
        let gone = || error(io::ErrorKind::NotFound, "its process has ended");
        let process = thread.state.running_process(proc_num);
        let process = process.ok_or_else(gone)?;
        let own_recipe = process.recipe().ok_or_else(gone)?;
        let mut recipe = own_recipe.clone();
        let is_news = |name: &String| thread.state.instructions_held.as_ref() != Some(name);
        if !process.is_tui() {
            let held = match goes_by {
                GoesBy::Told(name) => Some(name).filter(is_news),
                _ => None,
            };
            let held = held.map(|name| Fact::InstructionsHeld { name });
            return Ok(Visited {
                handle: thread.handle.clone(),
                facts: held.into_iter().collect(),
            });
        }
        let is_it = |it: &&Conversation| it.native_id == native_id;
        let held = process.held.iter().find(is_it).cloned();
        let is_held = held.is_some();
        let is_shown = process.shown.as_ref().filter(is_it).is_some();
        let (harness, store) = (recipe.harness.name(), recipe.native_store.clone());
        let known = |id: &str| self.index.find_by_native(harness, store.as_deref(), id);
        // Where the harness names it, the first conversation to show is this thread's own.
        let is_own = shown
            && told_by.is_none()
            && thread.state.native_id.is_none()
            && known(&native_id)?.is_none();
        let teller = told_by.map(|it| self.thread(&it)).transpose()?;
        if let Some(teller) = &teller {
            recipe = recipe.of_copy(goes_on_by(&recipe, &teller.borrow()));
        }
        let instructions_held = match (goes_by, &process.shown) {
            (GoesBy::Told(name), _) => Some(name),
            (GoesBy::OfTheProcess, _) => Some(recipe.instructions().to_owned()),
            (GoesBy::OfTheOneBefore, Some(before)) if before.thread == thread.handle => {
                thread.state.instructions_held.clone()
            }
            (GoesBy::OfTheOneBefore, Some(before)) => {
                let before = self.thread(&before.thread)?;
                before.borrow().state.instructions_held.clone()
            }
            (GoesBy::Unsaid, _) | (GoesBy::OfTheOneBefore, None) => None,
        };
        // Until a TUI says otherwise it shows its own.
        let own = thread.state.native_id.as_ref().map(|_| &thread.handle);
        let before = process.shown.as_ref().map(|it| &it.thread).or(own);
        let moved_from = before.filter(|_| begins).cloned();
        let mut facts = Vec::new();
        let conversation = match held {
            Some(held) => held,
            None if is_own => {
                let event = HarnessEvent::NativeBound {
                    native_id: native_id.clone(),
                };
                facts.push(Fact::Log { event, at_ms: None });
                facts.extend(moved_from.map(|thread| Fact::MovedFrom { thread }));
                Conversation {
                    thread: thread.handle.clone(),
                    native_id,
                }
            }
            None => match teller {
                None => self.conversation(thread, native_id, recipe, moved_from)?,
                Some(teller) => {
                    self.conversation(&teller.borrow(), native_id, recipe, moved_from)?
                }
            },
        };
        let handle = conversation.thread.clone();
        match (shown && !is_shown, is_held) {
            (true, _) => facts.push(Fact::ProcessShown(conversation)),
            (false, false) => facts.push(Fact::ProcessHeld(conversation)),
            (false, true) => {}
        }
        match instructions_held {
            Some(name) if handle == thread.handle => {
                let held = Some(name).filter(is_news);
                facts.extend(held.map(|name| Fact::InstructionsHeld { name }));
            }
            Some(name) => {
                let other = self.thread(&handle)?;
                other.borrow_mut().hold_instructions(name)?;
            }
            None => {}
        }
        // One with a server is told for each conversation that it opens (`told_by`), and the start of this process said it of its own.
        if shown && !is_shown && handle != thread.handle && process.has_server() {
            let other = self.thread(&handle)?;
            let mut places = goes_on_by(own_recipe, &other.borrow()).places;
            // One that can't be gone on with was refused before it opened.
            if places.settle().is_ok() {
                other.borrow_mut().hold_place_notice(&places)?;
            }
        }
        Ok(Visited { handle, facts })
    }

    /// The thread of a conversation: a new one with this recipe, unless it has one. The new one is in the project of the
    /// thread that it begins beside, where the recipe's files are.
    fn conversation(
        &self,
        beside: &Thread,
        native_id: String,
        mut recipe: Recipe,
        moved_from: Option<String>,
    ) -> io::Result<Conversation> {
        let found = self.index.find_by_native(
            recipe.harness.name(),
            recipe.native_store.as_deref(),
            &native_id,
        )?;
        if let Some(found) = found {
            let thread = found.handle;
            return Ok(Conversation { thread, native_id });
        }
        let beside = &beside.state;
        let mut thread = self.next_thread(&beside.project, 'c')?;
        let handle = thread.handle.clone();
        recipe.resume = Some(native_id.clone());
        let project = beside.project.clone();
        let at_birth = Limits {
            approval: beside.at_birth().approval,
            ..recipe.limits
        };
        let created = Created::new(handle.clone(), project, at_birth);
        let created = Fact::ThreadCreated(Box::new(Created {
            recipe: Some(recipe),
            project_shared: beside.project_shared,
            project_root: beside.project_root.clone(),
            asked_by: beside.asked_by.clone(),
            ..created
        }));
        let event = HarnessEvent::NativeBound {
            native_id: native_id.clone(),
        };
        let mut facts = vec![created, Fact::Log { event, at_ms: None }];
        facts.extend(moved_from.map(|thread| Fact::MovedFrom { thread }));
        facts.push(Fact::ProcessEnded(ProcessEnd::default()));
        thread.record(facts)?;
        Ok(Conversation {
            thread: handle,
            native_id,
        })
    }

    /// Whether the caller's TUI now shows another conversation, and gives that what the call returns.
    pub fn has_moved(&self, asked: &Asked) -> bool {
        let Claim::Token(token) = &asked.origin.claim else {
            return false;
        };
        self.token_process(token).is_ok_and(|(thread, proc_num)| {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num);
            process.is_some_and(|process| {
                let follow = process
                    .recipe()
                    .is_some_and(|it| capabilities(it.harness).late_results_follow_the_screen);
                let shown = process.shown.as_ref();
                follow && shown.is_some_and(|it| it.thread != asked.caller.key())
            })
        })
    }
}
