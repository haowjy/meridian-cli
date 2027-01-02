//! What clients ask for. `identify` settles who asks, and does so again after every wait: a cancel may
//! have come meanwhile. Each request then checks what it needs of its caller, and nothing may `await`
//! between those checks and the journal.

use super::converse::Delivery;
use super::describe::Reader;
use super::environment::Environment;
use super::forward::goes_to_runner;
use super::live::Look;
use super::permissions::{Decision, keep_from_agents};
use super::remote::Via;
use super::state::{ProcessState, RequestRecord};
use super::views::Listing;
use super::waits::Wanted;
use super::{Daemon, Shared, refusal};
use crate::limits::{Caller, Origin};
use crate::registry::OperationSpec;
use crate::transport::{Connection, error, hash, is_random_id};
use crate::wire::{
    Awaited, BUILD, ChatStartRequest, ClientHello, ClientRequest, ClientResponse, OperationSchemas,
    RemoteScope, SpawnFrom, SpawnRequest, Task, ThreadRef, op,
};
use serde::de::IgnoredAny;
use serde_json::Value;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use tokio::io::{AsyncRead, AsyncWrite};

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
    /// See [`ClientHello::asks_person`].
    pub asks_person: bool,
    /// See [`ClientHello::directory`].
    pub directory: Option<PathBuf>,
    forced: bool,
    key: Option<String>,
    input_hash: String,
}

impl Asked {
    /// For the journal entry that is the request's effect.
    pub fn record(&self, response: &ClientResponse) -> io::Result<Option<RequestRecord>> {
        Ok(self.record_as(serde_json::to_value(response)?))
    }

    /// With something else than the whole answer, which can be put together again from it.
    pub fn record_as(&self, answer: Value) -> Option<RequestRecord> {
        Some(RequestRecord {
            caller: self.requester(),
            key: self.key.clone()?,
            input_hash: self.input_hash.clone(),
            answer,
        })
    }

    /// Its owner is there to answer for what a project's files here say.
    pub fn has_person(&self) -> bool {
        self.asks_person && self.caller.is_owner() && self.caller.machine.is_none()
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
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

/// Of the request without what may differ when it is repeated: its environment, which may be secret too, and the time
/// that is left to wait.
fn input_hash(request: &ClientRequest, runs_on: Option<&str>) -> io::Result<String> {
    // Its key is random and only ever means one input. Either machine may have another build by the time that it is asked
    // for again, which could write the same input in another way.
    if let ClientRequest::RemoteStart(_) = request {
        return Ok(String::new());
    }
    let mut request = serde_json::to_value(request)?;
    if let Some(fields) = request.as_object_mut() {
        fields.remove("env");
        fields.remove("timeout_ms");
    }
    Ok(hash(format!("{}{request}", runs_on.unwrap_or_default())))
}

pub fn invalid(problem: impl Into<String>) -> io::Error {
    error(io::ErrorKind::InvalidInput, problem)
}

/// The thread that asks, where an option without a value means that one.
pub fn own_handle(caller: &Caller, what: &str, example: &str) -> io::Result<String> {
    let own = caller.handle().map(str::to_owned);
    own.ok_or_else(|| {
        invalid(format!(
            "say which {what}, such as `{example} c12`: only one that Meridian started can leave that out, for its own"
        ))
    })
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
        let operation = hello.request.operation();
        let caller = self.identify(&via, &hello.origin, operation)?;
        let input_hash = input_hash(&hello.request, runs_on.as_deref())?;
        if let ClientRequest::Spawn(SpawnRequest {
            from: SpawnFrom::Fork(fork @ ThreadRef::Caller),
            ..
        }) = &mut hello.request
        {
            let own = own_handle(&caller, "conversation to fork", "spawn --fork")?;
            *fork = ThreadRef::Thread(own);
        }
        let begun = self.find_start(&caller, &mut hello.request)?;
        let mut asked = Asked {
            via,
            origin: hello.origin.clone(),
            caller,
            operation,
            target: None,
            begun,
            runs_on,
            asks_person: hello.asks_person,
            directory: hello.directory.take(),
            forced: hello.request.is_forced(),
            key: hello.key.clone(),
            input_hash,
        };
        if let Some(target) = hello.request.target_mut() {
            let may_be_own = [op::Show, op::Done, op::Rearm].contains(&operation.name);
            if target.is_empty() && may_be_own {
                *target = own_handle(&asked.caller, "spawn", "spawn show")?;
            } else if let Some(handle) = self.resolve(&asked, target)? {
                *target = handle;
            }
            asked.target = Some(target.clone());
        }
        Ok(asked)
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
            ClientRequest::DaemonStop => match self.permit(&asked) {
                Ok(()) => {
                    let sent = connection.send(&ClientResponse::Stopping).await;
                    self.stop.notify_one();
                    if sent.is_ok() {
                        // The caller sees the connection close when this daemon leaves its loop.
                        return std::future::pending().await;
                    }
                    return Ok(());
                }
                Err(error) => Err(error),
            },
            ClientRequest::Wait {
                handle,
                assignment,
                also,
                timeout_ms,
                takes,
            } => {
                let first = Awaited { handle, assignment };
                let wanted = Wanted {
                    of: std::iter::once(first).chain(also).collect(),
                    timeout_ms,
                    takes,
                };
                match self.serve_wait(&mut asked, wanted, connection).await {
                    Ok(()) => return Ok(()),
                    Err(error) => Err(error),
                }
            }
            ClientRequest::Attach {
                handle,
                after,
                can_answer,
            } => {
                let attached = self.attach(&mut asked, &handle, after, can_answer, connection);
                match attached.await {
                    Ok(()) => return Ok(()),
                    Err(error) => Err(error),
                }
            }
            // Whoever leaves before the answer has asked for nothing, unless it is on disk by then.
            request => tokio::select! {
                response = self.perform(&mut asked, request) => {
                    response.or_else(|why| self.ask_instead(&asked, why))
                }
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
    pub fn name_for(&self, asked: &Asked, response: &mut ClientResponse) {
        if matches!(asked.via, Via::Local) {
            self.name_threads(response, None);
        }
        keep_from_agents(asked, response);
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

    /// The thread that asks, if one does. One that can't be read isn't the same as none.
    pub fn calling_thread(&self, asked: &Asked) -> io::Result<Option<Shared>> {
        let handle = asked.caller.handle();
        handle.map(|handle| self.thread(handle)).transpose()
    }

    /// In the journal of the thread that asked, for its person to see.
    pub fn note_refusal(&self, asked: &Asked, why: &io::Error) {
        let caller = match self.calling_thread(asked) {
            Ok(Some(caller)) => caller,
            Ok(None) => return,
            Err(error) => return super::daemon_log!("can't note a refusal: {error}"),
        };
        let target = asked.target.as_deref();
        let mut caller = caller.borrow_mut();
        let noted = caller.refuse(asked.operation.name, target, &why.to_string());
        if let Err(error) = noted {
            super::daemon_log!("can't write {}'s journal: {error}", caller.handle);
        }
    }

    /// Before an answer that took a while: another machine's owner may have been shut out meanwhile.
    pub fn admit(&self, asked: &mut Asked) -> io::Result<()> {
        match asked.via {
            Via::Local => Ok(()),
            Via::Machine { .. } => self.identify_again(asked),
        }
    }

    /// Returns once what the thread's log has is taken in. It holds up only who asks about this one.
    pub async fn caught_up(&self, asked: &mut Asked, handle: &str) -> io::Result<()> {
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
    pub async fn catch_up_chats(&self) -> io::Result<()> {
        let has_server = |it: &Shared| it.borrow().state.running().any(ProcessState::has_server);
        for thread in self.in_memory().into_iter().filter(has_server) {
            self.read_out(&thread).await?;
        }
        Ok(())
    }

    /// The first attempt's answer, when this is a repeated one.
    pub fn repeated(&self, asked: &Asked) -> io::Result<Option<ClientResponse>> {
        let answer = self.kept_answer(asked)?;
        Ok(answer.map(|it| serde_json::from_str(&it)).transpose()?)
    }

    /// What was journaled for it.
    pub fn kept_answer(&self, asked: &Asked) -> io::Result<Option<String>> {
        let Some(key) = &asked.key else {
            return Ok(None);
        };
        match self.index.request(&asked.requester(), key)? {
            Some((hash, _)) if hash != asked.input_hash => {
                Err(invalid("this request key was used for something else"))
            }
            found => Ok(found.map(|(_, answer)| answer)),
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
                return self.complete(launch, &project).await;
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
        let (program, args) = request.how();
        asked.caller.may_say_how(program, args)?;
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
            ClientRequest::Spawn(SpawnRequest { task, from, .. })
                if task.dry_run
                    && (asked.runs_on.is_some() || matches!(from, SpawnFrom::Continued(_))) =>
            {
                let why = match from {
                    SpawnFrom::Continued(_) => {
                        "an ended spawn goes on by what it has, which `spawn show` names"
                    }
                    _ => "another machine settles a start by its own files. Give the command there",
                };
                Err(invalid(format!(
                    "--dry-run shows a new spawn or a fork on this machine: {why}. Nothing was started"
                )))
            }
            ClientRequest::Spawn(SpawnRequest { task, from, env }) => {
                if let Some(work) = &task.work {
                    super::launch::check_work(work)?;
                }
                let env = Environment::of(&asked.caller, env);
                match (from, &asked.runs_on) {
                    (SpawnFrom::New(new), None) => self.new_spawn(asked, task, new, env).await,
                    (SpawnFrom::New(new), Some(machine)) => {
                        // That machine reads its own.
                        let accepted = self.begin_there(asked, machine, task, new, env.given())?;
                        self.first_answer(accepted).await
                    }
                    (SpawnFrom::Fork(ThreadRef::Thread(parent)), _) => {
                        self.fork(asked, task, &parent, env).await
                    }
                    (SpawnFrom::Fork(ThreadRef::Caller), _) => {
                        unreachable!("`asked` names the caller's thread")
                    }
                    (SpawnFrom::Continued(continued), _) => {
                        let handle = continued.handle.clone();
                        let delivery = Delivery {
                            text: task.prompt,
                            may_join: true,
                            wake: true,
                            held: None,
                            env,
                            takeover: Some((continued, task.work)),
                        };
                        self.converse(asked, &handle, delivery).await
                    }
                }
            }
            ClientRequest::Message {
                handle,
                text,
                may_join,
                wake,
                held,
                env,
            } => {
                let delivery = Delivery {
                    text,
                    may_join,
                    wake,
                    held,
                    env: Environment::of(&asked.caller, env),
                    takeover: None,
                };
                self.converse(asked, &handle, delivery).await
            }
            ClientRequest::Show { handle, assignment } => {
                self.look_there(&handle).await?;
                self.identify_again(asked)?;
                let thread = self.thread(&handle)?;
                let reader = Reader::Caller(&asked.caller);
                let state = self.describe(&thread, assignment.as_deref(), reader)?;
                Ok(ClientResponse::Thread(state))
            }
            ClientRequest::ThreadsOf { native_id } => {
                let handles = self.index.with_conversation(&native_id)?;
                let [handle] = &handles[..] else {
                    return Ok(ClientResponse::ThreadsOf { handles });
                };
                self.caught_up(asked, handle).await?;
                let thread = self.thread(handle)?;
                let state = self.describe(&thread, None, Reader::Caller(&asked.caller))?;
                Ok(ClientResponse::Thread(state))
            }
            ClientRequest::Resolve { handles } => {
                let mut exact = Vec::new();
                for handle in handles {
                    if self.resolve(asked, &handle).ok().flatten().as_deref() == Some(&handle) {
                        exact.push(handle);
                    }
                }
                Ok(ClientResponse::Resolved { handles: exact })
            }
            ClientRequest::Conversations {
                project_root,
                workspace,
                global,
                work,
                after,
            } => {
                let list =
                    self.list_conversations(asked, project_root, workspace, global, work, after)?;
                Ok(ClientResponse::Conversations(list))
            }
            ClientRequest::Answer {
                handle,
                request_id,
                allow,
                message,
            } => {
                let thread = self.controlled(asked, &handle)?;
                let decision = Decision {
                    handle,
                    id: request_id,
                    allow,
                    message,
                };
                let done = self.decide(asked, &thread, decision)?;
                self.follow_up();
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
            ClientRequest::Rearm {
                handle,
                reason,
                long,
            } => self.rearm(asked, &handle, &reason, long),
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
                let mut threads = self.live(who, scope, look).await?;
                self.mark_unsure(asked, &mut threads);
                self.add_chat_reports(&mut threads)?;
                Ok(ClientResponse::Threads(threads))
            }
            ClientRequest::Owed => self.owed(asked),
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
                let mut threads = self.list_spawns(scope, listing)?;
                self.mark_unsure(asked, &mut threads);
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
            ClientRequest::ConfigReview { project_root } => {
                let review = self.review_project(project_root)?;
                Ok(ClientResponse::ConfigReview(review))
            }
            ClientRequest::ConfigConfirm {
                place,
                seen,
                counts,
            } => {
                self.confirm(&place, &seen, counts)?;
                Ok(ClientResponse::Done)
            }
            ClientRequest::ConfigShow { project_root, all } => {
                let shown = self.show_configuration(&asked.caller, project_root, all)?;
                Ok(ClientResponse::ConfigShown(shown))
            }
            ClientRequest::ConfigGet { project_root, key } => {
                let setting = self.show_setting(&asked.caller, project_root, &key)?;
                Ok(ClientResponse::ConfigSetting(setting))
            }
            ClientRequest::Import { python_home } => self.import(asked, python_home).await,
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
            ClientRequest::HubCandidate { machine, replace } => self.candidate(&machine, replace),
            ClientRequest::HubTrust {
                machine,
                name,
                fingerprint,
                replace,
            } => self.trust(&machine, name.as_deref(), &fingerprint, replace),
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
            | ClientRequest::Wait { .. }
            | ClientRequest::DaemonStop
            | ClientRequest::ReportConversation { .. }
            | ClientRequest::ChatFollow
            | ClientRequest::ChatInstructions { .. } => {
                unreachable!("answered before")
            }
        }
    }
}

fn schemas(name: Option<&str>) -> io::Result<OperationSchemas> {
    crate::registry::describe(name).ok_or_else(|| {
        let problem = format!("there is no operation {}", name.unwrap_or_default());
        error(io::ErrorKind::NotFound, problem)
    })
}
