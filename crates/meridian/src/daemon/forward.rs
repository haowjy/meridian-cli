//! Asking another machine for a client here. The request goes on as it is, but for who asks and what only this machine
//! knows, and every answer comes back with the names that work here. The other side of it is `remote.rs`.

use super::control::may_control;
use super::describe::Reader;
use super::hub_problems::{failed, invalid, problem};
use super::link::Phase;
use super::peers::{Known, TrustedPeer};
use super::permissions::{is_kept_from, keep_from_agents};
use super::remote::{Via, finish};
use super::requests::Asked;
use super::state::Fact;
use super::{Daemon, Shared, refusal};
use crate::hub::frame::CircuitEnd;
use crate::hub::peer::{self, Failed, Peer};
use crate::limits::{Audience, Origin, Who, is_handle, refused};
use crate::machine::is_machine_id;
use crate::platform::ServerStream;
use crate::transport::Connection;
use crate::wire::{
    ChatStartRequest, ClientHello, ClientRequest, ClientResponse, Continued, Opening, RemoteScope,
    SpawnFrom, SpawnRequest, ThreadState, ThreadSummary, refused_as, unix,
};
use serde::de::IgnoredAny;
use std::error::Error;
use std::io;
use std::rc::Rc;
use std::time::Duration;
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep};

/// How long a caller waits for a machine that was there a moment ago.
const COMING_BACK: Duration = Duration::from_secs(5);
const AGAIN: Duration = Duration::from_millis(200);

/// A text of another machine's, with the threads in it named as they are here. They would mean others here, and an
/// agent does what a text says.
pub fn with_names(text: &str, machine: &str) -> String {
    let is_part = |it: char| it.is_alphanumeric() || matches!(it, '/' | '-' | '_');
    let mut named = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let word = rest.find(|it| !is_part(it)).unwrap_or(rest.len());
        if is_handle(&rest[..word]) {
            named += &format!("{machine}/");
        }
        let end = rest[word..]
            .find(is_part)
            .map_or(rest.len(), |it| word + it);
        named += &rest[..end];
        rest = &rest[end..];
    }
    named
}

/// What another machine has said, as its words are given here.
pub fn answered(name: &str, message: &str) -> String {
    format!("{name} answers: {}", with_names(message, name))
}

/// A machine speaks for its own threads, which it names by the handle alone. Those of others are left out of a list, and an
/// answer about one is none. What it says of its own may name others, such as their parents.
fn keep_its_own(response: &mut ClientResponse) {
    if let Some(successors) = response.successors_mut() {
        successors.retain(|it| is_handle(&it.handle));
    }
    let handle = match response {
        ClientResponse::Threads(list) => {
            let is_its_own = |it: &ThreadSummary| {
                let mut ids = [&it.spawn_id, &it.chat_id].into_iter().flatten();
                is_handle(&it.handle) && ids.all(|id| *id == it.handle)
            };
            return list.threads.retain(is_its_own);
        }
        ClientResponse::Accepted(accepted) => &accepted.handle,
        ClientResponse::Held(held) => &held.handle,
        ClientResponse::Thread(thread) | ClientResponse::Waited { thread, .. } => &thread.handle,
        _ => return,
    };
    if !is_handle(handle) {
        let why = "about a thread that isn't its own, which only that one's machine can tell of";
        *response = refusal(&refused_as("unreadable_answer", why));
    }
}

/// Who is to see to a request.
pub enum Route {
    Here,
    /// This machine, which has a new spawn run on the one with this ID.
    StartOn(String),
    Ask(Addressee),
}

/// Another machine that is to answer.
pub struct Addressee {
    machine: TrustedPeer,
    /// The thread here of a spawn that this machine started there. The caller's rights over it are looked at here, and
    /// what comes back is said of this one.
    spawn: Option<Shared>,
}

struct There {
    asked: Asked,
    asking: Connection<Peer>,
    /// What takes back that the caller is owed the report, should its message not be taken.
    not_owed: Option<Fact>,
}

enum Sent {
    There(Box<There>),
    /// No connection with a machine that is trusted, and why.
    Nowhere(io::Error),
}

/// What only the machine that runs a spawn can do or say of it while it runs.
pub fn goes_to_runner(request: &ClientRequest) -> bool {
    matches!(
        request,
        ClientRequest::Attach { .. }
            | ClientRequest::Answer { .. }
            | ClientRequest::Interrupt { .. }
            | ClientRequest::Done { .. }
            | ClientRequest::Rearm { .. }
            | ClientRequest::Message { .. }
    )
}

impl Daemon {
    /// A trusted machine by its name or ID here, or `None` for this one. **Only what this machine holds itself says which
    /// one is meant**, never what the hub calls any of them.
    pub fn machine_called(&self, who: &str) -> io::Result<Option<TrustedPeer>> {
        let own = self.own()?;
        let mut trusted = self.hub_files().trusted()?.into_iter();
        let peer = trusted.find(|it| it.is_meant_by(who));
        match (own.is_meant_by(who), peer) {
            (true, None) => Ok(None),
            (false, Some(peer)) => Ok(Some(peer)),
            (true, Some(peer)) => Err(invalid(format!(
                "{who} is this machine's own name and that of the trusted machine {}. Name the one you mean by its ID; \
                 this one's is {}",
                peer.machine_id, own.machine_id
            ))),
            (false, None) => {
                let view = self.link.view();
                if view.named.as_ref().is_some_and(|it| it.name == who) {
                    return Err(invalid(format!(
                        "{who} is only what the hub calls this machine. Here it is {}, or {}",
                        own.name, own.machine_id
                    )));
                }
                Err(not_trusted(who))
            }
        }
    }

    /// Where a request goes. What names a machine is taken out of it.
    ///
    /// **A spawn that another machine runs for this one has one name here.** What that machine calls it, `desk/p7`, means
    /// the thread here from this point on, for as long as it runs. That machine is asked only for what it alone knows or
    /// can do.
    pub fn addressee(&self, hello: &mut ClientHello) -> io::Result<Route> {
        if let Some(machine) = self.named_machine(hello)? {
            let id = &machine.machine_id;
            if let ClientRequest::Spawn(SpawnRequest { from, .. }) = &hello.request {
                match from {
                    SpawnFrom::New(new) if !new.from.is_empty() => {
                        return Err(invalid(format!(
                            "a spawn on another machine can't be started --from a session yet. Say in its prompt what it has to know, or \
                             run it on {name}, where a session of this machine is {own}/<handle>: {person} spawn --from {own}/<handle> \
                             --agent <name> --prompt <text>",
                            name = machine.name,
                            own = self.own()?.name,
                            person = Audience::Person.program(),
                        )));
                    }
                    SpawnFrom::New(_) => return Ok(Route::StartOn(id.clone())),
                    SpawnFrom::Continued(_) => {}
                    SpawnFrom::Fork(_) => {
                        return Err(invalid(
                            "a fork runs where the conversation is, so far without another machine. `spawn --machine` \
                             starts a new one there",
                        ));
                    }
                }
            }
            let own = match hello.request.target_mut() {
                Some(target) => self.started_there(id).remove(target),
                None => None,
            };
            let own = own.map(|it| it.handle);
            let (Some(own), Some(target)) = (own, hello.request.target_mut()) else {
                let spawn = None;
                return Ok(Route::Ask(Addressee { machine, spawn }));
            };
            *target = own;
        } else if let ClientRequest::Spawn(SpawnRequest {
            from: SpawnFrom::New(new),
            ..
        }) = &mut hello.request
            // `--machine` with the name of this one.
            && let Some(directory) = new.task_dir_there.take()
        {
            new.task_dir = Some(directory.into());
        }
        if !goes_to_runner(&hello.request) {
            return Ok(Route::Here);
        }
        let handle = hello.request.target_mut().cloned().unwrap_or_default();
        let Some((id, there)) = self.runs_there(&handle) else {
            return Ok(Route::Here);
        };
        let name = self.machine_name(&id);
        let trusted = self.hub_files().trusted()?;
        let machine = trusted.into_iter().find(|it| it.machine_id == id);
        let machine = machine.ok_or_else(|| not_trusted(&name))?;
        if there.is_none() {
            return Err(invalid(format!("{handle} hasn't started on {name} yet")));
        }
        let spawn = Some(self.thread(&handle)?);
        Ok(Route::Ask(Addressee { machine, spawn }))
    }

    fn named_machine(&self, hello: &mut ClientHello) -> io::Result<Option<TrustedPeer>> {
        let mut target = hello.request.target_mut();
        let named = target.as_ref().and_then(|it| it.split_once('/'));
        let named = named.map(|(machine, handle)| (machine.to_owned(), handle.to_owned()));
        // Most requests name none, and no file is read for them.
        if hello.machine.is_none() && named.is_none() {
            return Ok(None);
        }
        let option = hello.machine.take();
        let meant = option.as_deref().map(|it| self.machine_called(it));
        let meant = meant.transpose()?;
        let Some((machine, handle)) = named else {
            return Ok(meant.flatten());
        };
        let peer = self.machine_called(&machine)?;
        let id = |it: &Option<TrustedPeer>| it.as_ref().map(|it| it.machine_id.clone());
        if let (Some(option), Some(meant)) = (option, meant)
            && id(&meant) != id(&peer)
        {
            return Err(invalid(format!(
                "--machine {option} and {machine}/{handle} name two machines"
            )));
        }
        if let Some(target) = &mut target {
            **target = handle;
        }
        Ok(peer)
    }

    /// Have another machine answer, for as long as both it and the client are there. When it is cut off, the client is
    /// too if it may ask again, and else is told.
    pub async fn forward(
        self: &Rc<Self>,
        mut connection: Connection<ServerStream>,
        mut hello: ClientHello,
        to: &Addressee,
    ) -> io::Result<()> {
        let Addressee { machine, spawn } = to;
        let operation = hello.request.operation();
        let mut answers = match &hello.request {
            ClientRequest::Answer { request_id, .. } => Some(request_id.clone()),
            _ => None,
        };
        let goes_on = matches!(&hello.request, ClientRequest::Attach { after: Some(_), .. });
        // As that machine calls it.
        let messaged = match (&hello.request, spawn) {
            (ClientRequest::Message { handle, .. }, None) => Some(handle.clone()),
            (ClientRequest::Message { .. }, Some(spawn)) => {
                let spawn = spawn.borrow();
                spawn
                    .state
                    .process
                    .remote()
                    .and_then(|it| it.handle.clone())
            }
            _ => None,
        };
        // As the client can name it.
        let target = hello.request.target_mut().map(|it| match spawn {
            Some(_) => it.clone(),
            None => format!("{}/{it}", machine.name),
        });
        // Whoever leaves before anything is sent has asked for nothing.
        let sent = tokio::select! {
            sent = self.pass_on(hello, to) => sent,
            _ = connection.receive::<IgnoredAny>() => return Ok(()),
        };
        let There {
            asked,
            mut asking,
            mut not_owed,
        } = match sent {
            Ok(Sent::There(both)) => *both,
            Ok(Sent::Nowhere(error)) if goes_on => {
                let why = error.to_string();
                return connection.send(&ClientResponse::Away { why }).await;
            }
            Ok(Sent::Nowhere(error)) | Err(error) => {
                return connection.send(&refusal(&error)).await;
            }
        };
        // That machine says that it is over on this connection, and brings the report on another, perhaps later. Until
        // then it runs on here.
        let mut awaits_report = false;
        loop {
            let answer = tokio::select! {
                answer = asking.receive::<ClientResponse>() => answer,
                state = self.once_over(&asked, spawn.as_ref()), if awaits_report => {
                    Ok(Some(ClientResponse::Thread(state?)))
                }
                // Dropped, the connection tells the other side that nobody waits.
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            };
            let response = match answer {
                Ok(Some(mut response)) => {
                    if let ClientResponse::Error { message, code, .. } = &response
                        && code == "refused"
                    {
                        self.note_refusal(&asked, &refused(answered(&machine.name, message)));
                    }
                    if let Some(spawn) = spawn {
                        if let Some(not_owed) = not_owed.take()
                            && !matches!(response, ClientResponse::Accepted(_))
                        {
                            spawn.borrow_mut().record(vec![not_owed])?;
                            self.follow_up();
                        }
                        if matches!(response, ClientResponse::Done)
                            && let Some(id) = answers.take()
                        {
                            spawn.borrow_mut().close_permission(id);
                            self.follow_up();
                        }
                        let is_over = |it: &ClientResponse| match it {
                            ClientResponse::Thread(it) => it.ended,
                            _ => false,
                        };
                        awaits_report |= is_over(&response);
                        self.say_of(&asked, &machine.name, spawn, &mut response)?;
                        awaits_report &= !is_over(&response);
                    }
                    let from = spawn.is_none().then_some(machine);
                    self.name_threads(&mut response, from);
                    keep_from_agents(&asked, &mut response);
                    if let ClientResponse::Line { line, .. } = &response
                        && is_kept_from(&asked, line)
                    {
                        continue;
                    }
                    if let Some(handle) = &messaged {
                        let id = format!("{}/{handle}", machine.machine_id);
                        let spawn = spawn.as_ref().map(|it| it.borrow());
                        let caller = &asked.caller;
                        self.add_successors(caller, spawn.as_deref(), id, &mut response);
                    }
                    response
                }
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    let name = &machine.name;
                    let message = format!(
                        "{name} has answered, and this Meridian can't read what: {name} may have a newer one. What \
                         was asked for may have been done"
                    );
                    refusal(&crate::wire::refusal(
                        message,
                        "unreadable_answer".to_owned(),
                    ))
                }
                Ok(None) | Err(_) if !operation.idempotent => {
                    refusal(&operation.unknown_outcome(target.as_deref(), asked.caller.program()))
                }
                // The end of the answers, or a cut.
                Ok(None) => {
                    spawn_local(finish(asking));
                    return Ok(());
                }
                Err(_) => return Ok(()),
            };
            let is_over = !matches!(
                response,
                ClientResponse::Thread(_) | ClientResponse::Line { .. }
            );
            connection.send(&response).await?;
            if is_over {
                spawn_local(finish(asking));
                return Ok(());
            }
        }
    }

    /// Checked before the other machine is dialed, and again after: a cancel may have come meanwhile.
    async fn pass_on(
        &self,
        mut hello: ClientHello,
        Addressee { machine, spawn }: &Addressee,
    ) -> io::Result<Sent> {
        let name = &machine.name;
        let operation = hello.request.operation();
        if operation.remote_scope == RemoteScope::None {
            if let ClientRequest::Spawn(SpawnRequest {
                from: SpawnFrom::Continued(Continued { handle: there, .. }),
                ..
            }) = &hello.request
            {
                let person = Audience::Person.program();
                let caller = hello.origin.claim.audience().program();
                return Err(refused_as(
                    "not_remote",
                    format!(
                        "so far a spawn is continued only on its own machine. Run it on {name}: {person} spawn --continue \
                         {there} --prompt <text>. From here `{caller} spawn show {name}/{there}` has its report, \
                         and `spawn --machine {name}` starts a new one there"
                    ),
                ));
            }
            if let ClientRequest::ChatStart(ChatStartRequest {
                resume: Some(there),
                ..
            }) = &hello.request
            {
                let person = Audience::Person.program();
                return Err(refused_as(
                    "not_remote",
                    format!(
                        "a conversation opens in its CLI's own screen only on its own machine. Run it on {name}: {person} \
                         attach --tui {there}. From here `{person} attach {name}/{there}` shows a spawn and takes messages"
                    ),
                ));
            }
            let what = operation.cli_command.unwrap_or(operation.name);
            return Err(refused_as(
                "not_remote",
                format!("`{what}` can't be asked of another machine yet. Run it on {name}"),
            ));
        }
        let mut asked = self.asked(&mut hello, Via::Local, None).await?;
        if let Some(handle) = asked.target.as_mut().filter(|_| spawn.is_none()) {
            *handle = format!("{name}/{handle}");
        }
        // Of its own threads that machine knows whose they are.
        let permit = |asked: &Asked| match spawn {
            Some(spawn) => self.permit_there(asked, spawn),
            None => Ok(asked.caller.who.clone()),
        };
        permit(&asked).inspect_err(|error| self.note_refusal(&asked, error))?;
        if let Some(spawn) = spawn
            && let Some(target) = hello.request.target_mut()
            && let Some(remote) = spawn.borrow().state.process.remote()
        {
            target.clone_from(&remote.asked.key);
        }
        self.make_portable(&asked, &mut hello.request, name)?;
        let peer = match self.reach(&machine.machine_id).await {
            Ok(peer) => peer,
            Err(error) if self.trusts(&machine.machine_id).is_some() => {
                return Ok(Sent::Nowhere(error));
            }
            Err(error) => return Err(error),
        };
        self.identify_again(&mut asked)?;
        let who = permit(&asked)?;
        let not_owed = match (spawn, &hello.request) {
            (Some(spawn), ClientRequest::Message { .. }) => self.owe_ahead(&asked, spawn)?,
            _ => None,
        };
        let opening = Opening::client(Origin::elsewhere(who), hello.key, hello.request);
        let mut asking = Connection::new(peer);
        match asking.send(&opening).await {
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Err(error),
            // What it got of that, reading its answer shows.
            _ => Ok(Sent::There(Box::new(There {
                asked,
                asking,
                not_owed,
            }))),
        }
    }

    /// Only this machine knows which of its threads asks, and so whom it owes the report of what the message joins. It
    /// says so before the message goes: an answer that is lost then costs nobody a report. Returns what takes it back.
    fn owe_ahead(&self, asked: &Asked, spawn: &Shared) -> io::Result<Option<Fact>> {
        let handle = spawn.borrow().handle.clone();
        let Some(caller) = asked.caller.handle() else {
            return Ok(None);
        };
        if !self.is_below(&handle, caller)? {
            return Ok(None);
        }
        let mut spawn = spawn.borrow_mut();
        let Some(joined) = spawn.state.open_assignment() else {
            return Ok(None);
        };
        let is_owed = joined
            .messages
            .iter()
            .any(|it| it.owed && it.from == caller);
        if is_owed {
            return Ok(None);
        }
        let (assignment, to) = (joined.id.clone(), caller.to_owned());
        let not_owed = Fact::ReportNotOwedTo {
            assignment: assignment.clone(),
            to: to.clone(),
        };
        spawn.record(vec![Fact::ReportOwedTo { assignment, to }])?;
        Ok(Some(not_owed))
    }

    /// Whether the caller may do this to a spawn there, and in whose name that machine is asked: it knows the spawn by
    /// whoever started it, and takes what comes from a stranger for a note.
    fn permit_there(&self, asked: &Asked, spawn: &Shared) -> io::Result<Who> {
        self.permit(asked)?;
        let caller = &asked.caller;
        let spawn = spawn.borrow();
        let process = &spawn.state.process;
        let is_own = self.is_own(caller, &spawn.handle)?;
        let name = asked.operation.name;
        if process.cancelling && name != "attach" {
            return Err(invalid(format!("{} is being cancelled", spawn.handle)));
        }
        if is_own && !caller.is_owner() {
            may_control(caller, &spawn)?;
        }
        Ok(match process.remote() {
            Some(remote) if is_own && !caller.is_owner() => remote.asked.who.clone(),
            _ => caller.who.clone(),
        })
    }

    /// How a spawn there stands once it is over here.
    async fn once_over(
        &self,
        asked: &Asked,
        spawn: Option<&Shared>,
    ) -> io::Result<Box<ThreadState>> {
        let Some(spawn) = spawn else {
            return std::future::pending().await;
        };
        let changed = spawn.borrow().changed.clone();
        loop {
            let change = changed.notified();
            if spawn.borrow().state.process.ended.is_some() {
                return self.describe(spawn, None, Reader::Caller(&asked.caller));
            }
            change.await;
        }
    }

    /// An answer about a spawn there, as one about its thread here.
    fn say_of(
        &self,
        asked: &Asked,
        machine: &str,
        spawn: &Shared,
        response: &mut ClientResponse,
    ) -> io::Result<()> {
        // They are its own, and this one is named as it is here.
        if let Some(successors) = response.successors_mut() {
            let id = spawn
                .borrow()
                .state
                .process
                .remote()
                .map(|it| it.asked.machine.clone());
            successors.retain(|it| is_handle(&it.handle));
            for it in successors {
                it.handle = format!("{}/{}", id.as_deref().unwrap_or(machine), it.handle);
            }
        }
        match response {
            ClientResponse::Thread(state) => {
                spawn.borrow_mut().hear(state.clone());
                *state = self.describe(spawn, None, Reader::Caller(&asked.caller))?;
            }
            ClientResponse::Held(held) => held.handle.clone_from(&spawn.borrow().handle),
            ClientResponse::Accepted(accepted) => {
                let spawn = spawn.borrow();
                let joined = spawn.state.assignments.last();
                accepted.assignment = joined.map_or(String::new(), |it| it.id.clone());
                accepted.handle.clone_from(&spawn.handle);
            }
            ClientResponse::Error { message, how, .. } => {
                *message = answered(machine, message);
                *how = how.as_deref().map(|it| with_names(it, machine));
            }
            _ => {}
        }
        Ok(())
    }

    /// Without what means something here alone: a directory, and an environment, which is also secret.
    fn make_portable(
        &self,
        asked: &Asked,
        request: &mut ClientRequest,
        machine: &str,
    ) -> io::Result<()> {
        match request {
            ClientRequest::Message { env, .. } => env.clear(),
            ClientRequest::SpawnList {
                project,
                project_root,
                global,
                ..
            } => {
                let Some(directory) = project_root.take().filter(|_| !*global) else {
                    return Ok(());
                };
                let here = self.project_for(asked, &directory)?;
                if here.root.is_none() || project.is_some() {
                    return Ok(());
                }
                if !here.shared {
                    return Err(invalid(format!(
                        "{machine} can't tell which project this is: it has no `project.id` in its meridian.toml. \
                         --global lists what {machine} has of every project"
                    )));
                }
                *project = Some(here.id);
            }
            _ => {}
        }
        Ok(())
    }

    /// Name threads so that a command here means the same ones. Machines tell each other of their own by the handle
    /// alone, and of another's with that one's ID before it.
    ///
    /// One that it runs for this machine now has its own thread here, and is called by that. While it does, `desk/p7` means
    /// that one, so nothing can be asked by it of a row of the same name that isn't by our start, and lists leave it out:
    /// its owner has gone on with the thread, or was set back to an older copy.
    pub fn name_threads(&self, response: &mut ClientResponse, from: Option<&TrustedPeer>) {
        if from.is_some() {
            keep_its_own(response);
        }
        let (mut own, mut trusted, mut started) = (None, None, None);
        if let (Some(from), ClientResponse::Threads(list)) = (from, &mut *response) {
            let ours = &*started.insert(self.started_there(&from.machine_id));
            let is_named = |it: &ThreadSummary| {
                let own = ours.get(&it.handle);
                own.is_none_or(|own| it.start.as_ref() == Some(&own.start))
            };
            list.threads.retain(is_named);
        }
        for name in response.names_mut() {
            let of_other = name.split_once('/').filter(|(id, _)| is_machine_id(id));
            let Some((id, handle)) = of_other else {
                if let Some(from) = from {
                    let id = &from.machine_id;
                    let started = started.get_or_insert_with(|| self.started_there(id));
                    *name = match started.get(name.as_str()) {
                        Some(own) => own.handle.clone(),
                        None => format!("{}/{name}", from.name),
                    };
                }
                continue;
            };
            if own.get_or_insert_with(|| self.own_id()) == id {
                *name = handle.to_owned();
                continue;
            }
            let trusted =
                trusted.get_or_insert_with(|| self.hub_files().trusted().unwrap_or_default());
            if let Some(peer) = trusted.iter().find(|it| it.machine_id == id) {
                *name = format!("{}/{handle}", peer.name);
            }
        }
        match response {
            ClientResponse::Threads(list) => {
                for thread in &mut list.threads {
                    thread.start = None;
                    if let Some(id) = &mut thread.started_for {
                        *id = self.machine_name(id);
                    }
                }
            }
            ClientResponse::Thread(it) | ClientResponse::Waited { thread: it, .. } => {
                it.sequence = None;
            }
            _ => {}
        }
        let Some(TrustedPeer { name, .. }) = from else {
            return;
        };
        match response {
            ClientResponse::Thread(thread) | ClientResponse::Waited { thread, .. } => {
                thread.machine = Some(name.clone());
            }
            ClientResponse::Threads(list) => {
                list.machine = name.clone();
                for thread in &mut list.threads {
                    thread.machine = Some(name.clone());
                }
            }
            ClientResponse::Error { message, how, .. } => {
                *message = answered(name, message);
                *how = how.as_deref().map(|it| with_names(it, name));
            }
            _ => {}
        }
    }

    /// A connection to a machine that is trusted. Until there is one nothing has been
    /// asked, so failing to get one can be tried again.
    ///
    /// A machine that has just come back can still look offline, and so can all of them just after this one has. So
    /// one that the hub shows as online, as it does for up to 45 seconds after it was lost, is waited for a moment. One
    /// that has been away for longer isn't.
    pub async fn reach(&self, machine_id: &str) -> io::Result<Peer> {
        let until = Instant::now() + COMING_BACK;
        loop {
            // Each time, as it may have been removed.
            let trusted = self.hub_files().trusted()?;
            let peer = trusted.iter().find(|it| it.machine_id == machine_id);
            let peer = peer.ok_or_else(|| not_trusted(machine_id))?;
            let gone = Failed::Circuit(CircuitEnd::HubGone);
            let failed = match self.link.online() {
                None => gone,
                Some((circuits, device)) => {
                    match peer::connect(&circuits, &device, &peer.into()).await {
                        Ok(connected) => {
                            self.note_met(machine_id, None);
                            return Ok(connected);
                        }
                        Err(failed) => failed,
                    }
                }
            };
            let left = until.saturating_duration_since(Instant::now());
            if !self.may_come(&peer.machine_id, &failed, left) {
                self.note_met(machine_id, Some(&failed));
                return Err(self.unreachable(peer, &failed));
            }
            sleep(AGAIN).await;
        }
    }

    /// Whether what is missing may be there within this time.
    fn may_come(&self, machine_id: &str, failed: &Failed, left: Duration) -> bool {
        use CircuitEnd::{HubGone, MachineGone, Offline};
        if left.is_zero() || !matches!(failed, Failed::Circuit(HubGone | MachineGone | Offline)) {
            return false;
        }
        let view = self.link.view();
        match view.phase {
            Phase::Off | Phase::Unusable => false,
            Phase::Dialing => true,
            Phase::Waiting { next_try } => next_try <= unix() + left.as_secs(),
            Phase::Connected { .. } => match view.known.get(machine_id) {
                Some(Known::Machine(it)) => it.connection.is_some(),
                _ => false,
            },
        }
    }

    fn unreachable(&self, peer: &TrustedPeer, why: &Failed) -> io::Error {
        let name = &peer.name;
        if !self.link.is_connected() {
            return self.not_connected();
        }
        // The person gets no reason that a hub could have made up. It may still help whoever looks for the fault.
        if let Some(source) = why.source() {
            super::daemon_log!("no connection with {name}: {source}");
        }
        let code = match why {
            Failed::Circuit(CircuitEnd::Offline | CircuitEnd::MachineGone) => "machine_offline",
            Failed::Unproven(_) => "machine_unproven",
            _ => "machine_unreachable",
        };
        const UNSENT: &str = "Nothing was sent to it.";
        let (why, next_step) = match self.silence(&peer.machine_id) {
            Some(it) => (it.message, format!("{} {UNSENT}", it.next_step)),
            None => (why.to_string(), UNSENT.to_owned()),
        };
        let message = format!("there is no connection with {name}: {why}");
        failed(&problem(code, message, next_step))
    }
}

pub fn not_trusted(who: &str) -> io::Error {
    invalid(format!(
        "no machine {who} is trusted here. `hub list` shows those that are"
    ))
}

#[cfg(test)]
mod tests {
    use super::with_names;

    #[test]
    fn a_text_from_elsewhere_names_the_threads_there() {
        for (text, named) in [
            (
                "p7's reply; `spawn --continue p7` wakes it",
                "desk/p7's reply; `spawn --continue desk/p7` wakes it",
            ),
            ("c1, p22.", "desk/c1, desk/p22."),
            (
                "own/p7 /tmp/p7/x p-7 p7x \u{e9}p7 pc",
                "own/p7 /tmp/p7/x p-7 p7x \u{e9}p7 pc",
            ),
            ("", ""),
        ] {
            assert_eq!(with_names(text, "desk"), named);
        }
    }
}
