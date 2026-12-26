//! What clients ask for. Who asks is settled once, in `identify`; each request then checks what it
//! needs of its caller before anything is journaled.

use super::process::Start;
use super::state::{Fact, Message, Recipe, RequestRecord};
use super::thread::{LogReader, write_whole};
use super::{Daemon, Shared, refusal, runs_an_older_build};
use crate::limits::{Caller, Claim, refused};
use crate::platform::ServerStream;
use crate::transport::{Connection, error, hash};
use crate::wire::{
    Accepted, BUILD, ClientHello, ClientRequest, ClientResponse, CommandKind, Cursor, SpawnRequest,
    Status, ThreadState, WaitEnd,
};
use crate::worker::Driver;
use serde::de::IgnoredAny;
use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tokio::time::sleep;

/// Who asks, and the key that makes asking again safe.
struct Asked {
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

impl Daemon {
    pub async fn serve_client(
        self: Rc<Self>,
        mut connection: Connection<ServerStream>,
        hello: ClientHello,
    ) -> io::Result<()> {
        let asked = match self.identify(hello.claim) {
            Ok(caller) => Asked {
                caller,
                key: hello.key,
                input_hash: input_hash(&hello.request)?,
            },
            Err(error) => return connection.send(&refusal(&error)).await,
        };
        let response = match hello.request {
            ClientRequest::DaemonStop => {
                connection.send(&ClientResponse::Stopping).await?;
                self.stop.notify_one();
                // The caller sees the connection close when this daemon has stopped.
                return std::future::pending().await;
            }
            ClientRequest::Attach { handle, after } => {
                match self.may_attach(&asked.caller, &handle) {
                    Ok(thread) => return self.follow(&thread, after, &mut connection).await,
                    Err(error) => Err(error),
                }
            }
            ClientRequest::Wait {
                handle,
                prompt,
                timeout_ms,
                through_permissions,
            } => {
                let waited = self.wait(&handle, &prompt, timeout_ms, through_permissions);
                tokio::select! {
                    waited = waited => waited,
                    // The caller left.
                    _ = connection.receive::<IgnoredAny>() => return Ok(()),
                }
            }
            request => self.perform(&asked, request).await,
        };
        let response = response.unwrap_or_else(|error| refusal(&error));
        connection.send(&response).await
    }

    fn identify(&self, claim: Claim) -> io::Result<Caller> {
        let token = match claim {
            Claim::Owner => return Ok(Caller::owner()),
            Claim::Python(caller) => return Ok(Caller::python(caller)),
            Claim::Token(token) => token,
        };
        let unknown = || refused("this session's token isn't one of this Meridian's");
        let (handle, proc_num) = self.key.read_token(&token).ok_or_else(unknown)?;
        let thread = self.threads.borrow().get(&handle).cloned();
        let ended = || refused("this session's process has ended, and its token with it");
        let thread = thread.ok_or_else(ended)?;
        let thread = thread.borrow();
        if thread.state.proc_num != proc_num || thread.state.ended.is_some() {
            return Err(ended());
        }
        if thread.state.cancelling {
            return Err(refused("this session was cancelled"));
        }
        let recipe = thread.state.recipe.as_ref().ok_or_else(unknown)?;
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
            Some((_, answer)) => Ok(Some(serde_json::from_str(&answer)?)),
            None => Ok(None),
        }
    }

    async fn perform(
        self: &Rc<Self>,
        asked: &Asked,
        request: ClientRequest,
    ) -> io::Result<ClientResponse> {
        if let Some(answer) = self.repeated(asked)? {
            return Ok(answer);
        }
        match request {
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
            ClientRequest::Show { handle, prompt } => {
                let thread = self.thread(&handle)?;
                self.describe(&thread, prompt.as_deref())
                    .map(|it| ClientResponse::Thread(Box::new(it)))
            }
            ClientRequest::Answer {
                handle,
                request_id,
                allow,
                message,
            } => {
                let thread = self.controlled(asked, &handle)?;
                let mut thread = thread.borrow_mut();
                let open = thread.state.permissions.iter();
                if !open.clone().any(|it| it.id == request_id) {
                    return Err(invalid(format!(
                        "{handle} has no open permission request {request_id}"
                    )));
                }
                if !thread.state.takes("answer") {
                    return Err(runs_an_older_build());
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
            ClientRequest::Stop { handle } => self.stop_turn(asked, &handle),
            ClientRequest::Cancel { handle } => {
                self.must_be_own(&asked.caller, &handle)?;
                self.cancel(&handle, Some(asked))?;
                Ok(ClientResponse::Done)
            }
            ClientRequest::Done { handle } => self.waive(asked, &handle),
            ClientRequest::Ping => Ok(ClientResponse::Pong {
                build: BUILD.to_owned(),
                pid: std::process::id(),
            }),
            ClientRequest::Wait { .. }
            | ClientRequest::Attach { .. }
            | ClientRequest::DaemonStop => unreachable!("served by serve_client"),
        }
    }

    fn describe(&self, thread: &Shared, prompt: Option<&str>) -> io::Result<ThreadState> {
        let thread = thread.borrow();
        thread.describe(prompt, self.holding(&thread.handle))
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
        if thread.borrow().state.ended.is_some() {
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

    pub fn read_input(&self, name: &str) -> io::Result<String> {
        fs::read_to_string(self.inputs().join(name))
    }

    fn inputs(&self) -> PathBuf {
        let state = self.home.root.join("state");
        state.join("projects").join(super::PROJECT).join("inputs")
    }

    fn spawn(self: &Rc<Self>, asked: &Asked, request: SpawnRequest) -> io::Result<ClientResponse> {
        let harness = request.harness.ok_or_else(|| invalid("no harness"))?;
        Driver::for_harness(&harness, request.program.is_some())?;
        let cwd = fs::canonicalize(&request.cwd)?;
        let limits = asked.caller.child_limits(&cwd)?;
        let system_prompt = request.system_prompt.map(|text| self.keep_input(&text));
        let number = self.last_number.get() + 1;
        self.last_number.set(number);
        let thread = self.unread_thread(super::PROJECT, number);
        let handle = thread.handle.clone();
        let thread = Rc::new(RefCell::new(thread));
        let attempt = self.next_attempt(&thread);
        let accepted = Accepted {
            handle: handle.clone(),
            message: attempt.2.clone(),
            prompt: attempt.2.clone(),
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

    /// Give a thread a message: into the open prompt of a running one, else as a new prompt that
    /// starts its CLI again. `takeover` makes the caller its parent, and wakes a cancelled one.
    async fn converse(
        self: &Rc<Self>,
        asked: &Asked,
        request: SpawnRequest,
        may_join: bool,
        takeover: bool,
    ) -> io::Result<ClientResponse> {
        let caller = &asked.caller;
        let handle = request.resume.as_deref().unwrap_or_default();
        let thread = self.thread(handle)?;
        let note = !takeover && !self.is_own(caller, handle)?;
        let owed = !note && !caller.is_owner();
        let changed = thread.borrow().changed.clone();
        loop {
            let change = changed.notified();
            {
                let mut thread = thread.borrow_mut();
                let state = &thread.state;
                if state.cancelling {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                if state.ended.is_none() && !state.is_closing() {
                    if takeover {
                        return Err(invalid(format!("{handle} is running; send it a message")));
                    }
                    if !note {
                        check_control(caller, state.recipe.as_ref())?;
                    }
                    if state.authorized.is_some() {
                        if !state.takes("message") {
                            return Err(runs_an_older_build());
                        }
                        let id = state.next_id();
                        let prompt = state.open_prompt().map(|it| it.id.clone());
                        let response = ClientResponse::Accepted(Accepted {
                            handle: handle.to_owned(),
                            message: id.clone(),
                            prompt: prompt.unwrap_or_default(),
                            joined: true,
                            note,
                        });
                        let name = caller.name.clone();
                        let message = Message::new(id, name, owed, request.prompt, None, may_join);
                        let request = asked.record(&response)?;
                        thread.record_request(vec![Fact::Message(message)], request)?;
                        return Ok(response);
                    }
                }
                if state.ended.is_some() {
                    break;
                }
            }
            // Its worker hasn't said yet what it understands, or its CLI is just closing.
            change.await;
        }
        let (proc_num, mut recipe) = {
            let thread = thread.borrow();
            let state = &thread.state;
            if state.unreadable {
                let problem = format!("{handle} needs a newer Meridian");
                return Err(error(io::ErrorKind::Unsupported, problem));
            }
            if takeover && caller.name != "owner" && self.is_below(&caller.name, handle)? {
                return Err(refused(format!("{handle} is above this session")));
            }
            let was_cancelled = state.ended.as_ref().is_some_and(|end| end.cancelled);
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
            let mut recipe = state.recipe.clone().ok_or_else(|| invalid("no recipe"))?;
            let granted = state.granted.as_ref().ok_or_else(|| invalid("no limits"))?;
            recipe.limits = caller.waking_limits(granted, &recipe.cwd, note)?;
            recipe.resume = Some(native_id);
            (state.proc_num, recipe)
        };
        // Looked at again now: some may have ended since, and it is what the agent is told.
        let leftovers = self.leftovers(&thread).await?;
        if let Some(answer) = self.repeated(asked)? {
            return Ok(answer);
        }
        if thread.borrow().state.proc_num != proc_num {
            return Err(invalid(format!("{handle} was just woken by someone else")));
        }
        recipe.program = request.program.or(recipe.program);
        recipe.model = request.model.or(recipe.model);
        if !request.args.is_empty() {
            recipe.args = request.args;
        }
        let attempt = self.next_attempt(&thread);
        let response = ClientResponse::Accepted(Accepted {
            handle: handle.to_owned(),
            message: attempt.2.clone(),
            prompt: attempt.2.clone(),
            joined: false,
            note,
        });
        let parent = caller.parent_name();
        let start = Start {
            facts: match takeover {
                true => vec![Fact::ThreadAdopted { parent }],
                false => Vec::new(),
            },
            recipe,
            message: Message::new(
                attempt.2.clone(),
                caller.name.clone(),
                owed,
                request.prompt,
                thread.borrow().notice(&leftovers)?,
                may_join,
            ),
            request: asked.record(&response)?,
            env: request.env,
        };
        self.start_process(thread, attempt, start)?;
        Ok(response)
    }

    fn stop_turn(&self, asked: &Asked, handle: &str) -> io::Result<ClientResponse> {
        let thread = self.controlled(asked, handle)?;
        let done = ClientResponse::Done;
        {
            let mut thread = thread.borrow_mut();
            if thread.state.is_closing() {
                return Err(invalid(format!("{handle} has nothing left to stop")));
            }
            let fact = match thread.state.stop_target() {
                Some(command) if thread.state.takes("stop") => Fact::Command { command },
                Some(_) if thread.state.authorized.is_none() => {
                    return Err(invalid(format!("{handle} is only just starting")));
                }
                Some(_) => return Err(runs_an_older_build()),
                None => Fact::PromptStopped,
            };
            thread.record_request(vec![fact], asked.record(&done)?)?;
        }
        self.review(&thread)?;
        Ok(done)
    }

    /// One line, in this thread's journal, covers every process of it and of all below it.
    fn cancel(&self, handle: &str, asked: Option<&Asked>) -> io::Result<()> {
        let target = self.thread(handle)?;
        let mut covers = Vec::new();
        for thread in self.in_memory() {
            let thread = thread.borrow();
            let runs = thread.state.ended.is_none();
            if runs && (thread.handle == handle || self.is_below(&thread.handle, handle)?) {
                covers.push((thread.handle.clone(), thread.state.proc_num));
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
        if thread.borrow().state.open_prompt().is_none() {
            return Err(invalid(format!("{handle} has no open prompt")));
        }
        // First, so that a crash in between leaves the prompt open, and doing it again finishes it.
        for spawn in self.holding(handle) {
            self.cancel(&spawn, None)?;
        }
        let done = ClientResponse::Done;
        let record = asked.record(&done)?;
        thread
            .borrow_mut()
            .record_request(vec![Fact::PromptWaived], record)?;
        self.review(&thread)?;
        Ok(done)
    }

    async fn wait(
        &self,
        handle: &str,
        prompt: &str,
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
            let state = self.describe(&thread, Some(prompt))?;
            let reason = match state.status {
                Status::Ok | Status::Failed | Status::Cancelled => Some(WaitEnd::Finished),
                Status::NeedsUpgrade => Some(WaitEnd::NeedsUpgrade),
                _ if !state.permissions.is_empty() && !through_permissions => {
                    Some(WaitEnd::Permission)
                }
                _ if timed_out => Some(WaitEnd::Timeout),
                _ => None,
            };
            if let Some(reason) = reason {
                let thread = Box::new(state);
                return Ok(ClientResponse::Waited { reason, thread });
            }
            tokio::select! {
                () = change => {}
                () = &mut timeout => timed_out = true,
            }
        }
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
            None => thread.borrow().state.read.offset,
        };
        let mut shown = None;
        let mut at = after;
        loop {
            let change = changed.notified();
            // Taken before the lines are read, so they always reach at least as far as it says.
            let state = self.describe(thread, None)?;
            let latest = state.cursor;
            let last = at.get_or_insert(latest);
            if shown.is_none() {
                shown = Some(summary(&state));
                let first = ClientResponse::Thread(Box::new(state.clone()));
                connection.send(&first).await?;
            }
            loop {
                let path = thread.borrow().process_file(last.proc_num, "log");
                match LogReader::open(&path, offset) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    log => {
                        let mut log = log?;
                        while let Some(line) = log.next()? {
                            let line: serde_json::Value = serde_json::from_slice(line)?;
                            let number = line["line"].as_u64().unwrap_or(0);
                            if number > last.line {
                                last.line = number;
                                let proc_num = last.proc_num;
                                let line = ClientResponse::Line { proc_num, line };
                                connection.send(&line).await?;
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
            let now = Some(summary(&state));
            if shown != now {
                shown = now;
                connection
                    .send(&ClientResponse::Thread(Box::new(state)))
                    .await?;
            }
            tokio::select! {
                () = change => {}
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            }
        }
    }
}

/// What a watcher is told of when it changes. The lines say the rest.
fn summary(state: &ThreadState) -> (String, Status, bool) {
    (state.prompt.clone(), state.status, state.ended)
}

fn may_control(caller: &Caller, thread: &Shared) -> io::Result<()> {
    let thread = thread.borrow();
    match thread.state.ended {
        None => check_control(caller, thread.state.recipe.as_ref()),
        Some(_) => Ok(()),
    }
}

fn check_control(caller: &Caller, recipe: Option<&Recipe>) -> io::Result<()> {
    recipe.map_or(Ok(()), |recipe| caller.may_control(&recipe.limits))
}
