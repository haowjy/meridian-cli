//! What clients ask for. `identify` settles who asks, and does so again after every wait: a cancel may
//! have come meanwhile. Each request then checks what it needs of its caller, and nothing may `await`
//! between those checks and the journal.

use super::clearance::{Before, Cleared, Launching, Seen};
use super::converse::{Delivery, Takeover, conversation, first_message};
use super::environment::Environment;
use super::fork::Copied;
use super::from::{Chosen, Handoff, NOTHING_TO_RUN};
use super::instructions::price;
use super::launch::{
    Profile, Texts, check_description, check_headless, give_instructions, is_model_of,
    where_a_chat_works,
};
use super::live::Look;
use super::permissions::Decision;
use super::plugins;
use super::process::{SERVER_ENDED, Start, tui_attempt};
use super::remote::Via;
use super::room::{Rest, Room};
use super::settings::Project;
use super::state::{
    Conversation, Created, Debt, Fact, ProcessState, Recipe, ReportTo, RequestRecord, Runs, Server,
    server_ended,
};
use super::thread::{LogReader, PIECE, Thread};
use super::views::Listing;
use super::waits::Wanted;
use super::{Daemon, Shared, refusal};
use crate::limits::{
    Audience, Authority, Caller, Limits, Origin, PROXY_SECRET_VARIABLE, with_configured,
};
use crate::places::{Place, Places};
use crate::registry::{OperationSpec, lookup};
use crate::transport::{Connection, error, hash, is_random_id, random_uuid};
use crate::wire::{
    Accepted, Awaited, BUILD, ChatLaunch, ChatStartRequest, ClientHello, ClientRequest,
    ClientResponse, Cursor, HeldUp, NewSpawn, OperationSchemas, RemoteScope, SpawnFrom,
    SpawnRequest, Status, Task, ThreadRef, ThreadState, ToFollow, refused_as,
};
use meridian_engine::adapter::{
    ChatClient, HarnessKind, Surroundings, TuiPlan, TuiRequest, TuiServer, capabilities,
    is_session_saved, plan_tui, refuses_message, takes_new_session_id, tui_secret_variable,
};
use meridian_engine::events::HarnessEvent;
use meridian_engine::{LaunchMode, plain_path};
use serde::de::IgnoredAny;
use serde_json::Value;
use std::cell::RefCell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::task::{spawn_blocking, spawn_local, yield_now};
use tokio::time::timeout;

/// How often whoever waits for a spawn elsewhere has that machine asked how it stands.
pub const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// As JSON. A shim has to be given it in one line, with what Meridian tells the agent before it.
const LONGEST_MESSAGE: usize = 3 << 20;
/// Of a chat for which nobody names one, nor an agent that has its own.
const DEFAULT_HARNESS: HarnessKind = HarnessKind::Claude;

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

/// For whom it is said how a thread stands. What hasn't reached it isn't for everybody ([`Daemon::withhold`]).
#[derive(Clone, Copy)]
pub enum Reader<'a> {
    Caller(&'a Caller),
    /// The machine that has it run here, which looks itself at who asks.
    Asker,
    /// A new session that is told of it. What that may read isn't known yet, so it is what everybody may.
    Successor,
}

/// What a new spawn is started by, as it was when it was asked for.
pub struct Prepared {
    pub project: Project,
    pub place: Place,
    pub source: Source,
    pub env: Vec<(String, String)>,
    pub warnings: Vec<String>,
    pub handoff: Handoff,
}

/// Where its recipe comes from.
pub enum Source {
    New(Box<NewSpawn>, Option<Box<Profile>>),
    Copy(Box<Copied>),
}

/// Of the request without what may differ when it is repeated: its environment, which may be secret too, and the time
/// that is left to wait.
fn input_hash(request: &ClientRequest, runs_on: Option<&str>) -> io::Result<String> {
    // Its key is random and only ever means one input. Either machine may have another build by the time that it is asked
    // for again, which could write the same input in another way.
    if let ClientRequest::RemoteStart(_) | ClientRequest::RemoteStartWithSkills(_) = request {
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

/// `instead` says what to do with the other.
pub fn only_showed(handle: &str, shown: &str, instead: &str) -> io::Error {
    invalid(format!(
        "{handle} has no conversation of its own: it showed that of {shown}. {instead}"
    ))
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
        let operation = lookup(hello.request.wire_op()).expect("every request has a row");
        let caller = self.identify(&via, &hello.origin, operation)?;
        self.remember_session(&hello.origin.claim)?;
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
            asks_person: hello.asks_person,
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
            ClientRequest::Wait {
                handle,
                assignment,
                also,
                timeout_ms,
                through_permissions,
                takes,
            } => {
                let first = Awaited { handle, assignment };
                let wanted = Wanted {
                    of: std::iter::once(first).chain(also).collect(),
                    timeout_ms,
                    through_permissions,
                    takes,
                };
                match self.serve_wait(&mut asked, wanted, connection).await {
                    Ok(()) => return Ok(()),
                    Err(error) => Err(error),
                }
            }
            ClientRequest::Attach { handle, after } => {
                match self.attach(&mut asked, &handle, after, connection).await {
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
        if let ClientRequest::RemoteStart(start) | ClientRequest::RemoteStartWithSkills(start) =
            request
        {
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
            ClientRequest::Spawn(SpawnRequest { task, from, env }) => {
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
                        let delivery = Delivery {
                            text: task.prompt,
                            may_join: true,
                            wake: true,
                            held: None,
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
                part,
                seen,
                counts,
            } => {
                self.confirm(&place, part, &seen, counts)?;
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
            | ClientRequest::RemoteStartWithSkills(_)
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

    pub fn describe(
        &self,
        thread: &Shared,
        assignment: Option<&str>,
        reader: Reader,
    ) -> io::Result<Box<ThreadState>> {
        let thread = thread.borrow();
        let rest = match reader {
            Reader::Caller(caller) => Rest::of(caller),
            Reader::Asker | Reader::Successor => Rest::Nowhere,
        };
        let mut state = self.stands(&thread, assignment, rest)?;
        self.withhold(&thread, &mut state, reader)?;
        if let Reader::Caller(caller) = reader {
            let debt = Debt {
                spawn: thread.handle.clone(),
                assignment: state.assignment.clone(),
            };
            state.may_not_have_arrived = self.is_unsure_of(caller, |it| *it == debt);
        }
        self.last_told.update(|it| it + 1);
        state.sequence = Some(self.last_told.get());
        Ok(state)
    }

    /// The only way out for text that hasn't arrived, held or sent: nobody reads any but the thread itself, those above
    /// it, the person, and whoever sent it.
    fn withhold(&self, thread: &Thread, state: &mut ThreadState, reader: Reader) -> io::Result<()> {
        let caller = match reader {
            Reader::Caller(caller) => caller,
            Reader::Asker => return Ok(()),
            Reader::Successor => {
                state.held.clear();
                state.undelivered.clear();
                return Ok(());
            }
        };
        if state.held.is_empty() && state.undelivered.is_empty() {
            return Ok(());
        }
        let is_own = self.is_own(caller, &thread.handle)?;
        let mut key = caller.key();
        if let Some(remote) = thread.state.process.remote()
            && caller.machine.is_none()
        {
            // That machine knows whoever is above it as the one that started it.
            let who = match is_own && !caller.is_owner() {
                true => &remote.asked.who,
                false => &caller.who,
            };
            key = format!("{}/{}", self.own_id(), who.key());
        }
        let may_read_all = is_own || caller.handle() == Some(&thread.handle);
        let may_read = |from: &String| may_read_all || *from == key;
        state.undelivered.retain(|it| may_read(&it.from));
        state.held.retain(|it| may_read(&it.from));
        // Once it is over, only a command on its own machine goes on with it.
        let is_elsewhere = caller.machine.is_some() || thread.state.process.remote().is_some();
        let can_wake = match self.held_up(thread) {
            Some(HeldUp::OpenTwice) => false,
            // Only its person continues a chat.
            Some(HeldUp::NotOpen) => {
                let is_out_of_reach = state.ended && self.is_out_of_reach(caller, thread)?;
                !(state.ended && is_elsewhere) && !is_out_of_reach && !thread.state.is_chat()
            }
            Some(HeldUp::NotWithThisCli) => false,
            Some(
                HeldUp::NoClient
                | HeldUp::WaitsForPerson
                | HeldUp::RequestOpen
                | HeldUp::OnlyWithPrompts,
            )
            | None => true,
        };
        let waits_for_person = self.held_up(thread).is_some_and(HeldUp::is_for_a_prompt);
        for it in &mut state.held {
            // It goes along with the prompt already, and nothing else brings it.
            let can_wake = can_wake && !(waits_for_person && it.goes_along);
            let is_senders = caller.is_owner() || it.from == key;
            it.may_wake = can_wake && is_senders && thread.state.held.named(&it.id).is_some();
        }
        Ok(())
    }

    /// With all that hasn't arrived, so not to be shown to anybody ([`Self::describe`]).
    pub fn stands(
        &self,
        thread: &Thread,
        assignment: Option<&str>,
        rest: Rest,
    ) -> io::Result<Box<ThreadState>> {
        if let Some(id) = assignment
            && let Some(state) = thread.left_behind(id)?
        {
            return Ok(state);
        }
        let handle = &thread.handle;
        let mut state = thread.describe(assignment, &self.holds(&thread.state)?, rest)?;
        state.conflicted_with = self.conflicts(handle);
        let is_in_chat = self.shown_in(handle).is_some();
        for it in &mut state.held {
            it.goes_along &= is_in_chat;
        }
        state.chat_reports = self.chat_reports(thread)?;
        let receipts = &thread.state.receipts;
        let mut in_question = self.in_question(thread);
        in_question.retain(|it| receipts.is_free(it) && receipts.keeps_open(it));
        state
            .uncertain_reports
            .extend(in_question.iter().map(Awaited::from));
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
            } else {
                let runs = thread.state.process.ended.is_none();
                if runs {
                    (state.status, state.reason, state.ended) = (Status::Ok, None, true);
                    (state.exit_code, state.exit_signal) = (None, None);
                }
                let shown = thread.state.process.shown.as_ref();
                let shown = shown.filter(|_| runs || thread.state.native_id.is_none());
                state.moved_to = shown.map(|it| it.thread.clone());
            }
        }
        Ok(Box::new(state))
    }

    /// A second program in a conversation would write over what the first one does there.
    pub fn must_be_free(&self, handle: &str) -> io::Result<()> {
        let open_in = self.open_in(handle);
        let Some(other) = open_in.iter().find(|it| *it != handle) else {
            if !open_in.is_empty() {
                return Err(invalid(format!("{handle} is still running")));
            }
            return match self.working_in(handle) {
                None => Ok(()),
                Some((other, false)) => Err(invalid(format!(
                    "Meridian has lost sight of what runs in the chat that began as {other}, and {handle} may have an \
                     execution running there. Try again in a few seconds"
                ))),
                Some((other, true)) => Err(invalid(format!(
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
        mut new: NewSpawn,
        env: Environment,
    ) -> io::Result<ClientResponse> {
        let (project, place) = self.placed(asked, new.caller_dir.take(), new.task_dir.take())?;
        let handoff = self.handoff(asked, &new.from, (&project, &place)).await?;
        let prepared = self.prepare(&asked.caller, (project, place), &task, new, handoff, env);
        let prepared = prepared.await?;
        let look = async |asked: &mut Asked| {
            if let Some(answer) = self.repeated(asked)? {
                return Ok(Seen::Answer(answer));
            }
            Ok(Seen::Launch(
                self.launching(&asked.caller, &prepared, &task)?,
                (),
            ))
        };
        match self.clear(asked, look).await? {
            Seen::Answer(answer) => Ok(answer),
            Seen::Launch(cleared, ()) => self.begin(asked, &task, prepared, cleared, None),
        }
    }

    /// What takes a while and leaves no trace: everything that a new spawn needs from its project and Mars.
    pub async fn prepare(
        &self,
        caller: &Caller,
        (project, place): (Project, Place),
        task: &Task,
        mut new: NewSpawn,
        handoff: Handoff,
        env: Environment,
    ) -> io::Result<Prepared> {
        let asked = Chosen {
            agent: new.agent.take(),
            harness: new.harness,
            model: new.model.take(),
        };
        let choice = handoff.choose(asked, std::mem::take(&mut new.skills), None);
        if choice.wanted(LaunchMode::Contained).is_none() && choice.harness.is_none() {
            return Err(handoff.nothing_to_run(caller.program()));
        }
        new.harness = choice.harness;
        // Before a login shell or Mars runs. A variable only ever narrows what these go by.
        let (task_dir, _) = self.may_begin(caller, &project, &place, task, new.harness)?;
        let env = env.read().await?;
        let project = project.with_variables(caller, &env)?;
        if let Some(agent) = choice
            .agent
            .as_ref()
            .filter(|_| new.system_prompt.is_some())
        {
            return Err(invalid(format!(
                "an agent brings its own instructions, and this is to be {agent}. `--agent \"\"` starts it without one"
            )));
        }
        if !choice.skills.is_empty() && new.system_prompt.is_some() {
            return Err(invalid(
                "skills are part of what an agent is instructed with, so they can't be combined with a system prompt. Put that \
                 into the prompt",
            ));
        }
        let settled = self.settle(
            &handoff,
            choice,
            (&project, &task_dir),
            LaunchMode::Contained,
            &env,
        );
        let settled = settled.await?;
        new.model = settled.model;
        Ok(Prepared {
            env,
            warnings: settled.warnings,
            project,
            place,
            source: Source::New(Box::new(new), settled.profile.map(Box::new)),
            handoff,
        })
    }

    /// What can be said against it without the environment or a profile. `harness` once it is known.
    pub fn may_begin(
        &self,
        caller: &Caller,
        project: &Project,
        place: &Place,
        task: &Task,
        harness: Option<HarnessKind>,
    ) -> io::Result<(PathBuf, Limits)> {
        self.takes_new_work()?;
        let config = &project.config.effective_config;
        if let Some(harness) = harness {
            check_headless(config, harness)?;
            must_be_takeable(harness, &task.prompt)?;
        }
        if let Some(text) = &task.description {
            check_description(text)?;
        }
        caller.child_limits(place, config.spawn.max_depth)
    }

    /// What a new spawn is started by, as things stand now.
    pub fn launching(
        &self,
        caller: &Caller,
        prepared: &Prepared,
        task: &Task,
    ) -> io::Result<Launching> {
        let Prepared {
            project,
            place,
            source,
            env,
            ..
        } = prepared;
        let harness = match source {
            Source::New(new, profile) => {
                let harness = profile.as_ref().map(|it| it.harness).or(new.harness);
                harness.ok_or_else(|| invalid(NOTHING_TO_RUN))?
            }
            Source::Copy(copied) => copied.recipe.harness,
        };
        let (task_dir, limits) = self.may_begin(caller, project, place, task, Some(harness))?;
        let mut texts = Texts::default();
        let (recipe, before) = match source {
            Source::Copy(copied) => {
                let held = copied.instructions_held.as_deref();
                (copied.recipe_within(limits)?, Before::Copy(held))
            }
            Source::New(new, profile) => {
                let places = Places::new(project.root.as_deref(), task_dir)?;
                let mut recipe = Recipe {
                    program: new.program.clone(),
                    args: new.args.clone(),
                    model: new.model.clone(),
                    model_override: new.model.clone(),
                    harness_chosen: new.harness.is_some(),
                    ..Recipe::new(harness, LaunchMode::Contained, places, limits)
                };
                match profile {
                    Some(profile) => profile.apply(&mut recipe, &mut texts),
                    None => give_instructions(&mut recipe, &mut texts, new.system_prompt.clone()),
                }
                (recipe, Before::Nothing)
            }
        };
        Ok(Launching::new(
            (recipe, texts),
            &before,
            project,
            caller,
            env,
        ))
    }

    /// Have the spawn on disk before anything of it runs. `report_to` when it is another machine's, which gets its report.
    pub fn begin(
        self: &Rc<Self>,
        asked: &Asked,
        task: &Task,
        Prepared {
            project,
            source,
            mut warnings,
            handoff,
            ..
        }: Prepared,
        cleared: Cleared,
        report_to: Option<ReportTo>,
    ) -> io::Result<ClientResponse> {
        let work = self.work_of(asked, task.work.clone())?;
        let work = work.or_else(|| handoff.work());
        warnings.extend(cleared.warnings);
        let launch = cleared.launch;
        let recipe = launch.recipe();
        let thread = self.next_thread(&project.id, 'p')?;
        let copied = match source {
            Source::Copy(copied) => Some(copied),
            Source::New(..) => None,
        };
        let handle = thread.handle.clone();
        let thread = Rc::new(RefCell::new(thread));
        let attempt = self.next_attempt(&thread);
        let accepted = Accepted {
            successors: Vec::new(),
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
            task_dir: Some(recipe.places.task_dir.clone()),
            cwd: Some(recipe.places.cwd.clone()),
            agent: recipe.agent.clone(),
            work,
            description: task.description.clone().filter(|it| !it.is_empty()),
            forked_from: copied.as_ref().map(|it| it.parent.clone()),
            from_threads: handoff.ids(),
            instructions_held: copied.as_ref().and_then(|it| it.instructions_held.clone()),
            asked_by: Some(self.caller_record(asked)),
            ..project.created(handle.clone(), recipe.limits.clone())
        };
        let introduction = match copied {
            Some(copied) => Some(copied.introduction(&handle, &asked.caller)),
            None => handoff.introduction(),
        };
        let mut message = first_message(
            attempt.2.clone(),
            &asked.caller,
            task.prompt.clone(),
            introduction,
        );
        message.report_to = report_to;
        let start = Start {
            facts: vec![Fact::ThreadCreated(Box::new(created))],
            launch,
            message,
            request: asked.record(&response)?,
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
        if let Some(thread) = &thread {
            self.stays_there(&thread.borrow(), |there| format!("attach --tui {there}"))?;
            self.out_of_the_way(asked, thread).await?;
        }
        let mut handoff = Handoff::default();
        let mut warnings = Vec::new();
        let (project, place) = match &thread {
            Some(_) if !request.from.is_empty() => {
                return Err(invalid(
                    "a chat goes on (--continue) or starts from others (--from), not both",
                ));
            }
            Some(thread) => (self.project_of(thread)?, None),
            None => {
                let (caller_dir, named) = (request.caller_dir.take(), request.task_dir.take());
                let is_named = named.is_some();
                let (project, mut place) = self.placed(asked, caller_dir, named)?;
                handoff = self
                    .handoff(asked, &request.from, (&project, &place))
                    .await?;
                match handoff.place().filter(|_| !is_named) {
                    Some(Ok(it)) => place = it,
                    Some(Err(gone)) => warnings.push(gone),
                    None => {}
                }
                (project, Some(place))
            }
        };
        let project = project.with_variables(&asked.caller, &request.env)?;
        let profile = match &thread {
            Some(thread) => {
                let model = request.model.as_deref();
                let profile = self.profile_again(thread, &project, model, &request.env);
                let profile = profile.await?;
                warnings.extend(profile.iter().flat_map(Profile::warnings));
                profile
            }
            None => {
                let asked = Chosen {
                    agent: request.agent.take(),
                    harness: request.harness,
                    model: request.model.take(),
                };
                let skills = std::mem::take(&mut request.skills);
                let choice = handoff.choose(asked, skills, Some(DEFAULT_HARNESS));
                let directory = place.as_ref().map_or(Path::new(""), Place::path);
                let settled = self.settle(
                    &handoff,
                    choice,
                    (&project, directory),
                    LaunchMode::NativeTui,
                    &request.env,
                );
                let settled = settled.await?;
                (request.harness, request.model) = (settled.harness, settled.model);
                warnings.extend(settled.warnings);
                settled.profile
            }
        };
        let project = &project;
        let is_saved = match &thread {
            Some(thread) => self.is_saved(thread, project, &request.env).await?,
            None => false,
        };
        let look = async |asked: &mut Asked| {
            if let Some(thread) = &thread {
                self.out_of_the_way(asked, thread).await?;
            }
            if let Some(answer) = self.repeated(asked)? {
                return Ok(Seen::Answer(answer));
            }
            self.takes_new_work()?;
            let profile = profile.as_ref();
            let (native_id, recipe, before) = match (&thread, &place) {
                (Some(thread), _) => {
                    let (native_id, recipe) =
                        self.continued_chat(asked, thread, &request, project, profile, is_saved)?;
                    (native_id, recipe, Some(thread.borrow()))
                }
                (None, place) => {
                    let place = place.as_ref().expect("a new chat has one");
                    let (native_id, recipe) =
                        self.new_chat(asked, place, &request, project, profile)?;
                    (native_id, recipe, None)
                }
            };
            let before = before
                .as_ref()
                .map_or(Before::Nothing, |thread| Before::Thread {
                    state: &thread.state,
                    is_taken_over: false,
                });
            let launching = Launching::new(recipe, &before, project, &asked.caller, &request.env);
            Ok(Seen::Launch(launching, native_id))
        };
        let launch = match self.clear(asked, look).await? {
            Seen::Answer(ClientResponse::ChatLaunch(launch)) => launch,
            Seen::Answer(answer) => return Ok(answer),
            Seen::Launch(cleared, native_id) => {
                let begun = thread.map_or(Begun::New(handoff), Begun::Continued);
                self.start_chat(asked, begun, project, warnings, native_id, cleared)?
            }
        };
        self.complete(launch, project).await
    }

    /// Returns once no CLI of a spawn's own has the conversation that a TUI is to open. **A spawn that works is left alone**, also
    /// where it only waits: to close its CLI would fail its assignment. Once that is over the CLI closes by itself.
    async fn out_of_the_way(&self, asked: &mut Asked, thread: &Shared) -> io::Result<()> {
        let (handle, changed) = {
            let thread = thread.borrow();
            (thread.handle.clone(), thread.changed.clone())
        };
        loop {
            let change = changed.notified();
            self.caught_up(asked, &handle).await?;
            self.catch_up_chats().await?;
            self.identify_again(asked)?;
            {
                let thread = thread.borrow();
                let state = &thread.state;
                if state.is_chat() {
                    return Ok(());
                }
                if state.process.cancelling || state.cancel.is_some() {
                    return Err(invalid(format!("{handle} is being cancelled")));
                }
                if state.open_assignment().is_some() {
                    return Err(self.left_alone(&thread)?);
                }
                if state.process.ended.is_some() {
                    return Ok(());
                }
            }
            change.await;
        }
    }

    fn left_alone(&self, thread: &Thread) -> io::Result<io::Error> {
        let (handle, state) = (&thread.handle, &thread.state);
        let holds = self.holds(state)?;
        let what = match state.process.execution.is_some() {
            _ if !thread.permissions().is_empty() => {
                "waits for an answer to what it asks to do".to_owned()
            }
            false if !holds.is_empty() => format!("waits for {}", Debt::spawns(&holds).join(", ")),
            _ => "works".to_owned(),
        };
        let program = Audience::Person.program();
        Ok(refused_as(
            "still_works",
            format!(
                "{handle} {what}, and only one program may have its conversation. `{program} attach {handle}` shows it and takes \
                 messages and answers, and /interrupt there ends what it does. Its own screen opens after that, or once it is done"
            ),
        ))
    }

    /// The native session of a new chat, where its harness takes a name for it, and what it is started by.
    fn new_chat(
        &self,
        asked: &Asked,
        place: &Place,
        request: &ChatStartRequest,
        project: &Project,
        profile: Option<&Profile>,
    ) -> io::Result<(Option<String>, (Recipe, Texts))> {
        let max_depth = project.config.effective_config.spawn.max_depth;
        let (task_dir, limits) = asked.caller.chat_limits(place, max_depth)?;
        let harness = profile.map(|it| it.harness).or(request.harness);
        let harness = harness.unwrap_or(DEFAULT_HARNESS);
        let places = Places::new(project.root.as_deref(), task_dir)?;
        let mut recipe = Recipe::new(harness, LaunchMode::NativeTui, places, limits);
        recipe.harness_chosen = request.harness.is_some();
        let mut texts = Texts::default();
        change_by(&mut recipe, request, profile, &mut texts);
        if profile.is_none() {
            give_instructions(&mut recipe, &mut texts, None);
        }
        let native_id = takes_new_session_id(harness)
            .then(random_uuid)
            .transpose()?;
        Ok((native_id, (recipe, texts)))
    }

    /// Journal a process that the client then starts, as nobody but it can: the CLI needs its terminal. The
    /// server behind it, if it has one, is started here.
    fn start_chat(
        self: &Rc<Self>,
        asked: &Asked,
        begun: Begun,
        project: &Project,
        mut warnings: Vec<String>,
        native_id: Option<String>,
        Cleared {
            launch,
            warnings: more,
        }: Cleared,
    ) -> io::Result<ChatLaunch> {
        let (continued, handoff) = match begun {
            Begun::Continued(thread) => (Some(thread), Handoff::default()),
            Begun::New(handoff) => (None, handoff),
        };
        // A spawn stays what it is, and a new chat has its conversation on the screen.
        let spawn = continued.clone().filter(|it| !it.borrow().state.is_chat());
        let own = continued.clone().filter(|_| spawn.is_none());
        let is_new = own.is_none();
        let thread = match own {
            Some(thread) => thread,
            None => Rc::new(RefCell::new(self.next_thread(&project.id, 'c')?)),
        };
        let recipe = launch.recipe();
        let instructions_changed = launch.instructions_changed;
        warnings.extend(where_a_chat_works(recipe));
        let before = continued.as_ref().unwrap_or(&thread);
        warnings.extend(price(
            &before.borrow().state,
            recipe,
            project,
            instructions_changed,
        ));
        warnings.extend(more);
        let handle = thread.borrow().handle.clone();
        let (proc_num, attempt_id, _) = self.next_attempt(&thread);
        let follow = self.to_follow(&thread.borrow(), proc_num, recipe)?;
        let plan = self.plan_chat(
            &thread.borrow(),
            recipe,
            native_id.as_deref(),
            instructions_changed,
            PlannedFor {
                own_dir: follow.as_ref().map(|it| &*it.directory),
                server: None,
            },
        );
        let plan = plan.map_err(|problem| match &spawn {
            Some(spawn) => invalid(format!(
                "{problem}. `{} attach {}`, without --tui, shows it and takes your messages",
                Audience::Person.program(),
                spawn.borrow().handle
            )),
            None => problem,
        })?;
        let process = ProcessState::new(
            proc_num,
            attempt_id.clone(),
            Runs::Here(Box::new(recipe.clone())),
        );
        let has_server = process.has_server();
        let (tui_attempt_id, record_path) = tui_attempt(&thread.borrow(), &process);
        let answer = ChatLaunch {
            handle: handle.clone(),
            proc_num,
            attempt_id: tui_attempt_id,
            record_path,
            token: String::new(),
            env: Vec::new(),
            proxy_secret: None,
            proxy_secret_variable: tui_secret_variable(recipe.harness).map(str::to_owned),
            program: recipe.program.clone().unwrap_or(plan.program),
            args: plan.args,
            env_remove: plan.env_remove,
            cwd: recipe.places.cwd.clone(),
            project_root: project.root.clone(),
            warnings,
            follow,
        };
        // The client starts the TUI, and this machine at most the server behind it.
        let (server, recipe) = match has_server {
            true => {
                let thread = &thread.borrow();
                let (server, recipe) = self.shim_launch(thread, proc_num, &attempt_id, launch)?;
                (Some(server), recipe)
            }
            false => (None, launch.into_parts(&thread.borrow())?.0),
        };
        let kept = asked.record(&ClientResponse::ChatLaunch(answer.clone()))?;
        let mut facts = Vec::new();
        let mut shown = None;
        if is_new {
            let mut created = Created {
                from_threads: handoff.ids(),
                work: handoff.work(),
                task_dir: Some(recipe.places.task_dir.clone()),
                cwd: Some(recipe.places.cwd.clone()),
                agent: recipe.agent.clone(),
                asked_by: Some(self.caller_record(asked)),
                ..project.created(handle.clone(), recipe.limits.clone())
            };
            // The CLI is told it, so it is known from the start.
            let mut bound = None;
            match (&spawn, native_id) {
                (Some(spawn), Some(native_id)) => {
                    let spawn = spawn.borrow();
                    created.work.clone_from(&spawn.state.work);
                    created.description.clone_from(&spawn.state.description);
                    let thread = spawn.handle.clone();
                    shown = Some(Fact::ProcessShown(Conversation { thread, native_id }));
                }
                (_, native_id) => {
                    let event = native_id.map(|native_id| HarnessEvent::NativeBound { native_id });
                    bound = event.map(|event| Fact::Log { event, at_ms: None });
                }
            }
            facts.push(Fact::ThreadCreated(Box::new(created)));
            facts.extend(bound);
        }
        facts.push(Fact::ProcessStarted {
            proc_num,
            attempt_id,
            recipe: Box::new(recipe),
            instructions_changed,
            // `must_fit` lets no chat have one.
            confinement: None,
        });
        // From this line on, the spawn is on that screen for everybody: nothing else starts it, and messages are kept for the chat.
        facts.extend(shown);
        if !has_server {
            let build = BUILD.to_owned();
            facts.push(Fact::CliAuthorized { build });
        }
        let held = handoff.held(thread.borrow().state.held.next_ids());
        facts.extend(held.into_iter().map(Fact::MessageHeld));
        thread.borrow_mut().record_request(facts, kept)?;
        self.threads.borrow_mut().insert(handle, thread.clone());
        if has_server {
            self.starting.update(|count| count + 1);
        }
        spawn_local(self.clone().supervise_chat(thread, proc_num, server));
        Ok(answer)
    }

    fn own_path(&self) -> io::Result<&str> {
        let path = self.image.path.to_str();
        path.ok_or_else(|| invalid("this program's path isn't UTF-8"))
    }

    /// What the client needs to follow this chat, where it has to do so itself.
    fn to_follow(
        &self,
        thread: &Thread,
        proc_num: u32,
        recipe: &Recipe,
    ) -> io::Result<Option<ToFollow>> {
        if capabilities(recipe.harness).chat_client != ChatClient::Starter {
            return Ok(None);
        }
        let instructions = recipe.system_prompt_hash.as_ref();
        Ok(Some(ToFollow {
            shim_key: String::new(),
            directory: plain_path(&thread.process_file(proc_num, "links")),
            meridian: self.own_path()?.to_owned(),
            instructions: instructions.map(|hash| thread.input_path(hash)),
        }))
    }

    fn plan_chat(
        &self,
        thread: &Thread,
        recipe: &Recipe,
        native_id: Option<&str>,
        instructions_changed: bool,
        PlannedFor { own_dir, server }: PlannedFor,
    ) -> io::Result<TuiPlan> {
        let meridian = self.own_path()?;
        let instructions = recipe.system_prompt_hash.as_ref();
        let instructions = instructions.map(|hash| thread.input_path(hash));
        let plugin = plugins::directory(&self.home, recipe.harness, meridian)?;
        let plan = plan_tui(&TuiRequest {
            kind: recipe.harness,
            native_id,
            is_resume: recipe.resume.is_some(),
            model: recipe.model_there(),
            meridian,
            plugin: plugin.as_deref(),
            own_dir,
            instructions: instructions.as_deref(),
            instructions_changed,
            server,
            passed: &recipe.args,
        });
        plan.map_err(invalid)
    }

    /// Add what isn't kept on disk: the secrets, `[env]`, and where the server behind the TUI listens, once it does.
    async fn complete(
        &self,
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
                        let variable = launch.proxy_secret_variable.as_deref();
                        let server = TuiServer {
                            url,
                            secret_variable: variable.unwrap_or(PROXY_SECRET_VARIABLE),
                        };
                        let native_id = recipe.resume.as_deref();
                        let on = PlannedFor {
                            own_dir: None,
                            server: Some(server),
                        };
                        launch.args = self
                            // Its server is told that of each conversation.
                            .plan_chat(&thread, recipe, native_id, false, on)?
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
        launch.env = with_configured(Vec::new(), &project.config.effective_config.env);
        launch.token = self.key.token(&launch.handle, launch.proc_num);
        if let Some(follow) = &mut launch.follow {
            follow.shim_key = self.key.shim_key(&launch.handle, launch.proc_num);
        }
        Ok(ClientResponse::ChatLaunch(launch))
    }

    /// Whether the CLI can resume this thread's session, by the environment that it is to get.
    async fn is_saved(
        &self,
        thread: &Shared,
        project: &Project,
        env: &[(String, String)],
    ) -> io::Result<bool> {
        let (harness, native_id, directory) = {
            let thread = thread.borrow();
            let state = &thread.state;
            match (state.process.recipe(), &state.native_id) {
                (Some(recipe), Some(native_id)) if state.is_chat() => {
                    (recipe.harness, native_id.clone(), recipe.places.cwd.clone())
                }
                // A spawn's was saved before it had anything to say.
                _ => return Ok(true),
            }
        };
        let env = with_configured(env.to_vec(), &project.config.effective_config.env);
        let look = move || {
            let cli = Surroundings {
                env: &env,
                directory: &directory,
            };
            is_session_saved(harness, &native_id, cli)
        };
        spawn_blocking(look).await.map_err(io::Error::other)?
    }

    /// The native session of an ended chat or spawn, and how a TUI goes on with it. **A chat is begun again under the same
    /// native ID when its harness has saved no session yet**, as Claude does until there is a message.
    fn continued_chat(
        &self,
        asked: &Asked,
        thread: &Shared,
        request: &ChatStartRequest,
        project: &Project,
        profile: Option<&Profile>,
        is_saved: bool,
    ) -> io::Result<(Option<String>, (Recipe, Texts))> {
        let thread = thread.borrow();
        let (handle, state) = (&thread.handle, &thread.state);
        let (Some(recipe), Some(granted)) = (state.process.recipe(), &state.granted) else {
            return Err(invalid(format!("nothing says how {handle} was started")));
        };
        self.must_be_free(handle)?;
        let is_chat = state.is_chat();
        let native_id = match is_chat {
            // Absent when its TUI never got as far as one, where the harness names it.
            true => state.native_id.clone(),
            false => Some(conversation(state)?.clone()),
        };
        if native_id.is_none()
            && let Some(shown) = &state.process.shown
        {
            let shown = &shown.thread;
            let program = Audience::Person.program();
            let instead = format!("`{program} --continue {shown}` opens it");
            return Err(only_showed(handle, shown, &instead));
        }
        let mut recipe = recipe.clone();
        recipe.mode = LaunchMode::NativeTui;
        let max_depth = project.config.effective_config.spawn.max_depth;
        recipe.limits = asked
            .caller
            .waking_limits(granted, &recipe.places, false, max_depth)?;
        recipe.resume = native_id.clone().filter(|_| is_saved);
        let mut texts = Texts::default();
        change_by(&mut recipe, request, profile, &mut texts);
        Ok((native_id, (recipe, texts)))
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
                thread.record_of(proc_num, vec![Fact::Log { event, at_ms: None }])?;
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
        // First, so that a crash in between leaves the assignment open, and doing it again finishes it. What the
        // thread is owed by a spawn that is another's by now is only let go of: that one works for the other.
        for spawn in self.running_below(handle) {
            self.cancel(&spawn, None)?;
        }
        let done = ClientResponse::Done;
        let record = asked.record(&done)?;
        let debts = self.holds(&thread.borrow().state)?;
        thread
            .borrow_mut()
            .record_request(vec![Fact::AssignmentWaived { debts }], record)?;
        self.follow_up();
        Ok(done)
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
                false => Some(self.describe(thread, None, Reader::Caller(&asked.caller))?),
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
                                    let rest = Rest::of(&asked.caller);
                                    Room::new(Room::LINE, rest).fit_line(&mut line, &path);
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

/// How a chat's process comes about.
enum Begun {
    New(Handoff),
    Continued(Shared),
}

/// What a TUI has beside the recipe, of which each kind has one.
struct PlannedFor<'a> {
    own_dir: Option<&'a Path>,
    server: Option<TuiServer<'a>>,
}

/// What the person asks for a chat, new or not.
fn change_by(
    recipe: &mut Recipe,
    request: &ChatStartRequest,
    profile: Option<&Profile>,
    texts: &mut Texts,
) {
    recipe.program = request.program.clone().or(recipe.program.take());
    if !request.args.is_empty() {
        recipe.args = request.args.clone();
    }
    recipe.terminal = Some(request.terminal.clone());
    change_model(recipe, request.model.as_deref(), profile, texts);
}

/// Go on by a new profile, or as held by the one before, with another model where the thread has none. A model by another of its names
/// changes nothing.
pub fn change_model(
    recipe: &mut Recipe,
    model: Option<&str>,
    profile: Option<&Profile>,
    texts: &mut Texts,
) {
    if let Some(profile) = profile {
        return profile.apply(recipe, texts);
    }
    recipe.hold_to_profile();
    let Some(model) = model else {
        return;
    };
    if !is_model_of(recipe, model) {
        recipe.model = Some(model.to_owned());
        recipe.harness_model = None;
    }
    recipe.model_override = Some(model.to_owned());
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
pub fn must_be_takeable(harness: HarnessKind, message: &str) -> io::Result<()> {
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
