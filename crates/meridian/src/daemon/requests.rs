//! What clients ask for. `identify` settles who asks, and does so again after every wait: a cancel may
//! have come meanwhile. Each request then checks what it needs of its caller, and nothing may `await`
//! between those checks and the journal.
//!
//! **A message to a closing CLI isn't accepted until the old CLI is gone.** So when the daemon is replaced meanwhile,
//! the client asks the next one again, environment included, and nothing is lost. One whose client leaves first is
//! dropped, with nothing journaled.

use super::fork::Copied;
use super::launch::{
    Profile, Wanted, check_description, check_headless, is_model_of, tui_instructions,
};
use super::live::Look;
use super::process::{SERVER_ENDED, Start, tui_attempt};
use super::remote::Via;
use super::room::Room;
use super::settings::Project;
use super::state::{
    Created, Fact, Message, ProcessEnd, ProcessState, Recipe, ReportTo, RequestRecord, Runs,
    Server, server_ended,
};
use super::thread::{LogReader, PIECE, Thread};
use super::views::Listing;
use super::{Daemon, Shared, refusal};
use crate::limits::{Authority, Caller, Origin, PROXY_SECRET_VARIABLE, refused, with_configured};
use crate::registry::{OperationSpec, lookup};
use crate::transport::{Connection, error, hash, is_random_id, random_uuid};
use crate::wire::{
    Accepted, BUILD, ChatLaunch, ChatStartRequest, ClientHello, ClientRequest, ClientResponse,
    CommandKind, Cursor, ForkOf, NewSpawn, OperationSchemas, RemoteScope, SpawnFrom, SpawnRequest,
    Status, Task, ThreadState, WaitEnd,
};
use meridian_engine::LaunchMode;
use meridian_engine::adapter::{
    HarnessKind, TuiPlan, TuiRequest, TuiServer, capabilities, plan_tui, refuses_message,
};
use meridian_engine::events::HarnessEvent;
use serde::de::IgnoredAny;
use serde_json::Value;
use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::{spawn_local, yield_now};
use tokio::time::{Instant as Moment, interval_at, sleep, timeout};

/// How often whoever waits for a spawn elsewhere has that machine asked how it stands.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// As JSON. A shim has to be given it in one line, with what Meridian tells the agent before it.
const LONGEST_MESSAGE: usize = 3 << 20;

/// Who asks, and the key that makes asking again safe.
pub struct Asked {
    pub via: Via,
    pub origin: Origin,
    /// As of the last wait.
    pub caller: Caller,
    /// What is asked for, and of which thread.
    pub operation: &'static OperationSpec,
    pub target: Option<String>,
    /// The assignment that another machine's start began, when that machine named its key. Whatever the thread does
    /// since isn't that machine's to act upon ([`Daemon::permit`]).
    pub begun: Option<String>,
    /// The ID of the other machine that is to run the new spawn.
    pub runs_on: Option<String>,
    forced: bool,
    key: Option<String>,
    input_hash: String,
}

impl Asked {
    /// For the journal entry that is the request's effect.
    pub fn record(&self, response: &ClientResponse) -> io::Result<Option<RequestRecord>> {
        let Some(key) = &self.key else {
            return Ok(None);
        };
        Ok(Some(RequestRecord {
            caller: self.requester(),
            key: key.clone(),
            input_hash: self.input_hash.clone(),
            answer: serde_json::to_value(response)?,
        }))
    }

    /// Whose request key it is. That of a start is its machine's, whoever there asked for it and whoever asks after it.
    fn requester(&self) -> String {
        match &self.caller.machine {
            Some(it) if self.operation.remote_scope == RemoteScope::Spawn => it.machine_id.clone(),
            _ => self.caller.key(),
        }
    }

    /// What names a start for good, on both machines: the ID of the one that asks, and its key.
    pub fn start_id(&self) -> io::Result<(String, String)> {
        let machine = self.caller.machine.as_ref();
        let id = machine.and_then(|it| Some((it.machine_id.clone(), self.key.clone()?)));
        id.ok_or_else(|| invalid("a start comes from another machine, with a key"))
    }
}

/// What to give a thread.
struct Delivery {
    text: String,
    may_join: bool,
    env: Vec<(String, String)>,
    /// `spawn --continue`: it makes the caller the thread's parent, and wakes a cancelled one. Absent for a
    /// message.
    takeover: Option<Takeover>,
}

/// What a continued spawn is started with instead of what it had.
struct Takeover {
    program: Option<PathBuf>,
    args: Vec<String>,
    model: Option<String>,
    work: Option<String>,
}

/// What a new spawn is started by, as it was when it was asked for.
pub struct Prepared {
    pub project: Project,
    pub source: Source,
    pub warnings: Vec<String>,
}

/// Where its recipe comes from.
pub enum Source {
    New(NewSpawn, Option<Box<Profile>>),
    Copy(Box<Copied>),
}

/// Of the request without its environment, which may be secret and may differ when it is repeated.
fn input_hash(request: &ClientRequest, runs_on: Option<&str>) -> io::Result<String> {
    // Its key is random and only ever means one input. Either machine may have another build by the time that it is asked
    // for again, which could write the same input in another way.
    if let ClientRequest::RemoteStart(_) = request {
        return Ok(String::new());
    }
    let mut request = serde_json::to_value(request)?;
    if let Some(fields) = request.as_object_mut() {
        fields.remove("env");
    }
    Ok(hash(format!("{}{request}", runs_on.unwrap_or_default())))
}

pub fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

impl Daemon {
    /// Who asks for what. The request comes to name a thread by its handle, whatever Python Meridian called it.
    pub async fn asked(
        &self,
        hello: &mut ClientHello,
        via: Via,
        runs_on: Option<String>,
    ) -> io::Result<Asked> {
        self.learn_conversation(&hello.origin).await?;
        let operation = lookup(hello.request.wire_op()).expect("every request has a row");
        let caller = self.identify(&via, &hello.origin, operation)?;
        let input_hash = input_hash(&hello.request, runs_on.as_deref())?;
        if let ClientRequest::Spawn(SpawnRequest {
            from: SpawnFrom::Fork(fork @ ForkOf::Caller),
            ..
        }) = &mut hello.request
        {
            let own = caller.handle().ok_or_else(|| {
                invalid(
                    "say which conversation to fork, such as `spawn --fork c12`: only one that Meridian started can \
                     leave that out, for its own",
                )
            })?;
            *fork = ForkOf::Thread(own.to_owned());
        }
        let begun = self.find_start(&caller, &mut hello.request)?;
        let target = hello.request.target_mut().map(|target| {
            if let Some(handle) = self.index.resolve_handle(target)? {
                *target = handle;
            }
            io::Result::Ok(target.clone())
        });
        Ok(Asked {
            via,
            origin: hello.origin.clone(),
            caller,
            operation,
            target: target.transpose()?,
            begun,
            runs_on,
            forced: hello.request.is_forced(),
            key: hello.key.clone(),
            input_hash,
        })
    }

    /// **Another machine names what it had started here by the key of that start, whatever it asks about it.** A handle
    /// and an assignment's ID are counted, so after a restore they come again and mean something else. Here the
    /// request comes to name the thread. Returns the assignment, unless the request itself says which one it is about.
    fn find_start(
        &self,
        caller: &Caller,
        request: &mut ClientRequest,
    ) -> io::Result<Option<String>> {
        let target = request.target_mut();
        let Some(target) = target.filter(|it| caller.machine.is_some() && is_random_id(it)) else {
            return Ok(None);
        };
        let accepted = self.begun(caller, target)?;
        *target = accepted.handle;
        match request {
            ClientRequest::Show { assignment, .. } => *assignment = Some(accepted.assignment),
            ClientRequest::Wait { assignment, .. } => *assignment = accepted.assignment,
            _ => return Ok(Some(accepted.assignment)),
        }
        Ok(None)
    }

    /// One request, from here or from another machine.
    pub async fn serve_client<S: AsyncRead + AsyncWrite + Unpin>(
        self: Rc<Self>,
        connection: &mut Connection<S>,
        mut hello: ClientHello,
        via: Via,
        runs_on: Option<String>,
    ) -> io::Result<()> {
        let mut asked = match self.asked(&mut hello, via, runs_on).await {
            Ok(asked) => asked,
            Err(error) => return connection.send(&refusal(&error)).await,
        };
        let response = match hello.request {
            ClientRequest::DaemonStop if self.permit(&asked).is_ok() => {
                connection.send(&ClientResponse::Stopping).await?;
                self.stop.notify_one();
                // The caller sees the connection close when this daemon has stopped.
                return std::future::pending().await;
            }
            ClientRequest::Attach { handle, after } => {
                match self.attach(&mut asked, &handle, after, connection).await {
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
        let mut response = response.unwrap_or_else(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                self.note_refusal(&asked, &error);
            }
            refusal(&error)
        });
        self.name_for(&asked, &mut response);
        match connection.send(&response).await {
            // Said rather than broken off, or the client would ask again and again.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                connection.send(&refusal(&error)).await
            }
            sent => sent,
        }
    }

    /// Another machine's daemon does it for its own clients.
    fn name_for(&self, asked: &Asked, response: &mut ClientResponse) {
        if matches!(asked.via, Via::Local) {
            self.name_threads(response, None);
        }
    }

    /// Whether the caller may ask for this at all, by the registry. Nothing may `await` between this and what
    /// it allows.
    pub fn permit(&self, asked: &Asked) -> io::Result<()> {
        self.must_be_current(asked)?;
        let is_own = |handle: &str| self.is_below(handle, &asked.caller.key());
        let policy = asked.operation.caller_policy;
        let target = asked.target.as_deref();
        policy.check(&asked.caller, target, asked.forced, is_own)
    }

    /// The thread that asks, if one does.
    pub fn calling_thread(&self, asked: &Asked) -> Option<Shared> {
        self.threads.borrow().get(asked.caller.handle()?).cloned()
    }

    /// In the journal of the thread that asked, for its person to see.
    pub fn note_refusal(&self, asked: &Asked, why: &io::Error) {
        let Some(caller) = self.calling_thread(asked) else {
            return;
        };
        let target = asked.target.as_deref();
        let mut caller = caller.borrow_mut();
        let noted = caller.refuse(asked.operation.name, target, &why.to_string());
        if let Err(error) = noted {
            super::daemon_log!("can't write {}'s journal: {error}", caller.handle);
        }
    }

    /// Before an answer that took a while: another machine's owner may have been shut out meanwhile.
    fn admit(&self, asked: &mut Asked) -> io::Result<()> {
        match asked.via {
            Via::Local => Ok(()),
            Via::Machine { .. } => self.identify_again(asked),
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
        self.identify_again(asked)?;
        Ok(())
    }

    /// Whether a conversation still works in a chat that has left it, only that chat's log says.
    async fn catch_up_chats(&self) -> io::Result<()> {
        let has_server = |it: &Shared| it.borrow().state.running().any(ProcessState::has_server);
        for thread in self.in_memory().into_iter().filter(has_server) {
            self.read_out(&thread).await?;
        }
        Ok(())
    }

    /// The first attempt's answer, when this is a repeated one.
    pub fn repeated(&self, asked: &Asked) -> io::Result<Option<ClientResponse>> {
        let Some(key) = &asked.key else {
            return Ok(None);
        };
        match self.index.request(&asked.requester(), key)? {
            Some((hash, _)) if hash != asked.input_hash => {
                Err(invalid("this request key was used for something else"))
            }
            Some((_, answer)) => Ok(Some(serde_json::from_str(&answer)?)),
            None => Ok(None),
        }
    }

    async fn perform(
        self: &Rc<Self>,
        asked: &mut Asked,
        request: ClientRequest,
    ) -> io::Result<ClientResponse> {
        // It looks for what became of it by itself: an error here would be taken for its end.
        if let ClientRequest::RemoteStart(start) = request {
            return self.start_for(asked, *start).await;
        }
        if asked.operation.needs_log
            && let Some(handle) = asked.target.clone()
        {
            self.caught_up(asked, &handle).await?;
        }
        if let ClientRequest::ChatStart(ChatStartRequest {
            resume: Some(_), ..
        }) = &request
        {
            self.catch_up_chats().await?;
            self.identify_again(asked)?;
        }
        match self.repeated(asked)? {
            Some(ClientResponse::ChatLaunch(launch)) => {
                let ClientRequest::ChatStart(request) = &request else {
                    return Err(invalid("this request key was used for something else"));
                };
                let project = self.project_of(&self.thread(&launch.handle)?)?;
                let project = project.with_variables(&asked.caller, &request.env)?;
                return self.complete(asked, launch, &project).await;
            }
            Some(ClientResponse::Accepted(accepted)) if asked.runs_on.is_some() => {
                return self.first_answer(accepted).await;
            }
            Some(answer) => return Ok(answer),
            None => {}
        }
        if let ClientRequest::Spawn(SpawnRequest {
            task: Task { prompt: text, .. },
            ..
        })
        | ClientRequest::Message { text, .. } = &request
            && serde_json::to_vec(text)?.len() > LONGEST_MESSAGE
        {
            return Err(invalid(
                "a message may have 3 MiB at most. Put it in a file and name that",
            ));
        }
        self.permit(asked)?;
        // The door has sent such a request on, unless it came from a third machine.
        if goes_to_runner(&request)
            && let Some(handle) = &asked.target
            && let Some((machine, _)) = self.runs_there(handle)
        {
            let name = self.machine_name(&machine);
            return Err(invalid(format!(
                "{handle} runs on {name}. Ask from the machine that started it, or from {name}"
            )));
        }
        match request {
            ClientRequest::ChatStart(request) => self.chat(asked, request).await,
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
            ClientRequest::Spawn(SpawnRequest { task, from, env }) => {
                match (from, &asked.runs_on) {
                    (SpawnFrom::New(new), None) => self.new_spawn(asked, task, new, env).await,
                    (SpawnFrom::New(new), Some(machine)) => {
                        let accepted = self.begin_there(asked, machine, task, new, &env)?;
                        self.first_answer(accepted).await
                    }
                    (SpawnFrom::Fork(ForkOf::Thread(parent)), _) => {
                        self.fork(asked, task, &parent, env)
                    }
                    (SpawnFrom::Fork(ForkOf::Caller), _) => {
                        unreachable!("`asked` names the caller's thread")
                    }
                    (SpawnFrom::Continued(continued), _) => {
                        let delivery = Delivery {
                            text: task.prompt,
                            may_join: true,
                            env,
                            takeover: Some(Takeover {
                                program: continued.program,
                                args: continued.args,
                                model: continued.model,
                                work: task.work,
                            }),
                        };
                        self.converse(asked, &continued.handle, delivery).await
                    }
                }
            }
            ClientRequest::Message {
                handle,
                text,
                may_join,
                env,
            } => {
                let delivery = Delivery {
                    text,
                    may_join,
                    env,
                    takeover: None,
                };
                self.converse(asked, &handle, delivery).await
            }
            ClientRequest::Show { handle, assignment } => {
                self.look_there(&handle).await?;
                self.identify_again(asked)?;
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
                let waited = self.wait(&handle, &assignment, timeout_ms, through_permissions);
                let (reason, thread) = waited.await?;
                self.admit(asked)?;
                Ok(ClientResponse::Waited {
                    reason,
                    thread,
                    caller_moved: self.has_moved(asked),
                })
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
            ClientRequest::Cancel {
                handle,
                give_up: true,
            } => self.give_up(asked, &handle),
            ClientRequest::Cancel { handle, .. } => {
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
                supervised: self.supervised,
            }),
            ClientRequest::Live {
                project_root,
                global,
                machine,
                local,
                refresh,
            } => {
                let look = Look {
                    global,
                    machine,
                    local,
                    refresh,
                };
                let scope = self.scope(asked, None, project_root, global)?;
                let who = asked.caller.who.clone();
                Ok(ClientResponse::Threads(self.live(who, scope, look).await?))
            }
            ClientRequest::ThreadListSummary => {
                let everything = self.scope(asked, None, None, true)?;
                // What another one runs is that one's to say.
                let list = self.list_live(&everything, |machine| machine.is_none())?;
                Ok(ClientResponse::Threads(list))
            }
            ClientRequest::SpawnList {
                project,
                project_root,
                view,
                limit,
                global,
                work,
                status,
            } => {
                let scope = self.scope(asked, project, project_root, global)?;
                let listing = Listing {
                    view,
                    limit,
                    global,
                    work,
                    status,
                };
                let threads = self.list_spawns(scope, listing)?;
                Ok(ClientResponse::Threads(threads))
            }
            ClientRequest::WorkList { project_root, done } => {
                let list = self.list_work(asked, project_root, done).await?;
                Ok(ClientResponse::Work(list))
            }
            ClientRequest::Standing { project_root, work } => {
                let orders = self.standing(asked, project_root, work).await?;
                Ok(ClientResponse::Standing(orders))
            }
            ClientRequest::ConfigReload {
                project_root,
                force,
                dry_run,
            } => {
                self.reload_configuration(asked, project_root, force, dry_run)
                    .await
            }
            ClientRequest::ConfigShow { project_root, all } => {
                let shown = self.show_configuration(&asked.caller, project_root, all)?;
                Ok(ClientResponse::ConfigShown(shown))
            }
            ClientRequest::ConfigGet { project_root, key } => {
                let setting = self.show_setting(&asked.caller, project_root, &key)?;
                Ok(ClientResponse::ConfigSetting(setting))
            }
            ClientRequest::Schema { op_name } => {
                Ok(ClientResponse::Schemas(schemas(op_name.as_deref())?))
            }
            ClientRequest::HubEnroll {
                url,
                token,
                ca_cert,
            } => self.enroll(&url, &token, ca_cert).await,
            ClientRequest::HubJoin {
                url,
                hub_id,
                ca_cert,
            } => self.join(&url, &hub_id, ca_cert).await,
            ClientRequest::HubLeave => self.leave().await,
            ClientRequest::HubStatus => self.show_status(&asked.caller),
            ClientRequest::HubList => self.list_machines(),
            ClientRequest::HubReconnect => self.reconnect().await,
            ClientRequest::HubCandidate { machine } => self.candidate(&machine),
            ClientRequest::HubTrust {
                machine,
                fingerprint,
                replace,
            } => self.trust(&machine, &fingerprint, replace),
            ClientRequest::HubTrustAll => self.trust_all(),
            ClientRequest::HubDistrust { machine } => self.distrust(&machine),
            ClientRequest::HubDrain { retire_at } => self.drain(retire_at),
            ClientRequest::HubCancelDrain => self.cancel_drain(),
            ClientRequest::RemoteCancel { start } => self.cancel_for(asked, &start),
            ClientRequest::RemoteKnown { start } => self.known_for(asked, &start),
            ClientRequest::RemoteReport {
                handle,
                start,
                state,
            } => self.take_report(asked, &handle, &start, &state),
            ClientRequest::RemoteStart(_)
            | ClientRequest::Attach { .. }
            | ClientRequest::DaemonStop
            | ClientRequest::ReportConversation { .. } => {
                unreachable!("answered before")
            }
        }
    }

    pub fn describe(
        &self,
        thread: &Shared,
        assignment: Option<&str>,
    ) -> io::Result<Box<ThreadState>> {
        let mut state = self.stands(&thread.borrow(), assignment)?;
        self.last_told.update(|it| it + 1);
        state.sequence = Some(self.last_told.get());
        Ok(state)
    }

    fn stands(&self, thread: &Thread, assignment: Option<&str>) -> io::Result<Box<ThreadState>> {
        if let Some(id) = assignment
            && let Some(state) = thread.left_behind(id)?
        {
            return Ok(state);
        }
        let handle = &thread.handle;
        let mut state = thread.describe(assignment, self.holding(handle))?;
        state.conflicted_with = self.conflicts(handle);
        if let Some(covers) = &thread.state.cancel {
            // Its own may be gone, while it still waits for one below it, perhaps one on a machine that is away.
            let left = covers.iter().filter(|it| it.0 != *handle);
            let left = left.filter(|(it, proc_num)| self.is_running(it, *proc_num));
            state.waiting_for = left.map(|it| it.0.clone()).collect();
        }
        self.describe_there(thread, &mut state)?;
        if thread.state.is_chat() {
            // Whichever TUI shows it, or none, though its own may run on elsewhere.
            if !self.open_in(handle).is_empty() {
                if thread.state.process.ended.is_some() {
                    state.reason = None;
                }
                (state.status, state.ended) = (Status::Running, false);
                (state.exit_code, state.exit_signal) = (None, None);
            } else if thread.state.process.ended.is_none() {
                (state.status, state.reason, state.ended) = (Status::Ok, None, true);
                (state.exit_code, state.exit_signal) = (None, None);
                let shown = thread.state.process.shown.as_ref();
                state.moved_to = shown.map(|it| it.thread.clone());
            }
        }
        Ok(Box::new(state))
    }

    /// A second program in a conversation would write over what the first one does there.
    fn must_be_free(&self, handle: &str) -> io::Result<()> {
        let open_in = self.open_in(handle);
        let Some(other) = open_in.iter().find(|it| *it != handle) else {
            if !open_in.is_empty() {
                return Err(invalid(format!("{handle} is still running")));
            }
            return match self.working_in(handle) {
                None => Ok(()),
                Some(other) => Err(invalid(format!(
                    "{handle} still has an execution running in another process, that of the chat that \
                     began as {other}. Try again once it is done"
                ))),
            };
        };
        Err(invalid(format!(
            "{handle} is open already: it is on the screen of the chat that began as {other}"
        )))
    }

    pub fn is_own(&self, caller: &Caller, handle: &str) -> io::Result<bool> {
        Ok(caller.is_owner() || self.is_below(handle, &caller.key())?)
    }

    /// A running thread, within the caller's limits.
    fn controlled(&self, asked: &Asked, handle: &str) -> io::Result<Shared> {
        let thread = self.thread(handle)?;
        may_control(&asked.caller, &thread.borrow())?;
        if thread.borrow().state.process.ended.is_some() {
            return Err(invalid(format!("{handle} isn't running")));
        }
        Ok(thread)
    }

    async fn new_spawn(
        self: &Rc<Self>,
        asked: &mut Asked,
        task: Task,
        new: NewSpawn,
        env: Vec<(String, String)>,
    ) -> io::Result<ClientResponse> {
        let project = self.project_for(asked, &new.cwd)?;
        let prepared = self.prepare(&asked.caller, project, new, &env).await?;
        self.identify_again(asked)?;
        if let Some(answer) = self.repeated(asked)? {
            return Ok(answer);
        }
        self.begin(asked, task, env, prepared, None)
    }

    /// What takes a while and leaves no trace: everything that a new spawn needs from its project and Mars.
    pub async fn prepare(
        &self,
        caller: &Caller,
        project: Project,
        mut new: NewSpawn,
        env: &[(String, String)],
    ) -> io::Result<Prepared> {
        let project = project.with_variables(caller, env)?;
        // Before Mars runs anywhere.
        let max_depth = project.config.effective_config.spawn.max_depth;
        let (cwd, _) = caller.child_limits(&new.cwd, max_depth)?;
        let Some(agent) = new.agent.take() else {
            return Ok(Prepared {
                project,
                source: Source::New(new, None),
                warnings: Vec::new(),
            });
        };
        if new.system_prompt.is_some() {
            return Err(invalid("an agent brings its own instructions"));
        }
        let wanted = Wanted {
            agent,
            harness: new.harness,
            model: new.model.take(),
            mode: LaunchMode::Contained,
        };
        let profile = self.profile(&project, &cwd, wanted, env).await?;
        Ok(Prepared {
            warnings: profile.warnings(),
            project,
            source: Source::New(new, Some(Box::new(profile))),
        })
    }

    /// Check all of it as it stands now, and have the spawn on disk before anything of it runs. `report_to` when it is
    /// another machine's, which gets its report.
    pub fn begin(
        self: &Rc<Self>,
        asked: &Asked,
        task: Task,
        env: Vec<(String, String)>,
        Prepared {
            project,
            source,
            warnings,
        }: Prepared,
        report_to: Option<ReportTo>,
    ) -> io::Result<ClientResponse> {
        self.takes_new_work()?;
        let config = &project.config.effective_config;
        let (harness, cwd) = match &source {
            Source::New(new, profile) => {
                let harness = profile.as_ref().map(|it| it.harness).or(new.harness);
                let harness = harness.ok_or_else(|| invalid("name an --agent or a --harness"))?;
                (harness, &new.cwd)
            }
            Source::Copy(copied) => (copied.recipe.harness, &copied.recipe.cwd),
        };
        check_headless(config, harness)?;
        must_be_takeable(harness, &task.prompt)?;
        if let Some(text) = &task.description {
            check_description(text)?;
        }
        let work = self.work_of(asked, task.work)?;
        let (cwd, limits) = asked.caller.child_limits(cwd, config.spawn.max_depth)?;
        let (thread, recipe, copied) = match source {
            Source::Copy(copied) => {
                let recipe = copied.recipe_in(cwd, limits)?;
                (self.next_thread(&project.id, 'p')?, recipe, Some(copied))
            }
            Source::New(new, profile) => {
                let mut recipe = Recipe {
                    program: new.program,
                    args: new.args,
                    model: new.model,
                    ..Recipe::new(harness, LaunchMode::Contained, cwd, limits)
                };
                if let Some(profile) = &profile {
                    recipe.limits = profile.narrow(recipe.limits)?;
                }
                let thread = self.next_thread(&project.id, 'p')?;
                if let Some(profile) = profile {
                    profile.apply(&mut recipe, &thread)?;
                }
                if let Some(text) = new.system_prompt {
                    recipe.system_prompt_hash = Some(thread.keep_input(&text)?);
                }
                (thread, recipe, None)
            }
        };
        let handle = thread.handle.clone();
        let thread = Rc::new(RefCell::new(thread));
        let attempt = self.next_attempt(&thread);
        let accepted = Accepted {
            handle: handle.clone(),
            message: attempt.2.clone(),
            assignment: attempt.2.clone(),
            joined: false,
            note: false,
            warnings,
        };
        let response = ClientResponse::Accepted(accepted);
        let created = Created {
            parent: asked.caller.parent_name(),
            task_dir: Some(recipe.cwd.clone()),
            cwd: Some(recipe.cwd.clone()),
            agent: recipe.agent.clone(),
            work,
            description: task.description.filter(|it| !it.is_empty()),
            forked_from: copied.as_ref().map(|it| it.parent.clone()),
            asked_by: Some(self.caller_record(asked)),
            ..project.created(handle.clone(), recipe.limits.clone())
        };
        let mut message = Message::new(
            attempt.2.clone(),
            asked.caller.key(),
            !asked.caller.is_owner(),
            task.prompt,
            copied.map(|it| it.introduction(&handle, &asked.caller)),
            true,
        );
        message.report_to = report_to;
        let start = Start {
            facts: vec![Fact::ThreadCreated(Box::new(created))],
            recipe,
            message,
            request: asked.record(&response)?,
            env: with_configured(env, project.env_for(&asked.caller)),
        };
        self.start_process(thread.clone(), attempt, start)?;
        self.threads.borrow_mut().insert(handle, thread);
        Ok(response)
    }

    /// A chat's launch, once its profile and the server behind its TUI are there.
    async fn chat(
        self: &Rc<Self>,
        asked: &mut Asked,
        mut request: ChatStartRequest,
    ) -> io::Result<ClientResponse> {
        let thread = request.resume.as_deref();
        let thread = thread.map(|handle| self.thread(handle)).transpose()?;
        let project = match &thread {
            Some(thread) => self.project_of(thread)?,
            None => self.project_at(&request.cwd)?,
        };
        let project = project.with_variables(&asked.caller, &request.env)?;
        let profile = match (&thread, request.agent.take()) {
            (Some(thread), _) => {
                let model = request.model.as_deref();
                let profile = self.profile_again(thread, &project, model, &request.env);
                profile.await?
            }
            (None, None) => None,
            (None, Some(agent)) => {
                let wanted = Wanted {
                    agent,
                    harness: request.harness,
                    model: request.model.take(),
                    mode: LaunchMode::NativeTui,
                };
                let cwd = request.cwd.clone();
                Some(self.profile(&project, &cwd, wanted, &request.env).await?)
            }
        };
        if profile.is_some() {
            if request.resume.is_some() {
                self.catch_up_chats().await?;
            }
            self.identify_again(asked)?;
            match self.repeated(asked)? {
                Some(ClientResponse::ChatLaunch(launch)) => {
                    return self.complete(asked, launch, &project).await;
                }
                Some(answer) => return Ok(answer),
                None => {}
            }
        }
        let launch = self.start_chat(asked, request, &project, profile)?;
        self.complete(asked, launch, &project).await
    }

    /// Journal a process that the client then starts, as nobody but it can: the CLI needs its terminal. The
    /// server behind it, if it has one, is started here.
    fn start_chat(
        self: &Rc<Self>,
        asked: &Asked,
        request: ChatStartRequest,
        project: &Project,
        profile: Option<Profile>,
    ) -> io::Result<ChatLaunch> {
        self.takes_new_work()?;
        let max_depth = project.config.effective_config.spawn.max_depth;
        let (native_id, mut recipe) = match &request.resume {
            Some(handle) => self.continued_chat(asked, handle, request.begin_again, max_depth)?,
            None => {
                let (cwd, limits) = asked.caller.chat_limits(&request.cwd, max_depth)?;
                let harness = profile.as_ref().map(|it| it.harness).or(request.harness);
                let harness = harness.ok_or_else(|| invalid("name an --agent or a --harness"))?;
                let recipe = Recipe::new(harness, LaunchMode::NativeTui, cwd, limits);
                let is_named_here = !capabilities(harness).tui_has_server;
                (is_named_here.then(random_uuid).transpose()?, recipe)
            }
        };
        recipe.program = request.program.or(recipe.program);
        if !request.args.is_empty() {
            recipe.args = request.args;
        }
        recipe.terminal = Some(request.terminal);
        let thread = match &request.resume {
            Some(handle) => self.thread(handle)?,
            None => Rc::new(RefCell::new(self.next_thread(&project.id, 'c')?)),
        };
        let warnings = profile.as_ref().map(Profile::warnings).unwrap_or_default();
        change_model(&mut recipe, request.model, profile, &thread.borrow())?;
        let plan = self.plan_chat(&thread.borrow(), &recipe, native_id.as_deref(), None)?;
        let handle = thread.borrow().handle.clone();
        let (proc_num, attempt_id, _) = self.next_attempt(&thread);
        let process = ProcessState::new(
            proc_num,
            attempt_id.clone(),
            Runs::Here(Box::new(recipe.clone())),
        );
        let has_server = process.has_server();
        let (tui_attempt_id, record_path) = tui_attempt(&thread.borrow(), &process);
        let launch = ChatLaunch {
            handle: handle.clone(),
            proc_num,
            attempt_id: tui_attempt_id,
            record_path,
            token: String::new(),
            env: Vec::new(),
            proxy_secret: None,
            program: recipe.program.clone().unwrap_or(plan.program),
            args: plan.args,
            env_remove: plan.env_remove,
            cwd: recipe.cwd.clone(),
            warnings,
        };
        let server = match has_server {
            true => {
                let thread = thread.borrow();
                let env = with_configured(request.env, project.env_for(&asked.caller));
                Some(self.shim_launch(&thread, proc_num, &attempt_id, &recipe, env)?)
            }
            false => None,
        };
        let kept = asked.record(&ClientResponse::ChatLaunch(launch.clone()))?;
        let mut facts = Vec::new();
        if request.resume.is_none() {
            let created = Created {
                task_dir: Some(recipe.cwd.clone()),
                cwd: Some(recipe.cwd.clone()),
                agent: recipe.agent.clone(),
                asked_by: Some(self.caller_record(asked)),
                ..project.created(handle.clone(), recipe.limits.clone())
            };
            facts.push(Fact::ThreadCreated(Box::new(created)));
            // The CLI is told it, so it is known from the start.
            let bound = native_id.map(|native_id| HarnessEvent::NativeBound { native_id });
            facts.extend(bound.map(|event| Fact::Log { event }));
        }
        facts.push(Fact::ProcessStarted {
            proc_num,
            attempt_id,
            recipe: Box::new(recipe),
        });
        if !has_server {
            let build = BUILD.to_owned();
            facts.push(Fact::CliAuthorized { build });
        }
        thread.borrow_mut().record_request(facts, kept)?;
        self.threads.borrow_mut().insert(handle, thread.clone());
        if has_server {
            self.starting.update(|count| count + 1);
        }
        spawn_local(self.clone().supervise_chat(thread, proc_num, server));
        Ok(launch)
    }

    fn plan_chat(
        &self,
        thread: &Thread,
        recipe: &Recipe,
        native_id: Option<&str>,
        server: Option<TuiServer>,
    ) -> io::Result<TuiPlan> {
        let meridian = self.image.path.to_str();
        let meridian = meridian.ok_or_else(|| invalid("this program's path isn't UTF-8"))?;
        let instructions = recipe.system_prompt_hash.as_ref();
        let instructions = instructions.map(|hash| {
            let file = thread.input_path(hash);
            tui_instructions(recipe.harness, &file)
        });
        let mut passed = instructions.transpose()?.unwrap_or_default();
        passed.extend_from_slice(&recipe.args);
        let plan = plan_tui(&TuiRequest {
            kind: recipe.harness,
            native_id,
            is_resume: recipe.resume.is_some(),
            model: recipe.model_there(),
            meridian,
            server,
            passed: &passed,
        });
        plan.map_err(invalid)
    }

    /// Add what isn't kept on disk: the secrets, `[env]`, and where the server behind the TUI listens, once it does.
    async fn complete(
        &self,
        asked: &Asked,
        mut launch: ChatLaunch,
        project: &Project,
    ) -> io::Result<ClientResponse> {
        let thread = self.thread(&launch.handle)?;
        let changed = thread.borrow().changed.clone();
        let limit = project.config.effective_config.timeouts.startup_seconds;
        let start_by = Instant::now() + Duration::from_secs(limit);
        loop {
            let change = changed.notified();
            {
                let thread = thread.borrow();
                let ended = || {
                    let (_, why) = thread.state.chat_status();
                    invalid(why.unwrap_or_else(|| "this chat has ended".to_owned()))
                };
                let process = thread.state.running_process(launch.proc_num);
                let process = process.filter(|it| it.exit.is_none()).ok_or_else(ended)?;
                if !process.has_server() {
                    break;
                }
                match &process.server {
                    None => {}
                    Some(Server::Ended(error)) => {
                        return Err(invalid(server_ended(SERVER_ENDED, error.as_deref())));
                    }
                    Some(Server::Ready(url)) => {
                        let recipe = process.recipe().ok_or_else(ended)?;
                        let server = TuiServer {
                            url,
                            secret_variable: PROXY_SECRET_VARIABLE,
                        };
                        let native_id = recipe.resume.as_deref();
                        launch.args = self
                            .plan_chat(&thread, recipe, native_id, Some(server))?
                            .args;
                        let secret = self.key.proxy_secret(&launch.handle, launch.proc_num);
                        launch.proxy_secret = Some(secret);
                        break;
                    }
                }
            }
            let left = start_by.saturating_duration_since(Instant::now());
            timeout(left, change).await.map_err(|_| {
                let problem = format!("the server behind the TUI wasn't ready in {limit} seconds");
                error(io::ErrorKind::TimedOut, problem)
            })?;
        }
        launch.env = with_configured(Vec::new(), project.env_for(&asked.caller));
        launch.token = self.key.token(&launch.handle, launch.proc_num);
        Ok(ClientResponse::ChatLaunch(launch))
    }

    /// The native session of an ended chat, and how to go on with it. `begin_again` when the harness has no
    /// such session yet.
    fn continued_chat(
        &self,
        asked: &Asked,
        handle: &str,
        begin_again: bool,
        max_depth: u32,
    ) -> io::Result<(Option<String>, Recipe)> {
        let thread = self.thread(handle)?;
        let thread = thread.borrow();
        let state = &thread.state;
        let (Some(recipe), Some(granted), true) =
            (state.process.recipe(), &state.granted, state.is_chat())
        else {
            return Err(invalid(format!(
                "{handle} is a spawn; `meridian-next spawn --continue {handle}` wakes it"
            )));
        };
        self.must_be_free(handle)?;
        // Absent when its TUI never got as far as one, where the harness names it.
        let native_id = state.native_id.clone();
        let mut recipe = recipe.clone();
        (recipe.cwd, recipe.limits) =
            asked
                .caller
                .waking_limits(granted, &recipe.cwd, false, max_depth)?;
        recipe.resume = native_id.clone().filter(|_| !begin_again);
        recipe.follow_model(state.model.clone());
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
        // Where its server says what it shows, all of that is in the log by now.
        if let Err(error) = self.read_out(&thread).await {
            super::daemon_log!("can't take in what {handle} did: {error}");
        }
        let shown_handle = {
            let mut thread = thread.borrow_mut();
            let last = Some(&thread.state.process).filter(|it| it.proc_num == proc_num);
            let process = thread.state.running_process(proc_num).or(last);
            let process = process.filter(|it| it.is_tui());
            let shown = process.and_then(|it| it.shown.as_ref());
            let shown_handle = shown.map_or(handle, |it| &it.thread).to_owned();
            // It may come a second time, or after the end, when no daemon ran for a while or it was slow.
            let is_news = match (code, signal) {
                (None, None) => process.is_some_and(|it| it.exit.is_none() && it.ended.is_none()),
                _ => process.is_some_and(|it| !it.is_exit_known()),
            };
            if is_news {
                let event = HarnessEvent::HarnessExited {
                    code,
                    signal,
                    killed: 0,
                    error: None,
                };
                thread.record_of(proc_num, vec![Fact::Log { event }])?;
            }
            shown_handle
        };
        // So that whoever saw the chat's command end can continue it at once.
        loop {
            let change = changed.notified();
            if thread.borrow().state.running_process(proc_num).is_none() {
                return Ok(ClientResponse::ChatExited { shown_handle });
            }
            change.await;
        }
    }

    /// Give a thread a message: into the open assignment of a running one, else as a new assignment that
    /// starts its CLI again.
    async fn converse(
        self: &Rc<Self>,
        asked: &mut Asked,
        handle: &str,
        delivery: Delivery,
    ) -> io::Result<ClientResponse> {
        let takeover = delivery.takeover.is_some();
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
        loop {
            let change = changed.notified();
            {
                let caller = &asked.caller;
                let note = !takeover && !self.is_own(caller, handle)?;
                let conflicts = self.conflicts(handle);
                let mut thread = thread.borrow_mut();
                let state = &thread.state;
                if state.process.cancelling || state.cancel.is_some() {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                if state.process.ended.is_none() && !state.is_closing(&state.process) {
                    if takeover {
                        return Err(invalid(format!("{handle} is running; send it a message")));
                    }
                    if !note {
                        may_control(caller, &thread)?;
                    }
                    if let Some(other) = conflicts.first() {
                        return Err(invalid(format!(
                            "{handle} is open in two programs at once, its own and the chat that \
                             began as {other}, so it takes no messages until one of them ends"
                        )));
                    }
                    let id = state.next_id();
                    let assignment = state.open_assignment().map(|it| it.id.clone());
                    let response = ClientResponse::Accepted(Accepted {
                        handle: handle.to_owned(),
                        message: id.clone(),
                        assignment: assignment.unwrap_or_default(),
                        joined: true,
                        note,
                        warnings: Vec::new(),
                    });
                    let message = Message::new(
                        id,
                        caller.key(),
                        !note && !caller.is_owner(),
                        delivery.text,
                        note.then(|| caller.introduction()),
                        delivery.may_join,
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
            self.identify_again(asked)?;
        }
        if asked.caller.machine.is_some() {
            return Err(invalid(format!(
                "{handle} has ended, and so far only its own machine goes on with it. There, by its name without the \
                 machine's: meridian-next spawn --continue <handle> --prompt <text>. `spawn --machine` starts a new one \
                 there from here"
            )));
        }
        let proc_num = thread.borrow().state.process.proc_num;
        // Looked at again now: some may have ended since, and it is what the agent is told.
        let leftovers = self.leftovers(&thread).await?;
        let model = delivery.takeover.as_ref().and_then(|it| it.model.clone());
        let project = self.project_of(&thread)?;
        let project = project.with_variables(&asked.caller, &delivery.env)?;
        let profile = self.profile_again(&thread, &project, model.as_deref(), &delivery.env);
        let profile = profile.await?;
        self.identify_again(asked)?;
        if let Some(answer) = self.repeated(asked)? {
            return Ok(answer);
        }
        if thread.borrow().state.process.proc_num != proc_num {
            return Err(invalid(format!("{handle} was just woken by someone else")));
        }
        self.wake(asked, thread, delivery, &project, profile, &leftovers)
    }

    /// Start an ended thread's CLI again.
    fn wake(
        self: &Rc<Self>,
        asked: &Asked,
        thread: Shared,
        delivery: Delivery,
        project: &Project,
        profile: Option<Profile>,
        leftovers: &ProcessEnd,
    ) -> io::Result<ClientResponse> {
        self.takes_new_work()?;
        let takeover = delivery.takeover.is_some();
        let caller = &asked.caller;
        let handle = &thread.borrow().handle.clone();
        self.must_be_free(handle)?;
        let note = !takeover && !self.is_own(caller, handle)?;
        let config = &project.config.effective_config;
        let mut recipe = {
            let thread = thread.borrow();
            let state = &thread.state;
            if takeover && !caller.is_owner() && self.is_below(&caller.key(), handle)? {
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
                .recipe()
                .cloned()
                .ok_or_else(|| invalid("no recipe"))?;
            let granted = state.granted.as_ref().ok_or_else(|| invalid("no limits"))?;
            check_headless(config, recipe.harness)?;
            (recipe.cwd, recipe.limits) =
                caller.waking_limits(granted, &recipe.cwd, note, config.spawn.max_depth)?;
            recipe.resume = Some(native_id);
            recipe.follow_model(state.model.clone());
            recipe
        };
        let parent = caller.parent_name();
        let mut facts = Vec::new();
        let mut model = None;
        if let Some(changes) = delivery.takeover {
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
        let notice = [
            thread.borrow().notice(leftovers)?,
            note.then(|| caller.introduction()),
        ];
        let notice: Vec<_> = notice.into_iter().flatten().collect();
        let start = Start {
            facts,
            recipe,
            message: Message::new(
                attempt.2.clone(),
                caller.key(),
                !note && !caller.is_owner(),
                delivery.text,
                (!notice.is_empty()).then(|| notice.join("\n\n")),
                delivery.may_join,
            ),
            request: asked.record(&response)?,
            env: with_configured(delivery.env, project.env_for(caller)),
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

    fn interrupt(&self, asked: &Asked, handle: &str) -> io::Result<ClientResponse> {
        let thread = self.controlled(asked, handle)?;
        let done = ClientResponse::Done;
        {
            let mut thread = thread.borrow_mut();
            // A chat has none, and is its person's to interrupt.
            if thread.state.open_assignment().is_none()
                || thread.state.is_closing(&thread.state.process)
            {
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
    pub fn cancel(&self, handle: &str, asked: Option<&Asked>) -> io::Result<()> {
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
        let thread = self.thread(handle)?;
        may_control(&asked.caller, &thread.borrow())?;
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
        self: &Rc<Self>,
        handle: &str,
        assignment: &str,
        timeout_ms: Option<u64>,
        through_permissions: bool,
    ) -> io::Result<(WaitEnd, Box<ThreadState>)> {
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
        let is_told = |it: &Thread| it.state.process.remote().is_some_and(|it| it.is_told);
        let was_told = is_told(&thread.borrow());
        // What was said last may be of before a connection was lost.
        tokio::select! {
            looked = self.look_there(handle) => looked?,
            () = &mut timeout => timed_out = true,
        }
        let mut look = interval_at(Moment::now() + LOOK_AGAIN, LOOK_AGAIN);
        loop {
            // Whoever waits is to learn that nothing comes any more, and nobody but that machine can tell.
            let is_elsewhere = self.runs_there(handle).is_some();
            let change = changed.notified();
            let reason = {
                let thread = thread.borrow();
                let state = &thread.state;
                match state.status(thread.assignment(assignment)?) {
                    it if it.is_over() => Some(WaitEnd::Finished),
                    _ if !thread.permissions().is_empty() && !through_permissions => {
                        Some(WaitEnd::Permission)
                    }
                    // Whoever waits again knows it.
                    _ if is_told(&thread) && !was_told => Some(WaitEnd::Unreachable),
                    _ if timed_out => Some(WaitEnd::Timeout),
                    _ => None,
                }
            };
            if let Some(reason) = reason {
                return Ok((reason, self.describe(&thread, Some(assignment))?));
            }
            tokio::select! {
                () = change => {}
                () = &mut timeout => timed_out = true,
                _ = look.tick(), if is_elsewhere => self.look_there(handle).await?,
            }
        }
    }

    async fn attach<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        asked: &mut Asked,
        handle: &str,
        after: Option<Cursor>,
        connection: &mut Connection<S>,
    ) -> io::Result<()> {
        self.caught_up(asked, handle).await?;
        let thread = self.thread(handle)?;
        self.permit(asked)?;
        // Which sandboxes other machines may control says nothing of an owner who only watches.
        if !asked.caller.is_owner() {
            may_control(&asked.caller, &thread.borrow())?;
        }
        self.follow(asked, &thread, after, connection).await
    }

    /// The thread as of a line, then every line after it, and the thread again whenever it changes.
    async fn follow<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        asked: &mut Asked,
        thread: &Shared,
        after: Option<Cursor>,
        connection: &mut Connection<S>,
    ) -> io::Result<()> {
        let changed = thread.borrow().changed.clone();
        let mut offset = match after {
            Some(_) => 0,
            None => thread.borrow().state.process.read.offset,
        };
        let mut shown = None;
        let mut at = after;
        let mut piece_began = Instant::now();
        let thread_now = |asked: &Asked, state| {
            let mut response = ClientResponse::Thread(state);
            self.name_for(asked, &mut response);
            response
        };
        loop {
            let change = changed.notified();
            self.admit(asked)?;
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
                connection.send(&thread_now(asked, state)).await?;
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
                                    Room::new(Room::LINE).fit_line(&mut line, &path);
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
                connection.send(&thread_now(asked, state)).await?;
            }
            tokio::select! {
                () = change => {}
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            }
        }
    }
}

/// Go on by a new profile, or with another model where the thread has none. A model by another of its names
/// changes nothing.
fn change_model(
    recipe: &mut Recipe,
    model: Option<String>,
    profile: Option<Profile>,
    thread: &Thread,
) -> io::Result<()> {
    if let Some(profile) = profile {
        recipe.limits = profile.narrow(recipe.limits.clone())?;
        return profile.apply(recipe, thread);
    }
    if let Some(model) = model.filter(|it| !is_model_of(recipe, it)) {
        recipe.model = Some(model);
        recipe.harness_model = None;
    }
    Ok(())
}

fn schemas(name: Option<&str>) -> io::Result<OperationSchemas> {
    crate::registry::describe(name).ok_or_else(|| {
        let problem = format!("there is no operation {}", name.unwrap_or_default());
        error(io::ErrorKind::NotFound, problem)
    })
}

/// What a watcher is told of when it changes. The lines say the rest.
fn summary(thread: &Thread) -> (Option<String>, Status, bool) {
    let latest = thread.state.assignments.last();
    let ended = thread.state.process.ended.is_some();
    (latest.map(|it| it.id.clone()), thread.status(latest), ended)
}

/// Asked before anything is journaled: a message the CLI refuses fails the assignment it joins.
fn must_be_takeable(harness: HarnessKind, message: &str) -> io::Result<()> {
    refuses_message(harness, message).map_or(Ok(()), |why| Err(invalid(why)))
}

/// A running process can be told what to do only by whoever could have started it as it runs.
pub fn may_control(caller: &Caller, thread: &Thread) -> io::Result<()> {
    let process = &thread.state.process;
    let Some(limits) = process.limits().filter(|_| process.ended.is_none()) else {
        return Ok(());
    };
    // The machine that it was started for knows the limits of its agents, and has looked at them. This one's stay.
    if let (Authority::Stranger { .. }, Some(machine)) = (&caller.authority, &caller.machine)
        && let Some(started_for) = thread.state.runs_for(process.proc_num)
        && started_for.machine == machine.machine_id
    {
        return caller.is_under_ceiling(limits);
    }
    caller.may_control(limits)
}

/// What only the machine that runs a spawn can do or say of it while it runs.
pub fn goes_to_runner(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::Attach { .. }
            | ClientRequest::Answer { .. }
            | ClientRequest::Interrupt { .. }
            | ClientRequest::Done { .. }
            | ClientRequest::Message { .. }
    )
}
