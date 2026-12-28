//! A spawn that runs here for another machine: its start, its cancel, and its report, which this machine sends until
//! that one has it. The other side is `run_there.rs`.
//!
//! **A start leaves no trace before the line that accepts it.** Until then it can be asked for again, and what was told
//! to that machine as final, a refusal or a cancel, is remembered for as long as this daemon lives: a start that was
//! sent before it can't outlive the daemon that it was sent to.

use super::courier::{Turns, until};
use super::place::directory_at;
use super::remote::{Via, authority};
use super::requests::{Asked, invalid};
use super::state::{Fact, ReportTo};
use super::{Daemon, Shared};
use crate::config::schema::RemoteAccess;
use crate::limits::{Authority, Caller, Limits, Sandbox, Who, refused};
use crate::platform::LoginShell;
use crate::transport::error;
use crate::wire::{
    ClientRequest, ClientResponse, NEVER_STARTED, RemoteScope, RemoteStart, Status, refused_as,
};
use std::cell::Cell;
use std::io;
use std::rc::Rc;
use std::time::Duration;
use tokio::task::{spawn_blocking, spawn_local};

/// How long this user's start-up files may take.
const SHELL_LIMIT: Duration = Duration::from_secs(10);

/// An answer that settles nothing: that machine asks again, as it does when it isn't trusted.
fn not_yet(why: &io::Error) -> io::Error {
    refused_as("not_trusted", format!("this can't be looked up now: {why}"))
}

fn is_final(answer: &ClientResponse) -> bool {
    !matches!(answer, ClientResponse::Error { code, .. } if code.as_deref() == Some("not_trusted"))
}

impl Daemon {
    /// Start it, or say what became of it when it was asked for before.
    pub async fn start_for(
        self: &Rc<Self>,
        asked: &mut Asked,
        start: RemoteStart,
    ) -> io::Result<ClientResponse> {
        let id = asked.start_id()?;
        if let Some(answer) = self.known_start(asked, &id)? {
            return Ok(answer);
        }
        let answer = match self.try_start_for(asked, start, &id).await {
            Ok(answer) => return Ok(answer),
            Err(why) => super::refusal(&why),
        };
        // While this one waited, another connection may have settled it.
        if let Some(answer) = self.known_start(asked, &id)? {
            return Ok(answer);
        }
        if is_final(&answer) {
            self.settled_starts.borrow_mut().insert(id, answer.clone());
        }
        Ok(answer)
    }

    /// That it runs or ran, or that it was refused or cancelled before it could.
    fn known_start(
        &self,
        asked: &Asked,
        id: &(String, String),
    ) -> io::Result<Option<ClientResponse>> {
        let answer = self.repeated(asked).map_err(|why| not_yet(&why))?;
        Ok(answer.or_else(|| self.settled_starts.borrow().get(id).cloned()))
    }

    async fn try_start_for(
        self: &Rc<Self>,
        asked: &mut Asked,
        start: RemoteStart,
        id: &(String, String),
    ) -> io::Result<ClientResponse> {
        // Before anything runs for it.
        self.starter(asked, &start)?;
        self.takes_new_work()?;
        let shell = LoginShell::of_user()?;
        let env = spawn_blocking(move || shell.environment(SHELL_LIMIT)).await??;
        self.identify_again(asked)?;
        let caller = self.starter(asked, &start)?;
        let mut request = start.spawn.clone();
        request.env = env;
        request.cwd = match &start.project {
            Some(project) => {
                let place = request.cwd.to_str().unwrap_or_default();
                directory_at(&self.root_of(project)?, place)?
            }
            None if !caller.is_owner() => {
                return Err(refused(
                    "only a person names a directory on another machine",
                ));
            }
            None if !request.cwd.is_absolute() => {
                return Err(invalid(format!(
                    "{} isn't an absolute path on this machine",
                    request.cwd.display()
                )));
            }
            None => request.cwd,
        };
        let prepared = self.prepare(&caller, &mut request).await?;
        // From here to the line in the journal nothing is awaited.
        self.identify_again(asked)?;
        if let Some(answer) = self.known_start(asked, id)? {
            return Ok(answer);
        }
        asked.caller = self.starter(asked, &start)?;
        let report_to = ReportTo {
            machine: id.0.clone(),
            key: id.1.clone(),
            handle: start.handle,
        };
        let answer = self.begin(asked, request, prepared, Some(report_to))?;
        if let ClientResponse::Accepted(accepted) = &answer {
            let thread = self.thread(&accepted.handle)?;
            spawn_local(
                self.clone()
                    .deliver_report(thread, accepted.assignment.clone()),
            );
        }
        Ok(answer)
    }

    /// What this machine's owner lets others start, as it is now, and in which sandbox at most.
    fn policy_for_starts(&self) -> io::Result<(RemoteAccess, Option<Sandbox>)> {
        let hub = self.remote_policy()?;
        // What a harness does by default counts as the widest, too.
        let ceiling = hub.remote_sandbox_ceiling;
        Ok((
            hub.remote_access,
            ceiling.filter(|it| *it < Sandbox::DangerFullAccess),
        ))
    }

    /// Who starts it, held to what they may give it: an agent to its limits there as this machine can hold it to them,
    /// and to what this one's owner allows.
    fn starter(&self, asked: &Asked, start: &RemoteStart) -> io::Result<Caller> {
        let Via::Machine { kind, .. } = &asked.via else {
            return Err(refused("only another machine asks for this"));
        };
        let (access, ceiling) = self.policy_for_starts()?;
        let who = &asked.caller.who;
        let allowed = authority(RemoteScope::Spawn, *kind, who, access, ceiling)?;
        let authority = match (allowed, &start.limits) {
            (Authority::Owner { ceiling }, None) => Authority::Owner { ceiling },
            (Authority::AgentElsewhere, Some(limits)) => {
                if start.spawn.program.is_some() {
                    return Err(refused("only a person names a program on another machine"));
                }
                let project = start.project.as_ref();
                let project = project
                    .ok_or_else(|| refused("an agent starts spawns only in its own project"))?;
                Authority::Agent(Limits {
                    may_spawn: limits.may_spawn,
                    // They are the spawn's own, and a caller has one level more.
                    remaining_depth: limits.remaining_depth.saturating_add(1),
                    workspace: directory_at(&self.root_of(project)?, &limits.workspace)?,
                    sandbox: ceiling.map_or(limits.sandbox, |it| it.min(limits.sandbox)),
                })
            }
            _ => {
                return Err(refused(
                    "the start doesn't say what whoever asks may give it",
                ));
            }
        };
        Ok(Caller {
            authority,
            ..asked.caller.clone()
        })
    }

    /// Whether what was accepted for a machine may still begin: everything that could have changed since.
    pub fn may_run_for(&self, machine_id: &str, limits: &Limits) -> io::Result<()> {
        if self.trusts(machine_id).is_none() {
            return Err(refused_as(
                "not_trusted",
                "this machine doesn't trust the one that asked for it any more",
            ));
        }
        let (access, ceiling) = self.policy_for_starts()?;
        if access != RemoteAccess::Full {
            return Err(refused_as(
                "remote_policy_denied",
                "this machine lets no other one start anything any more",
            ));
        }
        if ceiling.is_some_and(|it| it < limits.sandbox) {
            return Err(refused_as(
                "remote_policy_denied",
                "this machine holds what others start to a narrower sandbox by now (`hub.remote_sandbox_ceiling`)",
            ));
        }
        self.takes_new_work()
    }

    /// End what that start began, and nothing that was asked of its thread since. One that hasn't come never begins.
    pub fn cancel_for(&self, asked: &Asked, start: String) -> io::Result<ClientResponse> {
        let machine = asked.caller.machine.as_ref();
        let machine = machine.ok_or_else(|| refused("only another machine asks for this"))?;
        let begun = self.index.request(&asked.caller.key(), &start);
        let Some((_, answer)) = begun.map_err(|why| not_yet(&why))? else {
            let id = (machine.machine_id.clone(), start);
            let never = ClientResponse::Error {
                message: "it hadn't started here, and won't".to_owned(),
                code: Some(NEVER_STARTED.to_owned()),
            };
            self.settled_starts.borrow_mut().insert(id, never.clone());
            return Ok(never);
        };
        let ClientResponse::Accepted(accepted) = serde_json::from_str(&answer)? else {
            return Err(error(
                io::ErrorKind::InvalidData,
                "what the start was answered can't be read",
            ));
        };
        let runs = {
            let thread = self.thread(&accepted.handle)?;
            let thread = thread.borrow();
            let process = &thread.state.process;
            let open = thread.state.runs_for(process.proc_num);
            process.ended.is_none() && open.is_some_and(|it| it.key == start)
        };
        if runs {
            self.cancel(&accepted.handle, None)?;
        }
        Ok(ClientResponse::Done)
    }

    /// Until that machine has it. While it is away or not trusted this costs nothing.
    pub async fn deliver_report(self: Rc<Self>, thread: Shared, assignment: String) {
        let changed = thread.borrow().changed.clone();
        let mut turns = Turns::default();
        loop {
            let change = changed.notified();
            let news = self.link.news.notified();
            let (to, is_over) = {
                let thread = thread.borrow();
                let Ok(it) = thread.assignment(&assignment) else {
                    return;
                };
                let status = thread.state.status(it);
                let is_over = matches!(status, Status::Ok | Status::Failed | Status::Cancelled);
                (it.untaken().cloned(), is_over)
            };
            let Some(to) = to else {
                break;
            };
            if !is_over {
                change.await;
                continue;
            }
            let turn = self.next_turn(&mut turns, &to.machine);
            if turn.is_none_or(|it| it > tokio::time::Instant::now()) {
                tokio::select! {
                    () = change => {}
                    () = news => {}
                    () = until(turn) => {}
                }
                continue;
            }
            match self.report_to(&thread, &assignment, to).await {
                Ok(true) => break,
                Ok(false) => {}
                Err(why) => {
                    super::daemon_log!("can't report {}: {why}", thread.borrow().handle);
                }
            }
            turns.failed();
        }
        // A machine that drains may be done now.
        self.link.look();
        drop(thread);
        self.forget_closed();
    }

    /// Whether it is taken, and that is on disk.
    async fn report_to(&self, thread: &Shared, assignment: &str, to: ReportTo) -> io::Result<bool> {
        let state = self.describe(thread, Some(assignment))?;
        let request = ClientRequest::RemoteReport {
            handle: to.handle,
            start: to.key,
            state,
        };
        // Whose start it was, that machine knows.
        let (who, sent) = (Who::Owner, Cell::new(false));
        let answer = self
            .ask_machine(&to.machine, &who, None, request, &sent)
            .await;
        if !matches!(answer, Ok(Some(ClientResponse::Done))) {
            return Ok(false);
        }
        let assignment = assignment.to_owned();
        thread
            .borrow_mut()
            .record(vec![Fact::ReportTaken { assignment }])?;
        Ok(true)
    }
}
