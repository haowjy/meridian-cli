//! A spawn that runs here for another machine: its start, its cancel, and its report, which this machine sends until
//! that one has it. The other side is `run_there.rs`.
//!
//! **A start leaves no trace before the line that accepts it.** Until then it can be asked for again, and what was told
//! to that machine as final, a refusal or a cancel, is remembered for as long as this daemon lives: a start that was
//! sent before it can't outlive the daemon that it was sent to.
//!
//! **An answer to a start that isn't meant to be final has to have a code that says so** (`is_final`): `not_trusted`
//! or `not_now`. Every other refusal ends the spawn on the machine that asked.
//!
//! **The order of a start:** first the checks, then the environment, then Mars, then the checks again, so a lost
//! connection repeats only that. Trust, `Policy` and drain are looked at right before the accepting line, and again right before
//! `cli.authorized` (`may_run_for`), with no `await` between looking and writing.
//!
//! **`remote.cancel`, `remote.known` and `remote.report` need trust and the matching key, and nothing else.** With
//! `hub.remote_access` on `off`, the asking machine's thread would otherwise wait for ever while the other machine
//! works on. A cancel ends only what its start began, never what this machine's owner has had the thread do since.
//!
//! **A spawn for another machine gets the environment of this user's login shell** (`daemon/environment.rs`), never
//! its caller's or the daemon's. The shell has 10 seconds and is ended with all it started; what else it prints is
//! skipped.

use super::clearance::Seen;
use super::courier::{Turns, until};
use super::environment::Environment;
use super::from::Handoff;
use super::place::{directory_at, grants_at};
use super::remote::Via;
use super::requests::{Asked, Prepared, Reader, Source, invalid};
use super::state::{Fact, ReportTo};
use super::{Daemon, Shared};
use crate::hub::keys::Kind;
use crate::limits::{
    Authority, Caller, Limits, Who, child_environment, is_variable, refused, with_configured,
};
use crate::places::{Place, Places};
use crate::platform::LoginShell;
use crate::transport::error;
use crate::wire::{
    Accepted, ClientRequest, ClientResponse, NEVER_STARTED, NOT_NOW, RemoteScope, RemoteStart,
    refused_as,
};
use meridian_engine::adapter::{LaunchRequest, SessionMode, plan_launch};
use meridian_engine::{plain_path, resolve_executable};
use std::cell::Cell;
use std::ffi::OsStr;
use std::io;
use std::rc::Rc;
use tokio::task::spawn_local;

/// An answer that settles nothing: that machine asks again.
fn not_yet(why: &io::Error) -> io::Error {
    refused_as(NOT_NOW, format!("this can't be looked up now: {why}"))
}

/// That machine asks again for one that isn't.
pub fn is_final(answer: &ClientResponse) -> bool {
    let ClientResponse::Error { code, .. } = answer else {
        return true;
    };
    !matches!(code.as_deref(), Some("not_trusted" | NOT_NOW))
}

/// Of the machine that asks.
fn kind_of(asked: &Asked) -> io::Result<Kind> {
    match asked.via {
        Via::Machine { kind, .. } => Ok(kind),
        Via::Local => Err(refused("only another machine asks for this")),
    }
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
        let guest = self.guests.get(&id.0);
        guest.has_room()?;
        let answer = match self.try_start_for(asked, start, &id).await {
            Ok(answer) => return Ok(answer),
            Err(why) => super::refusal(&why),
        };
        // While this one waited, another connection may have settled it.
        if let Some(answer) = self.known_start(asked, &id)? {
            return Ok(answer);
        }
        Ok(match is_final(&answer) {
            true => guest.settle(id.1, answer),
            false => answer,
        })
    }

    /// That it runs or ran, or that it was refused or cancelled before it could.
    fn known_start(
        self: &Rc<Self>,
        asked: &Asked,
        id: &(String, String),
    ) -> io::Result<Option<ClientResponse>> {
        let answer = self.repeated(asked).map_err(|why| not_yet(&why))?;
        if let Some(ClientResponse::Accepted(accepted)) = &answer {
            self.owe_again(accepted).map_err(|why| not_yet(&why))?;
        }
        Ok(answer.or_else(|| self.guests.get(&id.0).settled(&id.1)))
    }

    async fn try_start_for(
        self: &Rc<Self>,
        asked: &mut Asked,
        start: RemoteStart,
        id: &(String, String),
    ) -> io::Result<ClientResponse> {
        // Before anything runs for it.
        let caller = self.starter(asked, &start)?;
        self.takes_new_work()?;
        let mut new = start.spawn.clone();
        let named = new.task_dir.take().unwrap_or_default();
        let (project, task_dir) = match &start.project {
            // It begins in the one that was asked for, whatever its directory seems to be in.
            Some(project) => {
                let (project, root) = self.project_called(project)?;
                let place = named.to_str().unwrap_or_default();
                (project, directory_at(&root, place)?)
            }
            None if !caller.is_owner() => {
                return Err(refused(
                    "only a person names a directory on another machine",
                ));
            }
            None if !named.is_absolute() => {
                return Err(invalid(format!(
                    "{} isn't an absolute path on this machine",
                    plain_path(&named).display()
                )));
            }
            // Nothing else says which project is meant.
            None => (self.project_at(&named)?, named),
        };
        let elsewhere = start.asked_in.as_ref();
        let elsewhere = elsewhere.filter(|it| !project.shared || **it != project.id);
        let elsewhere = elsewhere.map(|asked_in| {
            let place = plain_path(&task_dir);
            let place = place.display();
            let found = match (&project.root, project.shared) {
                (Some(_), true) => format!("in the project `{}`", project.id),
                (Some(_), false) => {
                    format!("in a project without a `project.id` ({})", project.id)
                }
                (None, _) => "in no project".to_owned(),
            };
            format!(
                "{place} is {found} there, and this was asked for in the project `{asked_in}`. That machine doesn't \
                 know by this where `{asked_in}` is: name its directory there with --task-dir once"
            )
        });
        let about_path = LoginShell::of_user()?.about_path();
        let prepare = async {
            let place = Place::Named(task_dir);
            let env = Environment::Login;
            let mut prepared = self
                .prepare(
                    &caller,
                    (project, place),
                    &start.task,
                    new,
                    Handoff::default(),
                    env,
                )
                .await?;
            self.must_have_program(&prepared, &about_path)?;
            prepared.warnings.extend(elsewhere);
            let look = async |asked: &mut Asked| {
                if let Some(answer) = self.known_start(asked, id)? {
                    return Ok(Seen::Answer(answer));
                }
                asked.caller = self.starter(asked, &start)?;
                Ok(Seen::Launch(
                    self.launching(&asked.caller, &prepared, &start.task)?,
                    (),
                ))
            };
            let cleared = self.clear(asked, look).await?;
            Ok::<_, io::Error>((prepared, cleared))
        };
        let guest = self.guests.get(&id.0);
        let (prepared, cleared) = self.guests.in_turn(&guest, prepare).await?;
        let cleared = match cleared {
            Seen::Answer(answer) => return Ok(answer),
            Seen::Launch(cleared, ()) => cleared,
        };
        let report_to = ReportTo {
            machine: id.0.clone(),
            kind: kind_of(asked)?,
            key: id.1.clone(),
            handle: start.handle,
        };
        let answer = self.begin(asked, &start.task, prepared, cleared, Some(report_to))?;
        if let ClientResponse::Accepted(accepted) = &answer {
            let thread = self.thread(&accepted.handle)?;
            spawn_local(
                self.clone()
                    .deliver_report(thread, accepted.assignment.clone()),
            );
        }
        Ok(answer)
    }

    /// Whoever asks can't look at this machine, so what is missing is said before it is taken.
    fn must_have_program(&self, prepared: &Prepared, about_path: &str) -> io::Result<()> {
        let Source::New(new, profile) = &prepared.source else {
            return Ok(());
        };
        let Some(harness) = profile.as_ref().map(|it| it.harness).or(new.harness) else {
            return Ok(());
        };
        let root = prepared.project.root.as_deref();
        let Places { cwd, .. } = Places::new(root, prepared.place.look()?)?;
        let launch = LaunchRequest {
            cli_path: new.program.clone(),
            ..LaunchRequest::new(harness, SessionMode::Fresh, cwd)
        };
        // What else is wrong with it its shim says.
        let Ok(plan) = plan_launch(&launch) else {
            return Ok(());
        };
        let env = with_configured(
            prepared.env.clone(),
            &prepared.project.config.effective_config.env,
        );
        let env = child_environment(
            env,
            &self.home.root,
            &self.home.launchers(),
            root,
            String::new(),
        )?;
        let path = env.iter().find(|(name, _)| is_variable(name, "PATH"));
        let path = path.map(|(_, it)| OsStr::new(it));
        let is_relative = plan.program.components().count() > 1 && !plan.program.is_absolute();
        if is_relative || resolve_executable(&plan.program, path).is_ok() {
            return Ok(());
        }
        let program = plan.program.display();
        Err(refused_as(
            "program_not_found",
            match plan.program.components().count() {
                1 => format!(
                    "{program} isn't on the PATH here. A spawn for another machine gets that of {about_path}. A \
                     person can also name the program's path with --program"
                ),
                _ => format!("{program} isn't a program on this machine"),
            },
        ))
    }

    /// Who starts it, held to what they may give it: an agent to its limits there as this machine can hold it to them,
    /// and to what this one's owner allows.
    fn starter(&self, asked: &Asked, start: &RemoteStart) -> io::Result<Caller> {
        let kind = kind_of(asked)?;
        let policy = self.remote_policy()?;
        let allowed = policy.authority(RemoteScope::Spawn, kind, &asked.caller.who)?;
        let authority = match (allowed, &start.limits) {
            (Authority::Owner { ceiling }, None) => Authority::Owner { ceiling },
            (Authority::Stranger { ceiling }, Some(limits)) => {
                if start.spawn.program.is_some() {
                    return Err(refused("only a person names a program on another machine"));
                }
                let project = start.project.as_ref();
                let project = project
                    .ok_or_else(|| refused("an agent starts spawns only in its own project"))?;
                Authority::Agent(
                    Limits::new(
                        limits.may_spawn,
                        // They are the spawn's own, and a caller has one level more.
                        limits.remaining_depth.saturating_add(1),
                        limits.sandbox,
                        grants_at(&self.project_called(project)?.1, &limits.grants)?,
                        limits.network.clone(),
                    )
                    .capped(ceiling.unwrap_or(limits.sandbox)),
                )
            }
            _ => {
                return Err(refused(
                    "the start doesn't say what whoever asks may give it",
                ));
            }
        };
        let caller = Caller {
            authority,
            ..asked.caller.clone()
        };
        let (program, args) = start.spawn.how();
        caller.may_say_how(program, args)?;
        Ok(caller)
    }

    /// Whether what was accepted for a machine may still begin: everything that could have changed since.
    pub fn may_run_for(&self, started_for: &ReportTo, limits: &Limits) -> io::Result<()> {
        if self.trusts(&started_for.machine).is_none() {
            return Err(refused_as(
                "not_trusted",
                "this machine doesn't trust the one that asked for it any more",
            ));
        }
        self.remote_policy()?.may_begin(started_for.kind, limits)?;
        self.takes_new_work()
    }

    /// What this start began. When that is nothing, the error has the code [`NEVER_STARTED`], and it never begins.
    pub fn begun(&self, caller: &Caller, start: &str) -> io::Result<Accepted> {
        let machine = caller.machine.as_ref();
        let machine = machine.ok_or_else(|| refused("only another machine asks for this"))?;
        let begun = self.index.request(&machine.machine_id, start);
        let Some((_, answer)) = begun.map_err(|why| not_yet(&why))? else {
            let guest = self.guests.get(&machine.machine_id);
            guest.has_room()?;
            let never = refused_as(
                NEVER_STARTED,
                "no such start is known here, and it won't begin any more",
            );
            guest.settle(start.to_owned(), super::refusal(&never));
            return Err(never);
        };
        match serde_json::from_str(&answer)? {
            ClientResponse::Accepted(accepted) => Ok(accepted),
            _ => Err(error(
                io::ErrorKind::InvalidData,
                "what the start was answered can't be read",
            )),
        }
    }

    /// Whoever asks after a start doesn't have its report. If it had it once, it was set back to an older copy since.
    fn owe_again(self: &Rc<Self>, accepted: &Accepted) -> io::Result<()> {
        let thread = self.thread(&accepted.handle)?;
        let assignment = accepted.assignment.clone();
        if thread.borrow().assignment(&assignment)?.is_taken {
            let fact = Fact::ReportOwed {
                assignment: assignment.clone(),
            };
            thread.borrow_mut().record(vec![fact])?;
            spawn_local(self.clone().deliver_report(thread, assignment));
        }
        Ok(())
    }

    fn stands_for(&self, accepted: &Accepted) -> io::Result<ClientResponse> {
        let thread = self.thread(&accepted.handle)?;
        let state = self.describe(&thread, Some(&accepted.assignment), Reader::Asker)?;
        Ok(ClientResponse::Thread(state))
    }

    /// Whether this start is known here, and how it stands. Its report then comes by itself.
    pub fn known_for(self: &Rc<Self>, asked: &Asked, start: &str) -> io::Result<ClientResponse> {
        let accepted = self.begun(&asked.caller, start)?;
        self.owe_again(&accepted)?;
        self.stands_for(&accepted)
    }

    /// End what that start began, and nothing that was asked of its thread since. One that hasn't come never begins.
    pub fn cancel_for(self: &Rc<Self>, asked: &Asked, start: &str) -> io::Result<ClientResponse> {
        let accepted = self.begun(&asked.caller, start)?;
        let runs = {
            let thread = self.thread(&accepted.handle)?;
            let thread = thread.borrow();
            let process = &thread.state.process;
            let open = thread.state.runs_for(process.proc_num);
            process.ended.is_none() && open.is_some_and(|it| it.key == start)
        };
        match runs {
            true => drop(self.cancel(&accepted.handle, None)?),
            false => self.owe_again(&accepted)?,
        }
        self.stands_for(&accepted)
    }

    /// Until that machine has it. While it is away or not trusted this costs nothing.
    ///
    /// Before the report it gets news on the same way, whenever the spawn begins to wait for somebody or goes on. Nobody
    /// owes these: they aren't journaled, only the latest is sent, and a machine that was away asks how it stands.
    pub async fn deliver_report(self: Rc<Self>, thread: Shared, assignment: String) {
        let changed = thread.borrow().changed.clone();
        let mut turns = Turns::default();
        let mut told = None;
        loop {
            let change = changed.notified();
            let news = self.link.news.notified();
            let (to, is_over, now) = {
                let thread = thread.borrow();
                let Ok(it) = thread.assignment(&assignment) else {
                    return;
                };
                let status = thread.state.status(it);
                let asks = thread.permissions().iter();
                let asks: Vec<_> = asks.map(|it| it.id.clone()).collect();
                (it.untaken().cloned(), status.is_over(), (status, asks))
            };
            let Some(to) = to else {
                break;
            };
            if !is_over && told.as_ref() == Some(&now) {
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
            match self.report_to(&thread, &assignment, to, is_over).await {
                Ok(true) if is_over => break,
                Ok(true) => {
                    told = Some(now);
                    turns.answered();
                    continue;
                }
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

    /// Whether it is taken, and if it is the report, that is on disk.
    async fn report_to(
        &self,
        thread: &Shared,
        assignment: &str,
        to: ReportTo,
        is_over: bool,
    ) -> io::Result<bool> {
        let state = self.describe(thread, Some(assignment), Reader::Asker)?;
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
        if !is_over {
            return Ok(true);
        }
        let assignment = assignment.to_owned();
        thread
            .borrow_mut()
            .record(vec![Fact::ReportTaken { assignment }])?;
        Ok(true)
    }
}
