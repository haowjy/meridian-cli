//! A spawn that another machine runs, seen from the one that asked for it. It is a thread here as every spawn is, with
//! one process that this daemon follows by asking that machine, where a shim would be. The other side is `run_for.rs`,
//! and `specs/remote_spawn.qnt` is the model of both.
//!
//! **"It never ran" needs an answer, or that nothing was ever sent.** A daemon that has only just started can't know
//! the second, so it asks. No connection, a lost one and `not_trusted` say nothing, and it asks again.
//!
//! **What the other machine says of a spawn while it runs is shown and never journaled** (`Thread::said`). It says so
//! by itself when the spawn begins to wait for somebody or goes on, and in its answers to a look and to what is due.
//! All of that, and whatever is asked about it, names it by the random key of its start, never by what it is called
//! there: a machine that was set back to an older copy gives a name again, and its owner may go on with the thread.
//! Which of two states is the later, that machine says (`ThreadState::sequence`).
//! The thread here is over only once its report is on disk here, whatever that machine has said.

use super::converse::first_message;
use super::courier::{Turns, until};
use super::forward::{answered, not_trusted, with_names};
use super::from::NOTHING_TO_RUN;
use super::place::{place_of, places_of};
use super::requests::{Asked, invalid};
use super::run_for::is_final;
use super::state::{Created, Fact, Outcome, ProcessEnd, ProcessState, There};
use super::thread::Thread;
use super::{Daemon, Shared};
use crate::limits::{Audience, Limits, is_handle, refused};
use crate::machine::{self, is_machine_id};
use crate::transport::random_id;
use crate::wire::{
    Accepted, ClientRequest, ClientResponse, NEVER_STARTED, NewSpawn, PortableLimits, RemoteStart,
    RunsOn, Task, ThreadState, refusal, why_and_how,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use tokio::task::spawn_local;
use tokio::time::{Instant, timeout, timeout_at};

/// The thread here of a spawn that another machine runs.
pub struct StartedThere {
    pub handle: String,
    /// The key of its start.
    pub start: String,
}

/// How long whoever starts one waits for that machine's first answer.
const FIRST_ANSWER: Duration = Duration::from_secs(10);
/// How long whoever looks at one waits for what that machine says of it now.
const LOOK_LIMIT: Duration = Duration::from_secs(3);
/// Of a start, as JSON. The rest of a line is for who asks.
const LONGEST_START: usize = 7 << 19;

/// What that machine is to be told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Due {
    Start,
    /// To say what became of the start that it has accepted. Either machine may have been set back to an older copy
    /// since, and then neither would ever tell the other.
    Known,
    Cancel,
}

/// `heard` is what that machine has answered since it was last found to be there again.
fn due(process: &ProcessState, heard: Option<Due>) -> Option<Due> {
    let remote = process.remote()?;
    if remote.owes_cancel {
        return Some(Due::Cancel);
    }
    let due = match &remote.handle {
        _ if process.ended.is_some() => return None,
        _ if process.cancelling => Due::Cancel,
        None => Due::Start,
        Some(_) => Due::Known,
    };
    Some(due).filter(|it| Some(*it) != heard)
}

/// It never got as far as running there.
fn end_unstarted(thread: &mut Thread, why: String, code: Option<String>) -> io::Result<()> {
    let end = ProcessEnd {
        error: Some(why.clone()),
        code,
        ..ProcessEnd::default()
    };
    thread.end_remote(Vec::new(), end, Outcome::Failed, Some(why), None)
}

/// That machine doesn't run it and never will, so its cancel is done.
fn end_cancelled(thread: &mut Thread) -> io::Result<()> {
    if thread.state.process.ended.is_some() {
        return thread.record(vec![Fact::CancelTakenThere]);
    }
    let end = ProcessEnd {
        cancelled: true,
        ..ProcessEnd::default()
    };
    let why = Some("cancelled".to_owned());
    thread.end_remote(Vec::new(), end, Outcome::Cancelled, why, None)
}

/// The code of a spawn that the machine which had it doesn't know any more.
const FORGOTTEN: &str = "forgotten_there";

/// What it is called there. A machine that has forgotten it may have given that name to something else.
pub(super) fn name_there(process: &ProcessState) -> Option<&String> {
    let end = process.ended.as_ref();
    let is_forgotten = end.is_some_and(|it| it.code.as_deref() == Some(FORGOTTEN));
    let remote = process.remote().filter(|_| !is_forgotten)?;
    remote.handle.as_ref()
}

/// What came of asking.
enum Told {
    Heard,
    Unheard,
    /// Something else is due by now.
    Dropped,
}

/// What an agent may give a spawn of its, for a machine where the project's root is somewhere else.
fn portable_limits(limits: &Limits, root: &Path) -> io::Result<PortableLimits> {
    Ok(PortableLimits {
        may_spawn: limits.may_spawn,
        remaining_depth: limits.remaining_depth,
        sandbox: limits.sandbox(),
        grants: places_of(limits.grants(), root)?,
        network: limits.network.clone(),
    })
}

impl Daemon {
    /// What this one or a trusted machine is called here, or its ID once it isn't trusted.
    pub fn machine_name(&self, machine_id: &str) -> String {
        if machine_id == self.own_id() {
            return machine::name(&self.home);
        }
        let trusted = self.hub_files().trusted().unwrap_or_default();
        let peer = trusted.into_iter().find(|it| it.machine_id == machine_id);
        peer.map_or(machine_id.to_owned(), |it| it.name)
    }

    /// Have the spawn on disk here, before that machine hears of it.
    pub fn begin_there(
        self: &Rc<Self>,
        asked: &Asked,
        machine: &str,
        mut task: Task,
        mut new: NewSpawn,
        env: &[(String, String)],
    ) -> io::Result<Accepted> {
        self.takes_new_work()?;
        if self.trusts(machine).is_none() {
            return Err(not_trusted(machine));
        }
        let caller = &asked.caller;
        let is_owner = caller.is_owner();
        if !is_owner && (new.program.is_some() || new.task_dir_there.is_some()) {
            return Err(refused(
                "only a person names a program or a directory on another machine",
            ));
        }
        if new.agent.is_none() && new.skills.is_empty() && new.harness.is_none() {
            return Err(invalid(NOTHING_TO_RUN));
        }
        if let Some(text) = &task.description {
            super::launch::check_description(text)?;
        }
        task.work = self.work_of(asked, task.work.take())?;
        let (project, place) = self.placed(asked, new.caller_dir.take(), new.task_dir.take())?;
        let project = project.with_variables(caller, env)?;
        let max_depth = project.config.effective_config.spawn.max_depth;
        let (task_dir, limits) = caller.child_limits(&place, max_depth)?;
        let asked_in = new.task_dir_there.is_some() && project.shared;
        let asked_in = asked_in.then(|| project.id.clone());
        let (project_id, root) = match (&new.task_dir_there, &project.root) {
            (Some(_), _) => (None, None),
            (None, Some(root)) if project.shared => (Some(project.id.clone()), Some(root)),
            (None, _) => {
                let name = self.machine_name(machine);
                return Err(invalid(format!(
                    "{name} can't tell which project this is. Give it a `project.id` in its meridian.toml, the same on \
                     both machines, or name a directory on {name} with --task-dir and an absolute path"
                )));
            }
        };
        let mut warnings = Vec::new();
        if project_id.is_some() {
            warnings.extend(self.check_project(&project, asked)?);
        }
        let thread = self.next_thread(&project.id, 'p')?;
        let handle = thread.handle.clone();
        let prompt = std::mem::take(&mut task.prompt);
        let there = match (new.task_dir_there.take(), root) {
            (Some(directory), _) => directory,
            (None, Some(root)) => place_of(&task_dir, root)?,
            (None, None) => unreachable!("one of the two says where"),
        };
        new.task_dir = Some(there.into());
        let portable = root.filter(|_| !is_owner);
        let portable = portable
            .map(|root| portable_limits(&limits, root))
            .transpose()?;
        let start = RemoteStart {
            handle: handle.clone(),
            task,
            spawn: new,
            project: project_id,
            limits: portable,
            asked_in,
        };
        if serde_json::to_vec(&start)?.len() + serde_json::to_vec(&prompt)?.len() > LONGEST_START {
            return Err(invalid(
                "the prompt and the instructions are too long together for another machine",
            ));
        }
        let created = Created {
            parent: caller.parent_name(),
            agent: start.spawn.agent.clone(),
            work: start.task.work.clone(),
            description: start.task.description.clone().filter(|it| !it.is_empty()),
            asked_by: Some(self.caller_record(asked)),
            ..project.created(handle.clone(), limits.clone())
        };
        let thread = Rc::new(RefCell::new(thread));
        let (proc_num, attempt_id, message_id) = self.next_attempt(&thread);
        let accepted = Accepted {
            successors: Vec::new(),
            handle: handle.clone(),
            message: message_id.clone(),
            assignment: message_id.clone(),
            joined: false,
            note: false,
            warnings,
        };
        let there = There {
            machine: machine.to_owned(),
            key: random_id()?,
            who: caller.who.clone(),
            limits,
            start,
        };
        let facts = vec![
            Fact::ThreadCreated(Box::new(created)),
            Fact::ProcessAsked {
                proc_num,
                attempt_id,
                there: Box::new(there),
            },
            Fact::Message(first_message(message_id, caller, prompt, None)),
        ];
        let record = asked.record(&ClientResponse::Accepted(accepted.clone()))?;
        thread.borrow_mut().record_request(facts, record)?;
        self.threads.borrow_mut().insert(handle, thread.clone());
        spawn_local(self.clone().supervise_there(thread, true));
        Ok(accepted)
    }

    /// Whoever asked is told what that machine said, or after a while that it hasn't said anything yet.
    pub async fn first_answer(&self, mut accepted: Accepted) -> io::Result<ClientResponse> {
        let handle = &accepted.handle;
        let thread = self.thread(handle)?;
        let changed = thread.borrow().changed.clone();
        let limit = Instant::now() + FIRST_ANSWER;
        loop {
            let change = changed.notified();
            {
                let thread = thread.borrow();
                let process = &thread.state.process;
                let Some(remote) = process.remote() else {
                    return Err(invalid(format!("{handle} runs on this machine")));
                };
                if let Some(end) = &process.ended
                    && let Some(why) = &end.error
                {
                    let why = format!("{handle} never started: {why}");
                    return Err(refusal(why, end.code.clone()));
                }
                if remote.handle.is_some() || process.ended.is_some() {
                    accepted.warnings.extend(remote.warnings.clone());
                    break;
                }
            }
            if timeout_at(limit, change).await.is_err() {
                let machine = thread
                    .borrow()
                    .state
                    .process
                    .remote()
                    .map(|it| it.asked.machine.clone());
                let name = self.machine_name(&machine.unwrap_or_default());
                let warning = format!(
                    "{handle} is asked for on {name}, which hasn't answered yet. It starts once {name} can be reached"
                );
                accepted.warnings.push(warning);
                break;
            }
        }
        Ok(ClientResponse::Accepted(accepted))
    }

    /// Follows it from the line that asked for it, or from this daemon's start, until nothing is owed any more. It has
    /// one connection at a time, so that only the last is listened to, and none once that machine has it. `is_new` when
    /// nothing can have been sent yet.
    pub async fn supervise_there(self: Rc<Self>, thread: Shared, is_new: bool) {
        let Some(machine) = ({
            let thread = thread.borrow();
            thread
                .state
                .process
                .remote()
                .map(|it| it.asked.machine.clone())
        }) else {
            return;
        };
        let sent = Cell::new(!is_new);
        // And how often that machine had been found anew by then.
        let mut heard = None;
        let mut turns = Turns::default();
        // Since when nothing was heard of that machine.
        let mut away = None;
        let changed = thread.borrow().changed.clone();
        loop {
            let change = changed.notified();
            let news = self.link.news.notified();
            let changes = turns.changes();
            let turn = self.next_turn(&mut turns, &machine);
            if turns.changes() != changes {
                thread.borrow_mut().hear_anew();
            }
            let (due, runs) = {
                // One that has refused this machine since is asked until it doesn't.
                let is_met = !self.is_unmet(&machine);
                let heard = heard.filter(|(_, changes)| is_met && *changes == turns.changes());
                let thread = thread.borrow();
                let process = &thread.state.process;
                let due = due(process, heard.map(|(due, _)| due));
                (due, process.ended.is_none())
            };
            if due.is_none() && !runs {
                break;
            }
            if turn.is_none() {
                away.get_or_insert_with(Instant::now);
            } else if due.is_none() {
                away = None;
            }
            // While nothing was sent, no connection is an answer too.
            let turn = match (due, sent.get()) {
                (None, _) => None,
                (Some(_), false) => Some(turns.again()),
                (Some(_), true) => turn,
            };
            let out_of_reach = self.out_of_reach_at(&thread, away.filter(|_| runs));
            let is_out_of_reach = out_of_reach.is_some_and(|it| it <= Instant::now());
            thread.borrow_mut().set_out_of_reach(is_out_of_reach);
            let Some(due) = due.filter(|_| turn.is_some_and(|it| it <= Instant::now())) else {
                tokio::select! {
                    () = change => {}
                    () = news => {}
                    () = until(turn) => {}
                    () = until(out_of_reach), if !is_out_of_reach => {}
                }
                continue;
            };
            let is_first = !sent.get();
            let told = match due {
                Due::Cancel if !sent.get() => {
                    let ended = end_cancelled(&mut thread.borrow_mut());
                    ended.map(|()| Told::Heard)
                }
                _ => self.tell_there(&thread, &machine, due, &sent).await,
            };
            match told {
                Ok(Told::Heard) => {
                    let settled = match due {
                        // Of one that was sent before this doesn't say how it stands: that may have been told already,
                        // to a daemon that is gone.
                        Due::Start if is_first => Due::Known,
                        due => due,
                    };
                    heard = Some((settled, turns.changes()));
                    turns.answered();
                    away = None;
                    self.follow_up();
                }
                Ok(Told::Dropped) => {}
                Ok(Told::Unheard) => {
                    turns.failed();
                    away.get_or_insert_with(Instant::now);
                }
                Err(why) => {
                    super::daemon_log!("can't write {}'s journal: {why}", thread.borrow().handle);
                    turns.failed();
                }
            }
        }
        drop(thread);
        self.forget_closed();
    }

    /// Ask that machine once, and journal what it answers. An error means that this couldn't be written.
    async fn tell_there(
        self: &Rc<Self>,
        thread: &Shared,
        machine: &str,
        due: Due,
        sent: &Cell<bool>,
    ) -> io::Result<Told> {
        let (who, key, request) = {
            let thread = thread.borrow();
            let state = &thread.state;
            let Some(remote) = state.process.remote() else {
                return Ok(Told::Dropped);
            };
            let there = &remote.asked;
            let start = there.key.clone();
            let (key, request) = match due {
                Due::Cancel => (None, ClientRequest::RemoteCancel { start }),
                Due::Known => (None, ClientRequest::RemoteKnown { start }),
                Due::Start => {
                    let mut asked = there.start.clone();
                    let first = state.assignments.last().and_then(|it| it.messages.first());
                    asked.task.prompt = first.map_or(String::new(), |it| it.text.clone());
                    let ask = match asked.spawn.skills.is_empty() {
                        true => ClientRequest::RemoteStart,
                        false => ClientRequest::RemoteStartWithSkills,
                    };
                    (Some(start), ask(Box::new(asked)))
                }
            };
            (there.who.clone(), key, request)
        };
        let changed = thread.borrow().changed.clone();
        let asking = self.ask_machine(machine, &who, key, request, sent);
        tokio::pin!(asking);
        let answer = loop {
            let change = changed.notified();
            if self::due(&thread.borrow().state.process, None) != Some(due) {
                return Ok(Told::Dropped);
            }
            tokio::select! {
                // First, so that no start goes out after its cancel is on disk.
                biased;
                () = change => {}
                answer = &mut asking => break answer,
            }
        };
        let answer = match answer {
            Ok(Some(answer)) => answer,
            // It can't have heard of it, so it may be over here at once.
            Err(why) if !sent.get() => super::refusal(&why),
            _ => return Ok(Told::Unheard),
        };
        let name = self.machine_name(machine);
        let mut thread = thread.borrow_mut();
        match (due, answer) {
            // It may trust this machine again, or for the first time.
            (_, answer) if sent.get() && !is_final(&answer) => return Ok(Told::Unheard),
            (Due::Start, ClientResponse::Accepted(accepted)) if is_handle(&accepted.handle) => {
                let warnings = accepted.warnings.iter().map(|it| with_names(it, &name));
                thread.record(vec![Fact::AcceptedThere {
                    handle: accepted.handle,
                    warnings: warnings.collect(),
                }])?;
            }
            (Due::Start, ClientResponse::Error { message, code, .. }) => {
                let mut why = match sent.get() {
                    true => answered(&name, &message),
                    false => message,
                };
                // It couldn't read what it was sent.
                if sent.get() && code.as_deref() == Some("invalid_data") {
                    why += &format!(
                        ". {name} may have another version of Meridian: update the older one"
                    );
                }
                end_unstarted(&mut thread, why, code)?;
            }
            (Due::Known, ClientResponse::Thread(state)) => thread.hear(state),
            (Due::Known, ClientResponse::Error { code, .. })
                if code.as_deref() == Some(NEVER_STARTED) =>
            {
                let why = format!(
                    "{name} has no memory of it, so that machine may have been set back to an older copy"
                );
                end_unstarted(&mut thread, why, Some(FORGOTTEN.to_owned()))?;
            }
            (Due::Cancel, ClientResponse::Thread(state)) => {
                if thread.state.process.ended.is_some() {
                    thread.record(vec![Fact::CancelTakenThere])?;
                }
                thread.hear(state);
            }
            (Due::Cancel, ClientResponse::Error { code, .. })
                if code.as_deref() == Some(NEVER_STARTED) =>
            {
                end_cancelled(&mut thread)?;
            }
            // An older Meridian can't have it, or can't say.
            _ => return Ok(Told::Unheard),
        }
        Ok(Told::Heard)
    }

    /// From when on whoever waits is to be told that the machine can't be reached. The wait that tells it writes that down
    /// (`waits.rs`), as there may be none by then.
    fn out_of_reach_at(&self, thread: &Shared, away: Option<Instant>) -> Option<Instant> {
        let away = away?;
        let project = self.project_of(thread).ok()?;
        let limit = project
            .config
            .effective_config
            .timeouts
            .remote_unreachable_seconds;
        away.checked_add(Duration::from_secs(limit))
    }

    /// That machine says how it went. It has nothing left to do for this machine once it hears that this is on disk, or
    /// that nobody here waits for it. Of one that isn't over it is only the latest news.
    pub fn take_report(
        self: &Rc<Self>,
        asked: &Asked,
        handle: &str,
        start: &str,
        state: &ThreadState,
    ) -> io::Result<ClientResponse> {
        let from = asked
            .caller
            .machine
            .as_ref()
            .map(|it| it.machine_id.as_str());
        if self.index.find(handle)?.is_none() {
            return Ok(ClientResponse::Done);
        }
        let is_over = state.status.is_over();
        let thread = self.thread(handle)?;
        let is_known = {
            let mut thread = thread.borrow_mut();
            let process = &thread.state.process;
            // This machine may have been set back to an older copy since, and have given the name again.
            let is_it = |it: &There| Some(it.machine.as_str()) == from && it.key == start;
            let remote = process.remote().filter(|it| is_it(&it.asked));
            let is_known = remote.is_some();
            match (remote, &process.ended) {
                (Some(_), _) if !is_handle(&state.handle) => {
                    return Err(invalid("this isn't how a spawn stands"));
                }
                (Some(_), None) if is_over => thread.end_reported(state)?,
                (Some(_), None) => thread.hear(Box::new(state.clone())),
                (Some(remote), Some(_)) if remote.owes_cancel && is_over => {
                    thread.record(vec![Fact::CancelTakenThere])?;
                }
                _ => {}
            }
            is_known
        };
        if let Some(machine) = from.filter(|_| is_known) {
            // It wouldn't ask this one if it didn't trust it.
            self.note_met(machine, None);
        }
        self.follow_up();
        Ok(ClientResponse::Done)
    }

    /// End it here now. The cancel is still owed, and is sent when that machine is back.
    pub fn give_up(&self, asked: &Asked, handle: &str) -> io::Result<ClientResponse> {
        let thread = self.thread(handle)?;
        let done = ClientResponse::Done;
        {
            let mut thread = thread.borrow_mut();
            let process = &thread.state.process;
            if process.remote().is_none() {
                return Err(invalid(format!(
                    "{handle} runs on this machine, so there is nothing to give up: `spawn cancel {handle}` ends it"
                )));
            }
            if process.ended.is_some() {
                return Ok(done);
            }
            let end = ProcessEnd {
                cancelled: true,
                ..ProcessEnd::default()
            };
            let facts = vec![Fact::GivenUpThere];
            let why = Some("given up".to_owned());
            thread.end_remote(facts, end, Outcome::Cancelled, why, asked.record(&done)?)?;
        }
        self.follow_up();
        Ok(done)
    }

    /// The machine that runs it now, and what it is called there.
    pub fn runs_there(&self, handle: &str) -> Option<(String, Option<String>)> {
        let thread = self.threads.borrow().get(handle).cloned()?;
        let thread = thread.borrow();
        let process = &thread.state.process;
        let remote = process.remote().filter(|_| process.ended.is_none())?;
        Some((remote.asked.machine.clone(), remote.handle.clone()))
    }

    /// The threads here of all that a machine runs for this one now, by what they are called there. **This alone says when
    /// `desk/p7` means a thread here**: before and after, it is desk's own to speak of.
    pub fn started_there(&self, machine_id: &str) -> HashMap<String, StartedThere> {
        let mut started: HashMap<_, StartedThere> = HashMap::new();
        for thread in self.in_memory() {
            let thread = thread.borrow();
            let process = &thread.state.process;
            let remote = process.remote().filter(|_| process.ended.is_none());
            let remote = remote.filter(|it| it.asked.machine == machine_id);
            let Some((there, remote)) = remote.and_then(|it| Some((it.handle.clone()?, it))) else {
                continue;
            };
            // A machine that was set back to an older copy gives a name again, and means the later one by it.
            let own = &thread.handle;
            let is_later = |it: &StartedThere| (it.handle.len(), &it.handle) > (own.len(), own);
            if !started.get(&there).is_some_and(is_later) {
                let (handle, start) = (own.clone(), remote.asked.key.clone());
                started.insert(there, StartedThere { handle, start });
            }
        }
        started
    }

    /// Ask that machine how it stands, if it can be reached. Without an answer there is what it said last, and perhaps why
    /// it says no more (`silence.rs`).
    pub async fn look_there(&self, handle: &str) -> io::Result<()> {
        let thread = self.thread(handle)?;
        let (machine, who, request) = {
            let thread = thread.borrow();
            let process = &thread.state.process;
            let remote = process.remote().filter(|_| process.ended.is_none());
            let Some(remote) = remote.filter(|it| it.handle.is_some()) else {
                return Ok(());
            };
            let request = ClientRequest::Show {
                handle: remote.asked.key.clone(),
                assignment: None,
            };
            (
                remote.asked.machine.clone(),
                remote.asked.who.clone(),
                request,
            )
        };
        if !self.link.is_there(&machine) {
            return Ok(());
        }
        let sent = Cell::new(false);
        let answer = self.ask_machine(&machine, &who, None, request, &sent);
        if let Ok(Ok(Some(ClientResponse::Thread(state)))) = timeout(LOOK_LIMIT, answer).await {
            thread.borrow_mut().hear(state);
            self.follow_up();
        }
        Ok(())
    }

    /// What that machine said of it, as a state of this thread. Threads of that machine have its ID before their names.
    pub fn describe_there(&self, thread: &Thread, state: &mut ThreadState) -> io::Result<()> {
        let process = &thread.state.process;
        let Some(remote) = process.remote() else {
            return Ok(());
        };
        let id = &remote.asked.machine;
        let name = self.machine_name(id);
        let is_over = process.ended.is_some();
        let said = thread.said.as_ref();
        let there = match thread.reported()? {
            Some(report) => Some(report),
            None => said.map(|it| it.state.clone()),
        };
        if let Some(mut there) = there {
            for it in there.names_mut() {
                let is_whole = it.split_once('/').is_some_and(|(id, _)| is_machine_id(id));
                if !is_whole {
                    *it = format!("{id}/{it}");
                }
            }
            // It is over here once its report is, whatever that machine has said when somebody looked.
            if !is_over && there.status.is_over() {
                there.unfinished_text = std::mem::take(&mut there.report);
            }
            let own = std::mem::replace(state, *there);
            state.status = own.status;
            state.reason = own.reason;
            state.permissions = own.permissions;
            state.ended = own.ended;
            state.handle = own.handle;
            state.parent = own.parent;
            state.assignment = own.assignment;
            state.forked_from = own.forked_from;
            state.from_threads = own.from_threads;
            state.moved_from = own.moved_from;
            state.project = own.project;
            state.project_shared = own.project_shared;
            state.project_root = own.project_root;
            state.work = own.work;
            state.description = own.description;
            state.agent = own.agent;
        }
        state.runs_on = Some(RunsOn {
            machine: name.clone(),
            handle: name_there(process).map(|it| format!("{id}/{it}")),
            silence: self.silence(id).filter(|_| !is_over || remote.owes_cancel),
            owes_cancel: remote.owes_cancel,
            said_seconds_ago: said.map(|it| it.at.elapsed().as_secs()),
        });
        state.machine = Some(name);
        Ok(())
    }

    /// Why nothing goes on with it from here.
    pub fn stays_there(
        &self,
        thread: &Thread,
        command: impl FnOnce(&str) -> String,
    ) -> io::Result<()> {
        match self.left_there(thread, command) {
            None => Ok(()),
            Some((why, how)) => Err(invalid(why_and_how(&why, how.as_deref()))),
        }
    }

    /// The same, apart from how it goes on.
    pub fn left_there(
        &self,
        thread: &Thread,
        command: impl FnOnce(&str) -> String,
    ) -> Option<(String, Option<String>)> {
        let handle = &thread.handle;
        let remote = thread.state.process.remote()?;
        let name = self.machine_name(&remote.asked.machine);
        let process = &thread.state.process;
        Some(match (name_there(process), &process.ended) {
            (_, None) => (format!("{handle} is running on {name}"), None),
            (None, _) => (
                format!("{name} has nothing of {handle}, so there is nothing to continue"),
                None,
            ),
            (Some(there), _) => (
                format!("{handle} ran on {name}, and so far only a command there goes on with it"),
                Some(format!(
                    "On {name}: {} {}",
                    Audience::Person.program(),
                    command(there)
                )),
            ),
        })
    }
}
