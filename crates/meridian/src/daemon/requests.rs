//! What clients ask for. `identify` settles who asks, and does so again after every wait: a cancel may
//! have come meanwhile. Each request then checks what it needs of its caller, and nothing may `await`
//! between those checks and the journal.

use super::process::Start;
use super::room::Room;
use super::state::{Fact, Message, ProcessEnd, Recipe, RequestRecord};
use super::thread::{LogReader, PIECE, Thread, write_whole};
use super::{Daemon, Shared, refusal};
use crate::limits::{Caller, Claim, refused};
use crate::platform::ServerStream;
use crate::transport::{Connection, error, hash, random_uuid};
use crate::wire::{
    Accepted, BUILD, ChatLaunch, ChatStartRequest, ClientHello, ClientRequest, ClientResponse,
    CommandKind, Cursor, SpawnRequest, Status, ThreadState, WaitEnd,
};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::plan_tui;
use meridian_engine::events::HarnessEvent;
use serde::de::IgnoredAny;
use serde_json::Value;
use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::task::{spawn_local, yield_now};
use tokio::time::sleep;

/// As JSON. A shim has to be given it in one line, with what Meridian tells the agent before it.
const LONGEST_MESSAGE: usize = 3 << 20;

/// Who asks, and the key that makes asking again safe.
struct Asked {
    claim: Claim,
    /// As of the last wait.
    caller: Caller,
    key: Option<String>,
    input_hash: String,
}

impl Asked {
    /// For the journal entry that is the request's effect.
    fn record(&self, response: &ClientResponse) -> io::Result<Option<RequestRecord>> {
        let Some(key) = &self.key else {
            return Ok(None);
        };
        Ok(Some(RequestRecord {
            caller: self.caller.name.clone(),
            key: key.clone(),
            input_hash: self.input_hash.clone(),
            answer: serde_json::to_value(response)?,
        }))
    }
}

/// Of the request without its environment, which may be secret and may differ when it is repeated.
fn input_hash(request: &ClientRequest) -> io::Result<String> {
    let mut request = serde_json::to_value(request)?;
    if let Some(fields) = request.as_object_mut() {
        fields.remove("env");
    }
    Ok(hash(request.to_string()))
}

fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

/// The thread whose log decides the answer. A cancel waits for nothing.
fn depends_on(request: &ClientRequest) -> Option<&str> {
    match request {
        ClientRequest::Spawn(request) => request.resume.as_deref(),
        ClientRequest::Show { handle, .. }
        | ClientRequest::Wait { handle, .. }
        | ClientRequest::Attach { handle, .. }
        | ClientRequest::Message { handle, .. }
        | ClientRequest::Answer { handle, .. }
        | ClientRequest::Interrupt { handle }
        | ClientRequest::Done { handle } => Some(handle),
        // A chat has no log.
        ClientRequest::ChatStart(_)
        | ClientRequest::ChatStarted { .. }
        | ClientRequest::ChatExited { .. }
        | ClientRequest::Cancel { .. }
        | ClientRequest::Ping
        | ClientRequest::DaemonStop => None,
    }
}

impl Daemon {
    pub async fn serve_client(
        self: Rc<Self>,
        mut connection: Connection<ServerStream>,
        hello: ClientHello,
    ) -> io::Result<()> {
        let mut asked = match self.identify(&hello.claim) {
            Ok(caller) => Asked {
                claim: hello.claim,
                caller,
                key: hello.key,
                input_hash: input_hash(&hello.request)?,
            },
            Err(error) => return connection.send(&refusal(&error)).await,
        };
        let response = match hello.request {
            ClientRequest::DaemonStop if !asked.caller.is_owner() => {
                Err(refused("only a person may stop the daemon"))
            }
            ClientRequest::DaemonStop => {
                connection.send(&ClientResponse::Stopping).await?;
                self.stop.notify_one();
                // The caller sees the connection close when this daemon has stopped.
                return std::future::pending().await;
            }
            ClientRequest::Attach { handle, after } => {
                match self
                    .attach(&mut asked, &handle, after, &mut connection)
                    .await
                {
                    Ok(()) => return Ok(()),
                    Err(error) => Err(error),
                }
            }
            // Whoever leaves before the answer has asked for nothing, unless it is on disk by then.
            request => tokio::select! {
                response = self.perform(&mut asked, request) => response,
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            },
        };
        let response = response.unwrap_or_else(|error| refusal(&error));
        match connection.send(&response).await {
            // Said rather than broken off, or the client would ask again and again.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                connection.send(&refusal(&error)).await
            }
            sent => sent,
        }
    }

    /// Returns once what the thread's log has is taken in. It holds up only who asks about this one.
    async fn caught_up(&self, asked: &mut Asked, handle: &str) -> io::Result<()> {
        let thread = self.thread(handle)?;
        let changed = thread.borrow().changed.clone();
        loop {
            let change = changed.notified();
            let (behind, stuck) = {
                let thread = thread.borrow();
                (thread.behind, thread.stuck)
            };
            if !behind {
                break;
            }
            if stuck {
                // Whoever asks is told why, unless it works by now.
                self.take_in(&thread).await.map_err(|problem| {
                    let what = format!("can't take in what {handle} did: {problem}");
                    error(problem.kind(), what)
                })?;
            } else {
                change.await;
            }
        }
        asked.caller = self.identify(&asked.claim)?;
        Ok(())
    }

    fn identify(&self, claim: &Claim) -> io::Result<Caller> {
        match claim {
            Claim::Owner => Ok(Caller::owner()),
            Claim::Python(session) => Ok(Caller::python(session.clone())),
            Claim::Token(token) => self.holder(token),
            Claim::PythonWithin { token, session } => self.holder(token)?.within(session),
        }
    }

    /// The process that a token was given to.
    fn holder(&self, token: &str) -> io::Result<Caller> {
        let unknown = || refused("this session's token isn't one of this Meridian's");
        let (handle, proc_num) = self.key.read_token(token).ok_or_else(unknown)?;
        let thread = self.threads.borrow().get(&handle).cloned();
        let ended = || refused("this session's process has ended, and its token with it");
        let thread = thread.ok_or_else(ended)?;
        let thread = thread.borrow();
        if thread.state.process.proc_num != proc_num || thread.state.process.ended.is_some() {
            return Err(ended());
        }
        if thread.state.process.cancelling {
            return Err(refused("this session was cancelled"));
        }
        let recipe = thread.state.process.recipe.as_ref().ok_or_else(unknown)?;
        Ok(Caller {
            name: handle,
            limits: Some(recipe.limits.clone()),
        })
    }

    /// The first attempt's answer, when this is a repeated one.
    fn repeated(&self, asked: &Asked) -> io::Result<Option<ClientResponse>> {
        let Some(key) = &asked.key else {
            return Ok(None);
        };
        match self.index.request(&asked.caller.name, key)? {
            Some((hash, _)) if hash != asked.input_hash => {
                Err(invalid("this request key was used for something else"))
            }
            Some((_, answer)) => {
                let mut answer = serde_json::from_str(&answer)?;
                if let ClientResponse::ChatLaunch(launch) = &mut answer {
                    launch.token = self.key.token(&launch.handle, launch.proc_num);
                }
                Ok(Some(answer))
            }
            None => Ok(None),
        }
    }

    async fn perform(
        self: &Rc<Self>,
        asked: &mut Asked,
        request: ClientRequest,
    ) -> io::Result<ClientResponse> {
        if let Some(handle) = depends_on(&request) {
            self.caught_up(asked, handle).await?;
        }
        if let Some(answer) = self.repeated(asked)? {
            return Ok(answer);
        }
        if let ClientRequest::Spawn(SpawnRequest { prompt: text, .. })
        | ClientRequest::Message { text, .. } = &request
            && serde_json::to_vec(text)?.len() > LONGEST_MESSAGE
        {
            return Err(invalid(
                "a message may have 3 MiB at most. Put it in a file and name that",
            ));
        }
        if matches!(
            request,
            ClientRequest::ChatStart(_)
                | ClientRequest::ChatStarted { .. }
                | ClientRequest::ChatExited { .. }
        ) && !asked.caller.is_owner()
        {
            return Err(refused("only a person may start a chat"));
        }
        match request {
            ClientRequest::ChatStart(request) => self.start_chat(asked, request),
            ClientRequest::ChatStarted { handle, .. } => {
                self.thread(&handle)?.borrow().wake();
                Ok(ClientResponse::Done)
            }
            ClientRequest::ChatExited {
                handle,
                proc_num,
                code,
                signal,
            } => self.chat_exited(&handle, proc_num, code, signal).await,
            ClientRequest::Spawn(request) if request.resume.is_none() => self.spawn(asked, request),
            ClientRequest::Spawn(request) => self.converse(asked, request, true, true).await,
            ClientRequest::Message {
                handle,
                text,
                may_join,
                env,
            } => {
                let request = SpawnRequest {
                    prompt: text,
                    resume: Some(handle),
                    harness: None,
                    program: None,
                    args: Vec::new(),
                    model: None,
                    system_prompt: None,
                    cwd: PathBuf::new(),
                    env,
                };
                self.converse(asked, request, may_join, false).await
            }
            ClientRequest::Show { handle, assignment } => {
                let thread = self.thread(&handle)?;
                let state = self.describe(&thread, assignment.as_deref())?;
                Ok(ClientResponse::Thread(state))
            }
            ClientRequest::Wait {
                handle,
                assignment,
                timeout_ms,
                through_permissions,
            } => {
                self.wait(&handle, &assignment, timeout_ms, through_permissions)
                    .await
            }
            ClientRequest::Answer {
                handle,
                request_id,
                allow,
                message,
            } => {
                let thread = self.controlled(asked, &handle)?;
                let mut thread = thread.borrow_mut();
                let open = thread.state.process.permissions.iter();
                if !open.clone().any(|it| it.id == request_id) {
                    return Err(invalid(format!(
                        "{handle} has no open permission request {request_id}"
                    )));
                }
                let command = CommandKind::Answer {
                    request_id,
                    allow,
                    message,
                };
                let done = ClientResponse::Done;
                thread.record_request(vec![Fact::Command { command }], asked.record(&done)?)?;
                Ok(done)
            }
            ClientRequest::Interrupt { handle } => self.interrupt(asked, &handle),
            ClientRequest::Cancel { handle } => {
                self.must_be_own(&asked.caller, &handle)?;
                if self.thread(&handle)?.borrow().state.is_chat() {
                    return Err(invalid(format!(
                        "{handle} is a person's chat, which they end in its terminal"
                    )));
                }
                self.cancel(&handle, Some(asked))?;
                Ok(ClientResponse::Done)
            }
            ClientRequest::Done { handle } => self.waive(asked, &handle),
            ClientRequest::Ping => Ok(ClientResponse::Pong {
                build: BUILD.to_owned(),
                pid: std::process::id(),
            }),
            ClientRequest::Attach { .. } | ClientRequest::DaemonStop => {
                unreachable!("served by serve_client")
            }
        }
    }

    fn describe(&self, thread: &Shared, assignment: Option<&str>) -> io::Result<Box<ThreadState>> {
        let thread = thread.borrow();
        let state = thread.describe(assignment, self.holding(&thread.handle))?;
        Ok(Box::new(state))
    }

    fn is_own(&self, caller: &Caller, handle: &str) -> io::Result<bool> {
        Ok(caller.is_owner() || self.is_below(handle, &caller.name)?)
    }

    fn must_be_own(&self, caller: &Caller, handle: &str) -> io::Result<()> {
        match self.is_own(caller, handle)? {
            true => Ok(()),
            false => Err(refused(format!("{handle} isn't one of your spawns"))),
        }
    }

    /// A running spawn of the caller's, within the caller's limits.
    fn controlled(&self, asked: &Asked, handle: &str) -> io::Result<Shared> {
        let thread = self.may_attach(&asked.caller, handle)?;
        if thread.borrow().state.process.ended.is_some() {
            return Err(invalid(format!("{handle} isn't running")));
        }
        Ok(thread)
    }

    fn may_attach(&self, caller: &Caller, handle: &str) -> io::Result<Shared> {
        let thread = self.thread(handle)?;
        self.must_be_own(caller, handle)?;
        may_control(caller, &thread)?;
        Ok(thread)
    }

    fn keep_input(&self, text: &str) -> io::Result<String> {
        let name = hash(text);
        let inputs = self.inputs();
        if !inputs.join(&name).exists() {
            write_whole(&inputs, &name, text.as_bytes())?;
        }
        Ok(name)
    }

    pub fn input(&self, name: &str) -> PathBuf {
        self.inputs().join(name)
    }

    fn inputs(&self) -> PathBuf {
        let state = self.home.root.join("state");
        state.join("projects").join(super::PROJECT).join("inputs")
    }

    fn spawn(self: &Rc<Self>, asked: &Asked, request: SpawnRequest) -> io::Result<ClientResponse> {
        let harness = request.harness.ok_or_else(|| invalid("no harness"))?;
        let (cwd, limits) = asked.caller.child_limits(&request.cwd)?;
        let system_prompt = request.system_prompt.map(|text| self.keep_input(&text));
        let thread = self.next_thread(super::PROJECT, 'p');
        let handle = thread.handle.clone();
        let thread = Rc::new(RefCell::new(thread));
        let attempt = self.next_attempt(&thread);
        let accepted = Accepted {
            handle: handle.clone(),
            message: attempt.2.clone(),
            assignment: attempt.2.clone(),
            joined: false,
            note: false,
        };
        let response = ClientResponse::Accepted(accepted);
        let created = Fact::ThreadCreated {
            handle: handle.clone(),
            project: super::PROJECT.to_owned(),
            parent: asked.caller.parent_name(),
            limits: limits.clone(),
        };
        let start = Start {
            facts: vec![created],
            recipe: Recipe {
                harness,
                program: request.program,
                args: request.args,
                model: request.model,
                cwd,
                limits,
                system_prompt: system_prompt.transpose()?,
                resume: None,
                mode: LaunchMode::Contained,
                terminal: None,
            },
            message: Message::new(
                attempt.2.clone(),
                asked.caller.name.clone(),
                !asked.caller.is_owner(),
                request.prompt,
                None,
                true,
            ),
            request: asked.record(&response)?,
            env: request.env,
        };
        self.start_process(thread.clone(), attempt, start)?;
        self.threads.borrow_mut().insert(handle, thread);
        Ok(response)
    }

    /// Journal a process that the client then starts, as nobody but it can: the CLI needs its terminal.
    fn start_chat(
        self: &Rc<Self>,
        asked: &Asked,
        request: ChatStartRequest,
    ) -> io::Result<ClientResponse> {
        let mut created = None;
        let (native_id, mut recipe) = match &request.resume {
            Some(handle) => self.continued_chat(asked, handle)?,
            None => {
                let (cwd, limits) = asked.caller.chat_limits(&request.cwd)?;
                created = Some(limits.clone());
                let recipe = Recipe {
                    harness: request.harness.ok_or_else(|| invalid("no harness"))?,
                    program: None,
                    args: Vec::new(),
                    model: None,
                    cwd,
                    limits,
                    system_prompt: None,
                    resume: None,
                    mode: LaunchMode::NativeTui,
                    terminal: None,
                };
                (random_uuid()?, recipe)
            }
        };
        recipe.program = request.program.or(recipe.program);
        recipe.model = request.model.or(recipe.model);
        if !request.args.is_empty() {
            recipe.args = request.args;
        }
        recipe.terminal = Some(request.terminal);
        let (is_resume, model) = (recipe.resume.is_some(), recipe.model.as_deref());
        let plan = plan_tui(recipe.harness, &native_id, is_resume, model).map_err(invalid)?;

        let thread = match &request.resume {
            Some(handle) => self.thread(handle)?,
            None => Rc::new(RefCell::new(self.next_thread(super::PROJECT, 'c'))),
        };
        let handle = thread.borrow().handle.clone();
        let (proc_num, attempt_id, _) = self.next_attempt(&thread);
        let mut launch = ChatLaunch {
            handle: handle.clone(),
            proc_num,
            attempt_id: attempt_id.clone(),
            record_path: thread.borrow().process_file(proc_num, "pid"),
            token: String::new(),
            program: recipe.program.clone().unwrap_or(plan.program),
            args: [plan.args, recipe.args.clone()].concat(),
            env_remove: plan.env_remove,
            cwd: recipe.cwd.clone(),
        };
        let kept = asked.record(&ClientResponse::ChatLaunch(launch.clone()))?;
        let mut facts = Vec::new();
        if let Some(limits) = created {
            facts.push(Fact::ThreadCreated {
                handle: handle.clone(),
                project: super::PROJECT.to_owned(),
                parent: None,
                limits,
            });
            // The CLI is told it, so it is known from the start.
            let event = HarnessEvent::NativeBound { native_id };
            facts.push(Fact::Log { event });
        }
        facts.push(Fact::ProcessStarted {
            proc_num,
            attempt_id,
            recipe,
        });
        facts.push(Fact::CliAuthorized {
            build: BUILD.to_owned(),
        });
        thread.borrow_mut().record_request(facts, kept)?;
        self.threads
            .borrow_mut()
            .insert(handle.clone(), thread.clone());
        spawn_local(self.clone().supervise_chat(thread));
        launch.token = self.key.token(&handle, proc_num);
        Ok(ClientResponse::ChatLaunch(launch))
    }

    /// The native session of an ended chat, and how to go on with it.
    fn continued_chat(&self, asked: &Asked, handle: &str) -> io::Result<(String, Recipe)> {
        let thread = self.thread(handle)?;
        let thread = thread.borrow();
        let state = &thread.state;
        let (Some(recipe), Some(granted), true) =
            (&state.process.recipe, &state.granted, state.is_chat())
        else {
            return Err(invalid(format!(
                "{handle} is a spawn; `meridian-next spawn --continue {handle}` wakes it"
            )));
        };
        let Some(end) = &state.process.ended else {
            return Err(invalid(format!("{handle} is still running")));
        };
        let native_id = state.native_id.clone();
        let native_id = native_id.ok_or_else(|| invalid("no native session"))?;
        // One whose CLI never ran hasn't begun its session yet.
        let has_begun = recipe.resume.is_some() || end.error.is_none();
        let mut recipe = recipe.clone();
        (recipe.cwd, recipe.limits) = asked.caller.waking_limits(granted, &recipe.cwd, false)?;
        recipe.resume = has_begun.then(|| native_id.clone());
        Ok((native_id, recipe))
    }

    async fn chat_exited(
        &self,
        handle: &str,
        proc_num: u32,
        code: Option<i32>,
        signal: Option<i32>,
    ) -> io::Result<ClientResponse> {
        let thread = self.thread(handle)?;
        let changed = thread.borrow().changed.clone();
        {
            let mut thread = thread.borrow_mut();
            let process = &thread.state.process;
            // It may come after the end, when no daemon ran for a while, or a second time.
            if thread.state.is_chat() && process.proc_num == proc_num && process.exit.is_none() {
                let event = HarnessEvent::HarnessExited {
                    code,
                    signal,
                    killed: 0,
                    error: None,
                };
                thread.record(vec![Fact::Log { event }])?;
            }
        }
        // So that whoever saw the chat's command end can continue it at once.
        loop {
            let change = changed.notified();
            {
                let process = &thread.borrow().state.process;
                if process.proc_num != proc_num || process.ended.is_some() {
                    return Ok(ClientResponse::Done);
                }
            }
            change.await;
        }
    }

    /// Give a thread a message: into the open assignment of a running one, else as a new assignment that
    /// starts its CLI again. `takeover` makes the caller its parent, and wakes a cancelled one.
    async fn converse(
        self: &Rc<Self>,
        asked: &mut Asked,
        request: SpawnRequest,
        may_join: bool,
        takeover: bool,
    ) -> io::Result<ClientResponse> {
        let handle = request.resume.as_deref().unwrap_or_default();
        let thread = self.thread(handle)?;
        if thread.borrow().state.is_chat() {
            return Err(invalid(format!(
                "{handle} is a person's chat, which takes no messages yet. They continue it with \
                 `meridian-next --continue {handle}`"
            )));
        }
        let changed = thread.borrow().changed.clone();
        loop {
            let change = changed.notified();
            {
                let caller = &asked.caller;
                let note = !takeover && !self.is_own(caller, handle)?;
                let mut thread = thread.borrow_mut();
                let state = &thread.state;
                if state.process.cancelling {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                if state.process.ended.is_none() && !state.is_closing() {
                    if takeover {
                        return Err(invalid(format!("{handle} is running; send it a message")));
                    }
                    if !note {
                        check_control(caller, state.process.recipe.as_ref())?;
                    }
                    let id = state.next_id();
                    let assignment = state.open_assignment().map(|it| it.id.clone());
                    let response = ClientResponse::Accepted(Accepted {
                        handle: handle.to_owned(),
                        message: id.clone(),
                        assignment: assignment.unwrap_or_default(),
                        joined: true,
                        note,
                    });
                    let message = Message::new(
                        id,
                        caller.name.clone(),
                        !note && !caller.is_owner(),
                        request.prompt,
                        note.then(|| caller.introduction()),
                        may_join,
                    );
                    let request = asked.record(&response)?;
                    thread.record_request(vec![Fact::Message(message)], request)?;
                    return Ok(response);
                }
                if state.process.ended.is_some() {
                    break;
                }
            }
            // Its CLI is just closing.
            change.await;
            asked.caller = self.identify(&asked.claim)?;
        }
        let proc_num = thread.borrow().state.process.proc_num;
        // Looked at again now: some may have ended since, and it is what the agent is told.
        let leftovers = self.leftovers(&thread).await?;
        asked.caller = self.identify(&asked.claim)?;
        if let Some(answer) = self.repeated(asked)? {
            return Ok(answer);
        }
        if thread.borrow().state.process.proc_num != proc_num {
            return Err(invalid(format!("{handle} was just woken by someone else")));
        }
        self.wake(asked, thread, request, &leftovers, may_join, takeover)
    }

    /// Start an ended thread's CLI again.
    fn wake(
        self: &Rc<Self>,
        asked: &Asked,
        thread: Shared,
        request: SpawnRequest,
        leftovers: &ProcessEnd,
        may_join: bool,
        takeover: bool,
    ) -> io::Result<ClientResponse> {
        let caller = &asked.caller;
        let handle = &thread.borrow().handle.clone();
        let note = !takeover && !self.is_own(caller, handle)?;
        let mut recipe = {
            let thread = thread.borrow();
            let state = &thread.state;
            if takeover && caller.name != "owner" && self.is_below(&caller.name, handle)? {
                return Err(refused(format!("{handle} is above this session")));
            }
            let was_cancelled = state
                .process
                .ended
                .as_ref()
                .is_some_and(|end| end.cancelled);
            if was_cancelled && !takeover {
                return Err(invalid(format!(
                    "{handle} was cancelled; `spawn --continue {handle}` wakes it"
                )));
            }
            let native_id = state.native_id.clone().ok_or_else(|| {
                invalid(format!(
                    "{handle} never got as far as a conversation, so there is nothing to continue"
                ))
            })?;
            let mut recipe = state
                .process
                .recipe
                .clone()
                .ok_or_else(|| invalid("no recipe"))?;
            let granted = state.granted.as_ref().ok_or_else(|| invalid("no limits"))?;
            (recipe.cwd, recipe.limits) = caller.waking_limits(granted, &recipe.cwd, note)?;
            recipe.resume = Some(native_id);
            recipe
        };
        recipe.program = request.program.or(recipe.program);
        recipe.model = request.model.or(recipe.model);
        if !request.args.is_empty() {
            recipe.args = request.args;
        }
        let attempt = self.next_attempt(&thread);
        let response = ClientResponse::Accepted(Accepted {
            handle: handle.to_owned(),
            message: attempt.2.clone(),
            assignment: attempt.2.clone(),
            joined: false,
            note,
        });
        let parent = caller.parent_name();
        let notice = [
            thread.borrow().notice(leftovers)?,
            note.then(|| caller.introduction()),
        ];
        let notice: Vec<_> = notice.into_iter().flatten().collect();
        let start = Start {
            facts: match takeover {
                true => vec![Fact::ThreadAdopted { parent }],
                false => Vec::new(),
            },
            recipe,
            message: Message::new(
                attempt.2.clone(),
                caller.name.clone(),
                !note && !caller.is_owner(),
                request.prompt,
                (!notice.is_empty()).then(|| notice.join("\n\n")),
                may_join,
            ),
            request: asked.record(&response)?,
            env: request.env,
        };
        self.start_process(thread, attempt, start)?;
        Ok(response)
    }

    fn interrupt(&self, asked: &Asked, handle: &str) -> io::Result<ClientResponse> {
        let thread = self.controlled(asked, handle)?;
        let done = ClientResponse::Done;
        {
            let mut thread = thread.borrow_mut();
            if thread.state.is_closing() {
                return Err(invalid(format!("{handle} has nothing left to interrupt")));
            }
            let fact = match thread.state.interrupt_target() {
                Some(command) => Fact::Command { command },
                None => Fact::AssignmentInterrupted,
            };
            thread.record_request(vec![fact], asked.record(&done)?)?;
        }
        self.follow_up();
        Ok(done)
    }

    /// One line, in this thread's journal, covers every process of it and of all below it.
    fn cancel(&self, handle: &str, asked: Option<&Asked>) -> io::Result<()> {
        let target = self.thread(handle)?;
        let mut covers = Vec::new();
        for thread in self.in_memory() {
            let thread = thread.borrow();
            let runs = thread.state.process.ended.is_none();
            if runs && (thread.handle == handle || self.is_below(&thread.handle, handle)?) {
                covers.push((thread.handle.clone(), thread.state.process.proc_num));
            }
        }
        if covers.is_empty() {
            return Ok(());
        }
        let record = asked
            .map(|it| it.record(&ClientResponse::Done))
            .transpose()?;
        let covered = covers.clone();
        target
            .borrow_mut()
            .record_request(vec![Fact::CancelRequested { covers }], record.flatten())?;
        self.mark_cancelled(&covered);
        Ok(())
    }

    /// `spawn done`: a thread may say it of itself.
    fn waive(&self, asked: &Asked, handle: &str) -> io::Result<ClientResponse> {
        if asked.caller.name != handle {
            self.must_be_own(&asked.caller, handle)?;
        }
        let thread = self.thread(handle)?;
        may_control(&asked.caller, &thread)?;
        if thread.borrow().state.open_assignment().is_none() {
            return Err(invalid(format!("{handle} has no open assignment")));
        }
        // First, so that a crash in between leaves the assignment open, and doing it again finishes it.
        for spawn in self.holding(handle) {
            self.cancel(&spawn, None)?;
        }
        let done = ClientResponse::Done;
        let record = asked.record(&done)?;
        thread
            .borrow_mut()
            .record_request(vec![Fact::AssignmentWaived], record)?;
        self.follow_up();
        Ok(done)
    }

    async fn wait(
        &self,
        handle: &str,
        assignment: &str,
        timeout_ms: Option<u64>,
        through_permissions: bool,
    ) -> io::Result<ClientResponse> {
        let thread = self.thread(handle)?;
        let changed = thread.borrow().changed.clone();
        let timeout = async {
            match timeout_ms {
                Some(limit) => sleep(Duration::from_millis(limit)).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(timeout);
        let mut timed_out = false;
        loop {
            let change = changed.notified();
            let reason = {
                let thread = thread.borrow();
                let state = &thread.state;
                match state.status(thread.assignment(assignment)?) {
                    Status::Ok | Status::Failed | Status::Cancelled => Some(WaitEnd::Finished),
                    _ if !state.process.permissions.is_empty() && !through_permissions => {
                        Some(WaitEnd::Permission)
                    }
                    _ if timed_out => Some(WaitEnd::Timeout),
                    _ => None,
                }
            };
            if let Some(reason) = reason {
                let thread = self.describe(&thread, Some(assignment))?;
                return Ok(ClientResponse::Waited { reason, thread });
            }
            tokio::select! {
                () = change => {}
                () = &mut timeout => timed_out = true,
            }
        }
    }

    async fn attach(
        &self,
        asked: &mut Asked,
        handle: &str,
        after: Option<Cursor>,
        connection: &mut Connection<ServerStream>,
    ) -> io::Result<()> {
        self.caught_up(asked, handle).await?;
        let thread = self.may_attach(&asked.caller, handle)?;
        self.follow(&thread, after, connection).await
    }

    /// The thread as of a line, then every line after it, and the thread again whenever it changes.
    async fn follow(
        &self,
        thread: &Shared,
        after: Option<Cursor>,
        connection: &mut Connection<ServerStream>,
    ) -> io::Result<()> {
        let changed = thread.borrow().changed.clone();
        let mut offset = match after {
            Some(_) => 0,
            None => thread.borrow().state.process.read.offset,
        };
        let mut shown = None;
        let mut at = after;
        let mut piece_began = Instant::now();
        loop {
            let change = changed.notified();
            // Taken before the lines are read, so they always reach at least as far as it says.
            let (now, latest) = {
                let thread = thread.borrow();
                (summary(&thread), thread.cursor())
            };
            let last = at.get_or_insert(latest);
            let mut state = match shown.as_ref() == Some(&now) {
                true => None,
                false => Some(self.describe(thread, None)?),
            };
            if shown.is_none()
                && let Some(state) = state.take()
            {
                connection.send(&ClientResponse::Thread(state)).await?;
            }
            shown = Some(now);
            loop {
                let path = thread.borrow().process_file(last.proc_num, "log");
                match LogReader::open(&path, offset) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    log => {
                        let mut log = log?;
                        while let Some(line) = log.next()? {
                            let is_long = line.len() > Room::LINE;
                            let Ok(mut line) = serde_json::from_slice::<Value>(line) else {
                                continue;
                            };
                            let number = line["line"].as_u64().unwrap_or(0);
                            if number > last.line {
                                last.line = number;
                                let proc_num = last.proc_num;
                                if is_long {
                                    Room::new(Room::LINE).fit_value(&mut line, &path);
                                }
                                let line = ClientResponse::Line { proc_num, line };
                                connection.send(&line).await?;
                            }
                            if piece_began.elapsed() > PIECE {
                                yield_now().await;
                                piece_began = Instant::now();
                            }
                        }
                        offset = log.offset;
                    }
                }
                if last.proc_num >= latest.proc_num {
                    break;
                }
                // A later process means that this one's log is complete.
                *last = Cursor {
                    proc_num: last.proc_num + 1,
                    line: 0,
                };
                offset = 0;
            }
            if let Some(state) = state {
                connection.send(&ClientResponse::Thread(state)).await?;
            }
            tokio::select! {
                () = change => {}
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            }
        }
    }
}

/// What a watcher is told of when it changes. The lines say the rest.
fn summary(thread: &Thread) -> (Option<String>, Status, bool) {
    let latest = thread.state.assignments.last();
    let ended = thread.state.process.ended.is_some();
    (latest.map(|it| it.id.clone()), thread.status(latest), ended)
}

fn may_control(caller: &Caller, thread: &Shared) -> io::Result<()> {
    let thread = thread.borrow();
    match thread.state.process.ended {
        None => check_control(caller, thread.state.process.recipe.as_ref()),
        Some(_) => Ok(()),
    }
}

fn check_control(caller: &Caller, recipe: Option<&Recipe>) -> io::Result<()> {
    recipe.map_or(Ok(()), |recipe| caller.may_control(&recipe.limits))
}
