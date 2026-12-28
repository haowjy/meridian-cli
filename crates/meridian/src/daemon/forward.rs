//! Asking another machine for a client here. The request goes on as it is, but for who asks and what only this machine
//! knows, and every answer comes back with the names that work here. The other side of it is `remote.rs`.

use super::hub_problems::{failed, invalid, problem};
use super::link::Phase;
use super::peers::{Known, TrustedPeer};
use super::remote::{Via, finish};
use super::{Daemon, refusal};
use crate::hub::frame::CircuitEnd;
use crate::hub::peer::{self, Failed, Peer};
use crate::limits::{Origin, is_handle};
use crate::machine::is_machine_id;
use crate::platform::ServerStream;
use crate::registry::lookup;
use crate::transport::Connection;
use crate::wire::{
    ClientHello, ClientRequest, ClientResponse, Opening, RemoteScope, refused_as, unix,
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
fn with_names(text: &str, machine: &str) -> String {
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
    pub fn addressee(&self, hello: &mut ClientHello) -> io::Result<Option<TrustedPeer>> {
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
        machine: &TrustedPeer,
    ) -> io::Result<()> {
        // Whoever leaves before anything is sent has asked for nothing.
        let sent = tokio::select! {
            sent = self.pass_on(hello, machine) => sent,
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
                    self.name_threads(&mut response, Some(machine));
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
        machine: &TrustedPeer,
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
        if let Some(handle) = &asked.target {
            asked.target = Some(format!("{name}/{handle}"));
        }
        self.permit(&asked)
            .inspect_err(|error| self.note_refusal(&asked, error))?;
        self.make_portable(&mut hello.request, name)?;
        let peer = self.reach(&machine.machine_id).await?;
        self.identify_again(&mut asked)?;
        self.permit(&asked)?;
        let opening = Opening::client(
            Origin::elsewhere(asked.caller.who),
            hello.key,
            hello.request,
        );
        let mut asking = Connection::new(peer);
        match asking.send(&opening).await {
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => Err(error),
            // What it got of that, reading its answer shows.
            _ => Ok(asking),
        }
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
    pub fn name_threads(&self, response: &mut ClientResponse, from: Option<&TrustedPeer>) {
        let (mut own, mut trusted) = (None, None);
        for name in response.names_mut() {
            let of_other = name.split_once('/').filter(|(id, _)| is_machine_id(id));
            let Some((id, handle)) = of_other else {
                if let Some(from) = from {
                    *name = format!("{}/{name}", from.name);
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

fn not_trusted(who: &str) -> io::Error {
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
