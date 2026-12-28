//! Asking another machine for a client here. The request goes on as it is, but for who asks and what only this machine
//! knows, and every answer comes back with the names that work here. The other side of it is `remote.rs`.

use super::hub_problems::{failed, invalid, problem};
use super::link::Phase;
use super::peers::{Known, TrustedPeer};
use super::remote::{Via, finish};
use super::requests::{Asked, check_control, goes_to_runner};
use super::{Daemon, Shared, refusal};
use crate::hub::frame::CircuitEnd;
use crate::hub::peer::{self, Failed, Peer};
use crate::limits::{Origin, Who, is_handle};
use crate::machine::is_machine_id;
use crate::platform::ServerStream;
use crate::registry::lookup;
use crate::transport::Connection;
use crate::wire::{
    ClientHello, ClientRequest, ClientResponse, Opening, RemoteScope, now_ms, refused_as, unix,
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

/// Who is to answer, when that isn't this daemon.
pub struct Addressee {
    machine: TrustedPeer,
    /// The thread here of a spawn that this machine started there. The caller's rights over it are looked at here, and
    /// what comes back is said of this one.
    spawn: Option<Shared>,
}

impl Daemon {
    /// A trusted machine by its name or ID here, or `None` for this one.
    pub fn machine_called(&self, who: &str) -> io::Result<Option<TrustedPeer>> {
        let own = self.own()?;
        if who == own.machine_id || who == own.name {
            return Ok(None);
        }
        let mut trusted = self.hub_files().trusted()?.into_iter();
        let peer = trusted.find(|it| it.is_meant_by(who));
        peer.map(Some).ok_or_else(|| not_trusted(who))
    }

    /// The other machine that a request is for, if it is for one. What names it is taken out of the request.
    ///
    /// **A spawn that was started from here has one name here.** What the machine that runs it calls it, `desk/p7`, means
    /// the thread here from this point on. That machine is asked only for what it alone knows or can do.
    pub fn addressee(&self, hello: &mut ClientHello) -> io::Result<Option<Addressee>> {
        if let Some(machine) = self.named_machine(hello)? {
            let id = &machine.machine_id;
            if let ClientRequest::Spawn(request) = &mut hello.request
                && request.resume.is_none()
            {
                request.machine = Some(id.clone());
                return Ok(None);
            }
            let own = match hello.request.target_mut() {
                Some(target) => self.index.resolve_handle(&format!("{id}/{target}"))?,
                None => None,
            };
            let (Some(own), Some(target)) = (own, hello.request.target_mut()) else {
                let spawn = None;
                return Ok(Some(Addressee { machine, spawn }));
            };
            *target = own;
        } else if let ClientRequest::Spawn(request) = &mut hello.request {
            request.machine = None;
            // `--machine` with the name of this one.
            if let Some(directory) = request.cwd_there.take() {
                request.cwd = directory.into();
            }
        }
        if !goes_to_runner(&hello.request) {
            return Ok(None);
        }
        let handle = hello.request.target_mut().cloned().unwrap_or_default();
        let Some((id, there)) = self.runs_there(&handle) else {
            return Ok(None);
        };
        let name = self.machine_name(&id);
        let trusted = self.hub_files().trusted()?;
        let machine = trusted.into_iter().find(|it| it.machine_id == id);
        let machine = machine.ok_or_else(|| not_trusted(&name))?;
        if there.is_none() {
            return Err(invalid(format!("{handle} hasn't started on {name} yet")));
        }
        let spawn = Some(self.thread(&handle)?);
        Ok(Some(Addressee { machine, spawn }))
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

    /// Have another machine answer, for as long as both it and the client are there. When it is cut off, the client
    /// is too: only the client knows whether it may ask again.
    pub async fn forward(
        self: &Rc<Self>,
        mut connection: Connection<ServerStream>,
        hello: ClientHello,
        to: &Addressee,
    ) -> io::Result<()> {
        let Addressee { machine, spawn } = to;
        let operation = lookup(hello.request.wire_op()).expect("every request has a row");
        // Whoever leaves before anything is sent has asked for nothing.
        let sent = tokio::select! {
            sent = self.pass_on(hello, to) => sent,
            _ = connection.receive::<IgnoredAny>() => return Ok(()),
        };
        let mut asking = match sent {
            Ok(asking) => asking,
            Err(error) => return connection.send(&refusal(&error)).await,
        };
        loop {
            let answer = tokio::select! {
                answer = asking.receive::<ClientResponse>() => answer,
                // Dropped, the connection tells the other side that nobody waits.
                _ = connection.receive::<IgnoredAny>() => return Ok(()),
            };
            let response = match answer {
                Ok(Some(mut response)) => {
                    if let Some(spawn) = spawn {
                        self.say_of(spawn, &mut response)?;
                    }
                    let from = spawn.is_none().then_some(machine);
                    self.name_threads(&mut response, from);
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
                        Some("unreadable_answer".to_owned()),
                    ))
                }
                // The client doesn't know that it was sent on, and would ask again.
                Ok(None) | Err(_) if spawn.is_some() && !operation.idempotent => {
                    let name = &machine.name;
                    let message = format!(
                        "the connection with {name} was lost before it answered, so it isn't known whether this was \
                         done. It isn't sent again"
                    );
                    refusal(&crate::wire::refusal(
                        message,
                        Some("outcome_unknown".to_owned()),
                    ))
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
    ) -> io::Result<Connection<Peer>> {
        let name = &machine.name;
        let operation = lookup(hello.request.wire_op()).expect("every request has a row");
        if operation.remote_scope == RemoteScope::None {
            let what = operation.cli_command.unwrap_or(operation.name);
            return Err(refused_as(
                "not_remote",
                format!("`{what}` can't be asked of another machine yet. Run it on {name}"),
            ));
        }
        let mut asked = self.asked(&mut hello, Via::Local).await?;
        if let Some(handle) = asked.target.as_mut().filter(|_| spawn.is_none()) {
            *handle = format!("{name}/{handle}");
        }
        let permit = |asked: &Asked| match spawn {
            Some(spawn) => self.permit_there(asked, spawn),
            None => self.permit(asked).map(|()| asked.caller.who.clone()),
        };
        permit(&asked).inspect_err(|error| self.note_refusal(&asked, error))?;
        if let Some(spawn) = spawn
            && let Some(target) = hello.request.target_mut()
            && let Some(remote) = spawn.borrow().state.process.remote()
            && let Some(there) = &remote.handle
        {
            target.clone_from(there);
        }
        self.make_portable(&mut hello.request, name)?;
        let peer = self.reach(&machine.machine_id).await?;
        self.identify_again(&mut asked)?;
        let who = permit(&asked)?;
        let opening = Opening::client(Origin::elsewhere(who), hello.key, hello.request);
        let mut asking = Connection::new(peer);
        match asking.send(&opening).await {
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Err(error),
            // What it got of that, reading its answer shows.
            _ => Ok(asking),
        }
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
            check_control(caller, process)?;
        }
        Ok(match process.remote() {
            Some(remote) if is_own && !caller.is_owner() => remote.asked.who.clone(),
            _ => caller.who.clone(),
        })
    }

    /// An answer about a spawn there, as one about its thread here.
    fn say_of(&self, spawn: &Shared, response: &mut ClientResponse) -> io::Result<()> {
        match response {
            ClientResponse::Thread(state) => {
                spawn.borrow_mut().said = Some((now_ms(), state.clone()));
                *state = self.describe(spawn, None)?;
            }
            ClientResponse::Accepted(accepted) => {
                let spawn = spawn.borrow();
                accepted.handle.clone_from(&spawn.handle);
                let open = spawn.state.assignments.last();
                accepted.assignment = open.map_or(String::new(), |it| it.id.clone());
            }
            ClientResponse::Error { message, .. } => {
                let machine = spawn
                    .borrow()
                    .state
                    .process
                    .remote()
                    .map(|it| it.asked.machine.clone());
                let name = self.machine_name(&machine.unwrap_or_default());
                *message = format!("{name} answers: {}", with_names(message, &name));
            }
            _ => {}
        }
        Ok(())
    }

    /// Without what means something here alone: a directory, and an environment, which is also secret.
    fn make_portable(&self, request: &mut ClientRequest, machine: &str) -> io::Result<()> {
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
                let here = self.project_at(&directory)?;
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
    /// One that it runs for this machine now has its own thread here, and is called by that.
    pub fn name_threads(&self, response: &mut ClientResponse, from: Option<&TrustedPeer>) {
        let (mut own, mut trusted, mut started) = (None, None, None);
        for name in response.names_mut() {
            let of_other = name.split_once('/').filter(|(id, _)| is_machine_id(id));
            let Some((id, handle)) = of_other else {
                if let Some(from) = from {
                    let id = &from.machine_id;
                    let started = started.get_or_insert_with(|| self.started_there(id));
                    *name = match started.get(name.as_str()) {
                        Some(own) => own.clone(),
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
            ClientResponse::Error { message, .. } => {
                *message = format!("{name} answers: {}", with_names(message, name));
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
                        Ok(connected) => return Ok(connected),
                        Err(failed) => failed,
                    }
                }
            };
            let left = until.saturating_duration_since(Instant::now());
            if !self.may_come(&peer.machine_id, &failed, left) {
                return Err(self.unreachable(&peer.name, &failed));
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
                Some(Known::Machine(it)) => it.online,
                _ => false,
            },
        }
    }

    fn unreachable(&self, name: &str, why: &Failed) -> io::Error {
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
        let message = format!("there is no connection with {name}: {why}");
        failed(&problem(code, message, "Nothing was sent to it."))
    }
}

pub fn not_trusted(who: &str) -> io::Error {
    invalid(format!(
        "no machine {who} is trusted here. `meridian-next hub list` shows those that are"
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
