//! What clients ask for. `identify` settles who asks, and does so again after every wait: a cancel may
//! have come meanwhile. Each request then checks what it needs of its caller, and nothing may `await`
//! between those checks and the journal.

use super::index::ToolCall;
use super::launch::{
    Profile, Wanted, check_description, check_headless, is_model_of, tui_instructions,
};
use super::process::{SERVER_ENDED, Start, tui_attempt};
use super::room::Room;
use super::settings::Project;
use super::state::{
    Conversation, Created, Fact, Message, ProcessEnd, ProcessState, Recipe, RequestRecord, Server,
    server_ended,
};
use super::thread::{LogReader, PIECE, Thread};
use super::views::Listing;
use super::{Daemon, Shared, refusal};
use crate::limits::{Caller, Claim, Origin, PROXY_SECRET_VARIABLE, refused, with_configured};
use crate::platform::{ServerStream, client_pid};
use crate::registry::{OperationSpec, lookup};
use crate::transport::{Connection, error, hash, random_uuid};
use crate::wire::{
    Accepted, BUILD, ChatLaunch, ChatStartRequest, ClientHello, ClientRequest, ClientResponse,
    CommandKind, Cursor, OperationSchemas, SpawnRequest, Status, ThreadState, WaitEnd, now_ms,
};
use meridian_engine::adapter::{
    HarnessKind, TuiPlan, TuiRequest, TuiServer, capabilities, plan_tui, refuses_message,
};
use meridian_engine::events::HarnessEvent;
use meridian_engine::{AttemptFile, LaunchMode, is_child_of, read_attempt};
use serde::de::IgnoredAny;
use serde_json::Value;
use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::task::{spawn_local, yield_now};
use tokio::time::{sleep, timeout};

/// As JSON. A shim has to be given it in one line, with what Meridian tells the agent before it.
const LONGEST_MESSAGE: usize = 3 << 20;

/// Who asks, and the key that makes asking again safe.
pub struct Asked {
    pub origin: Origin,
    /// As of the last wait.
    pub caller: Caller,
    /// What is asked for, and of which thread.
    operation: &'static OperationSpec,
    target: Option<String>,
    forced: bool,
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
            caller: self.caller.key(),
            key: key.clone(),
            input_hash: self.input_hash.clone(),
            answer: serde_json::to_value(response)?,
        }))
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

/// Of the request without its environment, which may be secret and may differ when it is repeated.
fn input_hash(request: &ClientRequest) -> io::Result<String> {
    let mut request = serde_json::to_value(request)?;
    if let Some(fields) = request.as_object_mut() {
        fields.remove("env");
    }
    Ok(hash(request.to_string()))
}

pub fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

impl Daemon {
    pub async fn serve_client(
        self: Rc<Self>,
        mut connection: Connection<ServerStream>,
        mut hello: ClientHello,
    ) -> io::Result<()> {
        if let ClientRequest::ReportConversation {
            native_id,
            shown,
            tool_use_id,
        } = hello.request
        {
            let reporter = client_pid(connection.stream())?;
            let tool_use_id = tool_use_id.as_deref();
            let response =
                self.report_conversation(&hello.origin, reporter, native_id, shown, tool_use_id);
            let response = response.unwrap_or_else(|error| refusal(&error));
            return connection.send(&response).await;
        }
        let learned = self.learn_conversation(&hello.origin).await;
        let mut asked = match learned.and_then(|()| self.identify(&hello.origin)) {
            Ok(caller) => Asked {
                origin: hello.origin,
                caller,
                operation: lookup(hello.request.wire_op()).expect("every request has a row"),
                target: None,
                forced: hello.request.is_forced(),
                key: hello.key,
                input_hash: input_hash(&hello.request)?,
            },
            Err(error) => return connection.send(&refusal(&error)).await,
        };
        // Whatever Python Meridian called a thread still means it.
        if let Some(target) = hello.request.target_mut() {
            if let Some(handle) = self.index.resolve_handle(target)? {
                *target = handle;
            }
            asked.target = Some(target.clone());
        }
        let response = match hello.request {
            ClientRequest::DaemonStop if self.permit(&asked).is_ok() => {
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
        let response = response.unwrap_or_else(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                self.note_refusal(&asked, &error);
            }
            refusal(&error)
        });
        match connection.send(&response).await {
            // Said rather than broken off, or the client would ask again and again.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                connection.send(&refusal(&error)).await
            }
            sent => sent,
        }
    }

    /// Whether the caller may ask for this at all, by the registry. Nothing may `await` between this and what
    /// it allows.
    fn permit(&self, asked: &Asked) -> io::Result<()> {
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
    fn note_refusal(&self, asked: &Asked, why: &io::Error) {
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
        asked.caller = self.identify(&asked.origin)?;
        Ok(())
    }

    fn identify(&self, origin: &Origin) -> io::Result<Caller> {
        match &origin.claim {
            Claim::Owner if origin.from_mcp => Err(refused(
                "the meridian tool works only in a session that Meridian started",
            )),
            Claim::Owner => Ok(Caller::owner()),
            Claim::Python(session) => Ok(Caller::python(session.clone())),
            Claim::Token(token) => self.holder(token, Some(origin)),
            // What names a conversation there names the Python session's own.
            Claim::PythonWithin { token, session } => self.holder(token, None)?.within(session),
        }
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
            .and_then(|it| Some((it, it.recipe.as_ref()?)))
            .ok_or_else(|| refused("this session's process has ended"))?;
        if process.cancelling {
            return Err(refused("this session was cancelled"));
        }
        let caller = |handle| Caller::thread(handle, recipe.limits.clone());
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
                true => "it is a side conversation or a subagent's, or another program's inside it",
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
                return Err(refused(
                    "nothing says which conversation this call comes from: Meridian's hook did not \
                     run. Look whether hooks are turned off or fail in this session",
                ));
            }
            (LaunchMode::NativeTui, Some(id)) => {
                let held = process.held.iter().find(|it| it.native_id == id);
                held.ok_or_else(|| not_held(&id))?.thread.clone()
            }
        };
        Ok(caller(name))
    }

    /// A call may be here before what its process's log says of its conversation, which is on disk by then.
    async fn learn_conversation(&self, origin: &Origin) -> io::Result<()> {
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

    /// Whether a conversation still works in a chat that has left it, only that chat's log says.
    async fn catch_up_chats(&self) -> io::Result<()> {
        let has_server = |it: &Shared| it.borrow().state.running().any(ProcessState::has_server);
        for thread in self.in_memory().into_iter().filter(has_server) {
            self.read_out(&thread).await?;
        }
        Ok(())
    }

    /// Only from the program that the TUI itself started: a harness that someone runs inside this one has
    /// the same token, and would bring its own conversation in.
    fn report_conversation(
        &self,
        origin: &Origin,
        reporter: u32,
        native_id: String,
        shown: bool,
        tool_use_id: Option<&str>,
    ) -> io::Result<ClientResponse> {
        if origin.from_mcp {
            return Err(refused(
                "cannot report a conversation through the meridian MCP tool",
            ));
        }
        let Claim::Token(token) = &origin.claim else {
            return Err(refused("only a chat's own TUI reports its conversations"));
        };
        let (thread, proc_num) = self.token_process(token)?;
        let record = {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num);
            // One with a server is followed by what goes between the two.
            if !process.is_some_and(|it| it.is_tui() && !it.has_server()) {
                return Err(refused("only a chat's own TUI reports its conversations"));
            }
            thread.process_file(proc_num, "pid")
        };
        let is_from_tui = match read_attempt(&record)? {
            AttemptFile::Started(record) => is_child_of(reporter, &record)?,
            AttemptFile::Claimed(_) => false,
        };
        if !is_from_tui {
            return Err(refused(
                "this report doesn't come from the chat's own TUI, but from a program inside it. If the \
                 chat was started through a wrapper script, that has to `exec` the harness",
            ));
        }
        let visited = self.visit(&thread.borrow(), proc_num, &native_id, shown);
        let (handle, facts) = visited?;
        if !facts.is_empty() {
            thread.borrow_mut().record_of(proc_num, facts)?;
        }
        let own = thread.borrow().handle.clone();
        if let Some(id) = tool_use_id {
            let call = ToolCall {
                handle: &own,
                proc_num,
                id,
            };
            self.index.add_tool_call(&call, &native_id, now_ms())?;
        }
        Ok(ClientResponse::ConversationReported {
            handle,
            conflicted_with: self.conflicts(&own),
        })
    }

    /// The thread of a conversation that this process's TUI is in, and what that adds to the journal of the
    /// thread the process belongs to.
    pub fn visit(
        &self,
        thread: &Thread,
        proc_num: u32,
        native_id: &str,
        shown: bool,
    ) -> io::Result<(String, Vec<Fact>)> {
        let gone = || error(io::ErrorKind::NotFound, "its process has ended");
        let process = thread.state.running_process(proc_num);
        let process = process.ok_or_else(gone)?;
        let recipe = process.recipe.clone().ok_or_else(gone)?;
        let is_it = |it: &&Conversation| it.native_id == native_id;
        let held = process.held.iter().find(is_it).cloned();
        let is_held = held.is_some();
        let is_shown = process.shown.as_ref().filter(is_it).is_some();
        let harness = recipe.harness.name();
        // Where the harness names it, the first conversation to show is this thread's own.
        let is_own = shown
            && thread.state.native_id.is_none()
            && self.index.find_by_native(harness, native_id)?.is_none();
        let mut facts = Vec::new();
        let conversation = match held {
            Some(held) => held,
            None if is_own => {
                let native_id = native_id.to_owned();
                let event = HarnessEvent::NativeBound {
                    native_id: native_id.clone(),
                };
                facts.push(Fact::Log { event });
                Conversation {
                    thread: thread.handle.clone(),
                    native_id,
                }
            }
            None => self.conversation(thread, native_id.to_owned(), recipe)?,
        };
        let handle = conversation.thread.clone();
        match (shown && !is_shown, is_held) {
            (true, _) => facts.push(Fact::ProcessShown(conversation)),
            (false, false) => facts.push(Fact::ProcessHeld(conversation)),
            (false, true) => {}
        }
        Ok((handle, facts))
    }

    /// The thread of a conversation that a TUI with this recipe is in: a new one, unless it has one.
    fn conversation(
        &self,
        shown_by: &Thread,
        native_id: String,
        mut recipe: Recipe,
    ) -> io::Result<Conversation> {
        let found = self
            .index
            .find_by_native(recipe.harness.name(), &native_id)?;
        if let Some(found) = found {
            let thread = found.handle;
            return Ok(Conversation { thread, native_id });
        }
        // Its program works there, so it is in the same project.
        let beside = &shown_by.state;
        let mut thread = self.next_thread(&beside.project, 'c')?;
        let handle = thread.handle.clone();
        recipe.resume = Some(native_id.clone());
        let project = beside.project.clone();
        let created = Created::new(handle.clone(), project, recipe.limits.clone());
        let created = Fact::ThreadCreated(Box::new(Created {
            recipe: Some(recipe),
            project_shared: beside.project_shared,
            project_root: beside.project_root.clone(),
            task_dir: beside.task_dir.clone(),
            asked_by: beside.asked_by.clone(),
            ..created
        }));
        let event = HarnessEvent::NativeBound {
            native_id: native_id.clone(),
        };
        thread.record(vec![created, Fact::Log { event }])?;
        Ok(Conversation {
            thread: handle,
            native_id,
        })
    }

    /// The first attempt's answer, when this is a repeated one.
    fn repeated(&self, asked: &Asked) -> io::Result<Option<ClientResponse>> {
        let Some(key) = &asked.key else {
            return Ok(None);
        };
        match self.index.request(&asked.caller.key(), key)? {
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
            asked.caller = self.identify(&asked.origin)?;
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
            Some(answer) => return Ok(answer),
            None => {}
        }
        if let ClientRequest::Spawn(SpawnRequest { prompt: text, .. })
        | ClientRequest::Message { text, .. } = &request
            && serde_json::to_vec(text)?.len() > LONGEST_MESSAGE
        {
            return Err(invalid(
                "a message may have 3 MiB at most. Put it in a file and name that",
            ));
        }
        self.permit(asked)?;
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
            ClientRequest::Spawn(request) => match request.resume.clone() {
                None => self.new_spawn(asked, request).await,
                Some(handle) => {
                    let delivery = Delivery {
                        text: request.prompt,
                        may_join: true,
                        env: request.env,
                        takeover: Some(Takeover {
                            program: request.program,
                            args: request.args,
                            model: request.model,
                            work: request.work,
                        }),
                    };
                    self.converse(asked, &handle, delivery).await
                }
            },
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
            ClientRequest::Cancel { handle } => {
                if self.thread(&handle)?.borrow().state.is_chat() {
                    return Err(invalid(format!(
                        "{handle} is a person's chat, which they end in its terminal"
                    )));
                }
                self.cancel(&handle, Some(asked))?;
                Ok(ClientResponse::Done)
            }
            ClientRequest::Done { handle } => self.waive(asked, &handle),
            ClientRequest::Ping {
                machine: Some(machine),
            } => self.ping_machine(&machine).await,
            ClientRequest::Ping { machine: None } => Ok(ClientResponse::Pong {
                build: BUILD.to_owned(),
                pid: std::process::id(),
                supervised: self.supervised,
            }),
            ClientRequest::Live {
                project,
                project_root,
                global,
                // All there is so far is this machine's, with everything that is known of it.
                local: _,
                details: _,
            } => {
                let scope = self.scope(project, project_root, global)?;
                Ok(ClientResponse::Threads(self.list_live(scope)?))
            }
            ClientRequest::ThreadListSummary { project, global } => {
                let scope = self.scope(project, None, global)?;
                Ok(ClientResponse::Threads(self.list_live(scope)?))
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
                let scope = self.scope(project, project_root, global)?;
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
            ClientRequest::Attach { .. }
            | ClientRequest::DaemonStop
            | ClientRequest::ReportConversation { .. } => {
                unreachable!("served by serve_client")
            }
        }
    }

    fn describe(&self, thread: &Shared, assignment: Option<&str>) -> io::Result<Box<ThreadState>> {
        let thread = thread.borrow();
        let handle = &thread.handle;
        let mut state = thread.describe(assignment, self.holding(handle))?;
        state.conflicted_with = self.conflicts(handle);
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

    /// Whether the caller's TUI now shows another conversation, and gives that what the call returns.
    fn has_moved(&self, asked: &Asked) -> bool {
        let Claim::Token(token) = &asked.origin.claim else {
            return false;
        };
        self.token_process(token).is_ok_and(|(thread, proc_num)| {
            let thread = thread.borrow();
            let process = thread.state.running_process(proc_num);
            process.is_some_and(|process| {
                let recipe = process.recipe.as_ref();
                let follow = recipe
                    .is_some_and(|it| capabilities(it.harness).late_results_follow_the_screen);
                let shown = process.shown.as_ref();
                follow && shown.is_some_and(|it| it.thread != asked.caller.key())
            })
        })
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

    fn is_own(&self, caller: &Caller, handle: &str) -> io::Result<bool> {
        Ok(caller.is_owner() || self.is_below(handle, &caller.key())?)
    }

    /// A running thread, within the caller's limits.
    fn controlled(&self, asked: &Asked, handle: &str) -> io::Result<Shared> {
        let thread = self.thread(handle)?;
        may_control(&asked.caller, &thread)?;
        if thread.borrow().state.process.ended.is_some() {
            return Err(invalid(format!("{handle} isn't running")));
        }
        Ok(thread)
    }

    async fn new_spawn(
        self: &Rc<Self>,
        asked: &mut Asked,
        mut request: SpawnRequest,
    ) -> io::Result<ClientResponse> {
        let project = self.project_at(&request.cwd)?;
        let project = project.with_variables(&asked.caller, &request.env)?;
        // Before Mars runs anywhere.
        let max_depth = project.config.effective_config.spawn.max_depth;
        let (cwd, _) = asked.caller.child_limits(&request.cwd, max_depth)?;
        let mut profile = None;
        if let Some(agent) = request.agent.take() {
            if request.system_prompt.is_some() {
                return Err(invalid("an agent brings its own instructions"));
            }
            let wanted = Wanted {
                agent,
                harness: request.harness,
                model: request.model.take(),
                mode: LaunchMode::Contained,
            };
            profile = Some(self.profile(&project, &cwd, wanted, &request.env).await?);
            asked.caller = self.identify(&asked.origin)?;
            if let Some(answer) = self.repeated(asked)? {
                return Ok(answer);
            }
        }
        self.spawn(asked, request, &project, profile)
    }

    fn spawn(
        self: &Rc<Self>,
        asked: &Asked,
        request: SpawnRequest,
        project: &Project,
        profile: Option<Profile>,
    ) -> io::Result<ClientResponse> {
        self.takes_new_work()?;
        let config = &project.config.effective_config;
        let harness = profile.as_ref().map(|it| it.harness).or(request.harness);
        let harness = harness.ok_or_else(|| invalid("name an --agent or a --harness"))?;
        check_headless(config, harness)?;
        must_be_takeable(harness, &request.prompt)?;
        if let Some(text) = &request.description {
            check_description(text)?;
        }
        let work = self.work_of(asked, request.work)?;
        let (cwd, limits) = asked
            .caller
            .child_limits(&request.cwd, config.spawn.max_depth)?;
        let mut recipe = Recipe {
            program: request.program,
            args: request.args,
            model: request.model,
            ..Recipe::new(harness, LaunchMode::Contained, cwd, limits)
        };
        if let Some(profile) = &profile {
            recipe.limits = profile.narrow(recipe.limits)?;
        }
        let thread = self.next_thread(&project.id, 'p')?;
        let warnings = profile.as_ref().map(Profile::warnings).unwrap_or_default();
        if let Some(profile) = profile {
            profile.apply(&mut recipe, &thread)?;
        }
        if let Some(text) = request.system_prompt {
            recipe.system_prompt_hash = Some(thread.keep_input(&text)?);
        }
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
            description: request.description.filter(|it| !it.is_empty()),
            asked_by: Some(self.caller_record(asked)),
            ..project.created(handle.clone(), recipe.limits.clone())
        };
        let start = Start {
            facts: vec![Fact::ThreadCreated(Box::new(created))],
            recipe,
            message: Message::new(
                attempt.2.clone(),
                asked.caller.key(),
                !asked.caller.is_owner(),
                request.prompt,
                None,
                true,
            ),
            request: asked.record(&response)?,
            env: with_configured(request.env, project.env_for(&asked.caller)),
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
            asked.caller = self.identify(&asked.origin)?;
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
        let process = ProcessState::new(proc_num, attempt_id.clone(), recipe.clone());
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
            cwd: crate::strip_verbatim_prefix(&recipe.cwd),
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
                        let recipe = process.recipe.as_ref().ok_or_else(ended)?;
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
            (&state.process.recipe, &state.granted, state.is_chat())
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
        follow_model(&mut recipe, state.model.clone());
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
        if let Some(recipe) = &thread.borrow().state.process.recipe {
            must_be_takeable(recipe.harness, &delivery.text)?;
        }
        let changed = thread.borrow().changed.clone();
        loop {
            let change = changed.notified();
            {
                let caller = &asked.caller;
                let note = !takeover && !self.is_own(caller, handle)?;
                let conflicts = self.conflicts(handle);
                let mut thread = thread.borrow_mut();
                let state = &thread.state;
                if state.process.cancelling {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                if state.process.ended.is_none() && !state.is_closing(&state.process) {
                    if takeover {
                        return Err(invalid(format!("{handle} is running; send it a message")));
                    }
                    if !note {
                        check_control(caller, state.process.recipe.as_ref())?;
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
            asked.caller = self.identify(&asked.origin)?;
        }
        let proc_num = thread.borrow().state.process.proc_num;
        // Looked at again now: some may have ended since, and it is what the agent is told.
        let leftovers = self.leftovers(&thread).await?;
        let model = delivery.takeover.as_ref().and_then(|it| it.model.clone());
        let project = self.project_of(&thread)?;
        let project = project.with_variables(&asked.caller, &delivery.env)?;
        let profile = self.profile_again(&thread, &project, model.as_deref(), &delivery.env);
        let profile = profile.await?;
        asked.caller = self.identify(&asked.origin)?;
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
                .recipe
                .clone()
                .ok_or_else(|| invalid("no recipe"))?;
            let granted = state.granted.as_ref().ok_or_else(|| invalid("no limits"))?;
            check_headless(config, recipe.harness)?;
            (recipe.cwd, recipe.limits) =
                caller.waking_limits(granted, &recipe.cwd, note, config.spawn.max_depth)?;
            recipe.resume = Some(native_id);
            follow_model(&mut recipe, state.model.clone());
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
                return Ok((reason, self.describe(&thread, Some(assignment))?));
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
        let thread = self.thread(handle)?;
        self.permit(asked)?;
        may_control(&asked.caller, &thread)?;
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
                connection.send(&ClientResponse::Thread(state)).await?;
            }
            tokio::select! {
                () = change => {}
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            }
        }
    }
}

/// The model as last heard of. What its harness calls another one, nobody has said.
fn follow_model(recipe: &mut Recipe, model: Option<String>) {
    if recipe.model != model {
        recipe.model = model;
        recipe.harness_model = None;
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
