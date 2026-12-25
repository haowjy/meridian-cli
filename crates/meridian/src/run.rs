use std::{
    collections::VecDeque,
    path::PathBuf,
    process::Child,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use meridian_harness::{
    Control, Decision, Exit, HarnessEvent, HolderAction, Input, Intent as HarnessIntent, IntentId,
    IntentRef, LogRecord, Output, StdioMachine, TurnOutcome, claude,
};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::{
    crash,
    holder::{self, Admission, Body, Identity, Launch, Lock, Reader, Record, Writer},
    launch, platform,
    state::{self, Effect, End, Entry, Intent, IntentState, Outcome, Status, Thread},
};

pub struct Run {
    socket: PathBuf,
    work: Option<Work>,
    admission: Option<Admission>,
    start_failure: Option<String>,
    launched: Option<Launch>,
    child: Option<Child>,
    reader: Option<Reader>,
    batch: Option<(VecDeque<Record>, bool)>,
    machine: claude::Machine,
    identity: Option<Identity>,
    writer: Option<Writer>,
    prompt: Option<String>,
    delay_until: Instant,
    following: Following,
    next_fault_log: Option<Instant>,
    retry_at: Instant,
    retry_delay: Duration,
    ending: Ending,
    cancel_fallback_at: Option<Instant>,
    saw_stream: bool,
}

type Batch = (Option<Reader>, VecDeque<Record>, bool);

enum Work {
    Launch(JoinHandle<Result<Launch>>),
    Admit(JoinHandle<Result<Option<Admission>>>),
    Frame(JoinHandle<Result<Writer>>, Option<Ending>),
    Sweep(JoinHandle<Result<bool>>),
    FaultExit(JoinHandle<Result<End>>),
    Read(JoinHandle<Result<Batch>>),
    Report(JoinHandle<Result<Entry>>),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ending {
    Open,
    Closing,
    Stopping,
}

#[derive(PartialEq, Eq)]
enum Following {
    Recovering,
    Admitted,
    Settling,
}

enum Action {
    None,
    SendPrompt,
    DenyAsk(meridian_harness::AskId),
    FailUnstarted,
    Close,
    Stop,
}

impl Run {
    pub fn new(thread: &Thread, prompt: Option<String>) -> Result<Self> {
        let delay = if prompt.is_some() {
            launch::test_number("MERIDIAN_NEXT_TEST_HOLDER_DELAY_MS").unwrap_or(0)
        } else {
            0
        };
        Ok(Self {
            socket: platform::socket_path(&thread.log())?,
            launched: None,
            work: None,
            admission: None,
            start_failure: None,
            child: None,
            reader: None,
            batch: None,
            machine: claude::Machine::default(),
            identity: None,
            writer: None,
            prompt,
            delay_until: Instant::now() + Duration::from_millis(delay),
            following: Following::Recovering,
            next_fault_log: None,
            retry_at: Instant::now(),
            retry_delay: Duration::from_millis(40),
            ending: Ending::Open,
            cancel_fallback_at: None,
            saw_stream: false,
        })
    }

    pub fn launch(&mut self, task: JoinHandle<Result<Launch>>) {
        self.work = Some(Work::Launch(task));
    }

    pub fn recovering(&self) -> bool {
        self.following == Following::Recovering
    }

    pub fn settling(&self) -> bool {
        self.following == Following::Settling
    }

    fn lose_writer(&mut self) {
        self.writer = None;
        if self.following == Following::Admitted {
            self.following = Following::Settling;
        }
    }

    pub fn fault_log_due(&mut self) -> bool {
        let now = Instant::now();
        if self.next_fault_log.is_some_and(|next| next > now) {
            return false;
        }
        self.next_fault_log = Some(now + Duration::from_secs(5));
        true
    }

    pub fn writes_pending(&self) -> bool {
        match &self.work {
            Some(Work::Launch(job)) => !job.is_finished(),
            Some(Work::Frame(job, _)) => !job.is_finished(),
            Some(Work::Report(job)) => !job.is_finished(),
            _ => false,
        }
    }

    // Work that affects another owner never waits inside the daemon's state writer.
    async fn finish_io(&mut self, thread: &mut Thread) -> Result<bool> {
        let Some(work) = &self.work else {
            return Ok(true);
        };
        let ready = match work {
            Work::Launch(job) => job.is_finished(),
            Work::Admit(job) => job.is_finished(),
            Work::Frame(job, _) => job.is_finished(),
            Work::Sweep(job) => job.is_finished(),
            Work::FaultExit(job) => job.is_finished(),
            Work::Read(job) => job.is_finished(),
            Work::Report(job) => job.is_finished(),
        };
        if !ready {
            return Ok(false);
        }
        match self.work.take().unwrap() {
            Work::Launch(job) => match job.await? {
                Ok(launch) => self.launched = Some(launch),
                Err(err) => {
                    self.start_failure = Some(format!("holder launch failed: {err:#}"));
                    self.prompt = None;
                    self.end_lost(thread, true)?;
                }
            },
            Work::Admit(job) => self.admission = job.await??,
            Work::Frame(job, ending) => match job.await? {
                Ok(writer) => {
                    self.writer = Some(writer);
                    if let Some(ending) = ending {
                        self.ending = ending;
                    }
                }
                Err(_) => self.lose_writer(),
            },
            Work::Sweep(job) => {
                self.end_lost(thread, job.await??)?;
                platform::remove_socket(&self.socket)?;
            }
            Work::FaultExit(job) => {
                let end = job.await??;
                let mut effects = vec![Effect::ProcessEnded(end)];
                end_intents(thread, &mut effects, IntentState::Unknown);
                thread.append(Entry::Reconciled { effects })?;
                platform::remove_socket(&self.socket)?;
            }
            Work::Read(job) => {
                let (reader, records, complete) = job.await??;
                self.reader = reader;
                self.batch = Some((records, complete));
            }
            Work::Report(job) => thread.append(job.await??)?,
        }
        Ok(true)
    }

    pub fn reap(&mut self) -> Result<bool> {
        if let Some(child) = &mut self.child
            && child.try_wait()?.is_none()
        {
            return Ok(false);
        }
        self.child = None;
        Ok(true)
    }

    pub async fn tick(&mut self, thread: &mut Thread) -> Result<()> {
        self.reap()?;
        if !self.finish_io(thread).await? || thread.process.as_ref().unwrap().end.is_some() {
            return Ok(());
        }
        if let Some(launch) = &mut self.launched
            && let Some(status) = launch.child.try_wait()?
        {
            self.start_failure = Some(format!(
                "holder exited during admission: {status}; see holder stderr"
            ));
            self.launched = None;
        }
        if thread.fault.is_some() {
            return self.follow_fault(thread);
        }
        if self.writer.is_none() {
            if let Some(seq) = self.admission.as_ref().map(|admission| admission.seq) {
                if !self.read(thread, Some(seq))? {
                    return Ok(());
                }
                let admission = self.admission.take().unwrap();
                let reader = self.reader.as_ref().context("admission without a log")?;
                ensure!(
                    reader.seq == admission.seq
                        && reader.end == admission.end
                        && self.identity.as_ref() == Some(&admission.identity),
                    "admission does not match log"
                );
                if let Some(Launch { child, .. }) = self.launched.take() {
                    self.child = Some(child);
                }
                self.writer = Some(admission.writer);
                self.retry_delay = Duration::from_millis(40);
                self.following = Following::Admitted;
                self.restart_intents(thread)?;
            } else {
                match holder::lock_status(&thread.log())? {
                    Lock::Held => {
                        self.admit();
                        return Ok(());
                    }
                    Lock::Missing | Lock::Free => {
                        if self.read(thread, None)?
                            && thread.process.as_ref().unwrap().end.is_none()
                        {
                            if let Some(identity) = self.identity.take() {
                                self.work =
                                    Some(Work::Sweep(tokio::task::spawn_blocking(move || {
                                        holder::sweep(&identity)
                                    })));
                            } else {
                                // The holder lets the harness exec only after logging its
                                // identity; a gated child exits on the gate's EOF.
                                self.start_failure.get_or_insert_with(|| {
                                    "holder stopped before starting the harness".into()
                                });
                                self.end_lost(thread, true)?;
                            }
                        }
                        return Ok(());
                    }
                }
            }
        }
        let caught_up = self.read(thread, None)?;
        if !caught_up && (!thread.cancelled || self.work.is_some()) {
            return Ok(());
        }
        if thread.process.as_ref().unwrap().end.is_some() {
            self.writer = None;
            return Ok(());
        }
        // If the holder exited during the read, re-read behind the free lock next tick.
        if !matches!(holder::lock_status(&thread.log())?, Lock::Held) {
            self.lose_writer();
            return Ok(());
        }
        match self.plan(thread, state::now_ms()) {
            Action::None => {}
            Action::Stop => {
                self.prompt.take();
                let interrupt = !thread.status.done()
                    && thread
                        .intents
                        .get(&thread.birth.prompt_id)
                        .is_some_and(|intent| {
                            matches!(intent.state, IntentState::Sent | IntentState::Accepted)
                        });
                self.stop(true, interrupt);
            }
            Action::Close => self.stop(false, false),
            Action::FailUnstarted => {
                self.end_unstarted(thread)?;
                self.stop(false, false);
            }
            Action::SendPrompt => {
                let text = self.prompt.take().expect("pending prompt");
                let id = thread.birth.prompt_id;
                thread.append(Entry::IntentJournaled(Intent {
                    request: None,
                    id,
                    ask: None,
                    state: IntentState::Journaled,
                }))?;
                crash("after_intent_journaled");
                self.send_intent(
                    thread,
                    HarnessIntent::SendTurn {
                        id: IntentId(id.to_string()),
                        text,
                    },
                    "after_frame_written",
                )?;
            }
            Action::DenyAsk(ask) => {
                self.answer(thread, ask, None)?;
            }
        }
        Ok(())
    }

    fn admit(&mut self) {
        let now = Instant::now();
        if now >= self.delay_until && now >= self.retry_at {
            self.retry_at = now + self.retry_delay;
            self.retry_delay = (self.retry_delay * 2).min(Duration::from_secs(1));
            let socket = self.socket.clone();
            self.work = Some(Work::Admit(tokio::spawn(async move {
                holder::admit(&socket).await
            })));
        }
    }

    pub fn enter_fault(&mut self) {
        self.prompt = None;
        self.writer = None;
        self.admission = None;
        self.reader = None;
        self.batch = None;
        self.machine = claude::Machine::default();
        self.ending = Ending::Open;
        self.cancel_fallback_at = None;
        self.retry_at = self
            .retry_at
            .max(Instant::now() + Duration::from_millis(250));
        if let Some(Launch { child, .. }) = self.launched.take() {
            self.child = Some(child);
        }
    }

    fn follow_fault(&mut self, thread: &Thread) -> Result<()> {
        if self.writer.is_none() && self.admission.is_none() && Instant::now() < self.retry_at {
            return Ok(());
        }
        let log = thread.log();
        match holder::lock_status(&log)? {
            Lock::Held => {
                if let Some(admission) = self.admission.take() {
                    ensure!(
                        self.identity
                            .as_ref()
                            .is_none_or(|identity| *identity == admission.identity),
                        "admission does not match the previously verified holder"
                    );
                    self.identity = Some(admission.identity);
                    self.writer = Some(admission.writer);
                }
                if self.writer.is_some() {
                    self.stop(true, false);
                } else {
                    self.admit();
                }
            }
            Lock::Free | Lock::Missing => {
                self.writer = None;
                let identity = self.identity.clone();
                self.work = Some(Work::FaultExit(tokio::task::spawn_blocking(move || {
                    holder::fault_exit(log, identity)
                })));
            }
        }
        Ok(())
    }

    pub fn open_asks(&self) -> impl Iterator<Item = &str> {
        self.machine.open_asks().map(|ask| ask.id.0.as_str())
    }

    pub fn answerable(&self, thread: &Thread, ask: &str) -> bool {
        self.writer.is_some()
            && thread.fault.is_none()
            && self.work.is_none()
            && !thread.cancelled
            && !thread.status.done()
            && self.open_asks().any(|id| id == ask)
            && !thread
                .intents
                .values()
                .any(|i| i.ask.as_deref() == Some(ask) && i.state != IntentState::NotSent)
    }

    pub fn answer(
        &mut self,
        thread: &mut Thread,
        ask: meridian_harness::AskId,
        request: Option<(Option<String>, Uuid)>,
    ) -> Result<Uuid> {
        let id = Uuid::new_v4();
        thread.append(Entry::IntentJournaled(Intent {
            id,
            request,
            ask: Some(ask.0.clone()),
            state: IntentState::Journaled,
        }))?;
        crash("after_answer_journaled");
        self.send_intent(
            thread,
            HarnessIntent::Answer {
                ask,
                decision: Decision::Deny {
                    message: "This headless Meridian step does not grant interactive permissions."
                        .into(),
                },
            },
            "after_answer_written",
        )?;
        Ok(id)
    }

    fn plan(&self, thread: &Thread, now_ms: u64) -> Action {
        if thread.cancelled {
            return Action::Stop;
        }
        if self.prompt.is_some() {
            return Action::SendPrompt;
        }
        if !thread.status.done() {
            if !thread.intents.contains_key(&thread.birth.prompt_id) {
                return Action::FailUnstarted;
            }
            if let Some(ask) = self
                .machine
                .open_asks()
                .find(|ask| self.answerable(thread, &ask.id.0))
            {
                return Action::DenyAsk(ask.id.clone());
            }
        }
        if thread
            .outcome
            .as_ref()
            .is_some_and(|o| o.cache_deadline_ms <= now_ms)
        {
            return Action::Close;
        }
        Action::None
    }

    fn end_unstarted(&mut self, thread: &mut Thread) -> Result<()> {
        let mut effects: Vec<_> = thread.unsent_unjournaled_prompt().into_iter().collect();
        if !thread.status.done() {
            effects.push(Effect::PromptEnded(outcome(
                thread,
                None,
                None,
                Some("prompt was not sent"),
            )));
        }
        if !effects.is_empty() {
            thread.append(Entry::Reconciled { effects })?;
        }
        Ok(())
    }

    fn end_lost(&mut self, thread: &mut Thread, complete: bool) -> Result<()> {
        let outputs = self.step(Input::Log(LogRecord::Exit(Exit {
            code: None,
            signal: None,
            incomplete_cleanup: !complete,
        })));
        let (mut effects, _) = self.effects(thread, outputs, false);
        end_intents(thread, &mut effects, IntentState::NotSent);
        for effect in &mut effects {
            match effect {
                Effect::ProcessEnded(end) => {
                    end.reason = Some(
                        self.start_failure
                            .clone()
                            .unwrap_or_else(|| "holder failed; exit status unknown".into()),
                    );
                }
                Effect::PromptEnded(outcome) if self.start_failure.is_some() => {
                    outcome.reason = self.start_failure.clone();
                }
                _ => {}
            }
        }
        thread.append(Entry::Reconciled { effects })
    }

    pub fn warm_idle(&self) -> bool {
        self.ending == Ending::Open
    }

    pub fn stop(&mut self, terminate: bool, interrupt: bool) {
        if self.ending == Ending::Stopping || self.work.is_some() || self.writer.is_none() {
            return;
        }
        if self.ending == Ending::Open {
            let mut actions = Vec::new();
            if interrupt {
                actions.extend(
                    self.step(Input::Intent(HarnessIntent::Interrupt {
                        id: IntentId(Uuid::new_v4().to_string()),
                    }))
                    .into_iter()
                    .filter_map(|output| match output {
                        Output::Holder(action) => Some(action),
                        _ => None,
                    }),
                );
            }
            actions.push(HolderAction::Control(Control::CloseStdin));
            self.frames(actions, None, Some(Ending::Closing));
        } else if terminate {
            // Give the in-band interrupt and EOF a chance to flush the native transcript.
            let fallback_at = self
                .cancel_fallback_at
                .get_or_insert_with(|| Instant::now() + holder::KILL_GRACE);
            if Instant::now() >= *fallback_at {
                self.frames(
                    vec![HolderAction::Control(Control::Stop)],
                    None,
                    Some(Ending::Stopping),
                );
            }
        }
    }

    fn frames(
        &mut self,
        actions: Vec<HolderAction>,
        point: Option<&'static str>,
        ending: Option<Ending>,
    ) {
        if !actions.is_empty()
            && let Some(mut writer) = self.writer.take()
        {
            self.work = Some(Work::Frame(
                tokio::spawn(async move {
                    for action in actions {
                        writer.frame(action).await?;
                        if let Some(point) = point {
                            crash(point);
                        }
                    }
                    Ok(writer)
                }),
                ending,
            ));
        }
    }

    fn step(&mut self, input: Input) -> Vec<Output> {
        let (machine, outputs) = std::mem::take(&mut self.machine).step(input);
        self.machine = machine;
        outputs
    }

    fn send_intent(
        &mut self,
        thread: &mut Thread,
        intent: HarnessIntent,
        point: &'static str,
    ) -> Result<()> {
        let outputs = self.step(Input::Intent(intent));
        let mut facts = Vec::new();
        let mut actions = Vec::new();
        for output in outputs {
            if let Output::Holder(action) = output {
                actions.push(action);
            } else {
                facts.push(output);
            }
        }
        self.frames(actions, Some(point), None);
        let (effects, _) = self.effects(thread, facts, false);
        if !effects.is_empty() {
            thread.append(Entry::Reconciled { effects })?;
        }
        Ok(())
    }

    fn restart_intents(&mut self, thread: &mut Thread) -> Result<()> {
        let pending = thread
            .intents
            .values()
            .filter(|intent| intent.state.in_flight())
            .map(|intent| match &intent.ask {
                Some(ask) => IntentRef::Answer(meridian_harness::AskId(ask.clone())),
                None => IntentRef::Turn(IntentId(intent.id.to_string())),
            })
            .collect();
        let outputs = self.step(Input::Restarted { pending });
        let (effects, _) = self.effects(thread, outputs, false);
        let not_sent = effects.iter().any(|e| matches!(e, Effect::IntentState { id, state: IntentState::NotSent } if *id == thread.birth.prompt_id));
        let mut effects = effects;
        if not_sent && !thread.status.done() {
            effects.push(Effect::PromptEnded(outcome(
                thread,
                None,
                None,
                Some("prompt was not sent"),
            )));
        }
        if !effects.is_empty() {
            thread.append(Entry::Reconciled { effects })?;
        }
        Ok(())
    }

    fn read(&mut self, thread: &mut Thread, through: Option<u64>) -> Result<bool> {
        let Some((mut records, complete)) = self.batch.take() else {
            let reader = self.reader.take();
            let path = thread.log();
            self.work = Some(Work::Read(tokio::task::spawn_blocking(move || {
                read_batch(path, reader, through)
            })));
            return Ok(false);
        };
        let cursor = thread.process.as_ref().unwrap().cursor.0;
        while let Some(record) = records.pop_front() {
            let Body::Log(log) = record.body else {
                let Body::Start(identity) = record.body else {
                    unreachable!()
                };
                ensure!(
                    record.seq == 1 && self.identity.replace(identity).is_none(),
                    "unexpected holder identity"
                );
                continue;
            };
            match log {
                LogRecord::Control(Control::CloseStdin) => {
                    self.ending = self.ending.max(Ending::Closing)
                }
                LogRecord::Control(Control::Stop) => self.ending = Ending::Stopping,
                _ => {}
            }
            let exiting = matches!(log, LogRecord::Exit(_));
            let outputs = self.step(Input::Log(log));
            if record.seq <= cursor {
                continue;
            }
            if exiting {
                crash("after_exit_seen");
            }
            let (mut effects, report) = self.effects(thread, outputs, true);
            if exiting {
                end_intents(thread, &mut effects, IntentState::NotSent);
            }
            if !effects.is_empty() {
                let (seq, end) = (record.seq, record.end);
                if let Some(report) = report {
                    let writer = if let Some(admission) = &self.admission {
                        // A result may be replayed before the full fence is read.
                        // Verify the socket peer against the start record before arming it.
                        ensure!(
                            self.identity.as_ref() == Some(&admission.identity),
                            "admission does not match log identity"
                        );
                        Some(&admission.writer)
                    } else {
                        self.writer.as_ref()
                    };
                    let mut lease_socket = writer.map(Writer::warm_socket).transpose()?.flatten();
                    let path = thread.report();
                    let handle = thread.birth.handle.clone();
                    self.work = Some(Work::Report(tokio::spawn(async move {
                        // Arm before making success visible; an EOF after this write
                        // does not revoke the holder's deadline.
                        if let Some(socket) = &mut lease_socket
                            && let Some(outcome) = effects.iter_mut().find_map(|e| match e {
                                Effect::PromptEnded(outcome) => Some(outcome),
                                _ => None,
                            })
                            && let Err(err) =
                                holder::warm_deadline(socket, outcome.cache_deadline_ms).await
                        {
                            eprintln!("{handle} setting holder cache deadline: {err:#}");
                            outcome.cache_deadline_ms = 0;
                        }
                        crash("before_report_written");
                        tokio::task::spawn_blocking(move || {
                            state::atomic(&path, report.as_bytes())
                        })
                        .await??;
                        Ok(Entry::Log { seq, end, effects })
                    })));
                    self.batch = Some((records, complete));
                    return Ok(false);
                }
                thread.append(Entry::Log { seq, end, effects })?;
            }
        }
        Ok(complete)
    }

    fn effects(
        &mut self,
        thread: &Thread,
        outputs: Vec<Output>,
        log: bool,
    ) -> (Vec<Effect>, Option<String>) {
        let mut effects = Vec::new();
        let mut report = None;
        for output in outputs {
            match output {
                Output::Intent { intent, state } => {
                    let id = match intent {
                        IntentRef::Turn(id) => Uuid::parse_str(&id.0)
                            .ok()
                            .filter(|id| thread.intents.contains_key(id)),
                        IntentRef::Answer(ask) => thread
                            .intents
                            .values()
                            .find(|i| i.ask.as_deref() == Some(&ask.0) && i.state.in_flight())
                            .map(|i| i.id),
                        IntentRef::Interrupt(_) => None,
                    };
                    if let Some(id) = id {
                        let state = state.into();
                        if log && id == thread.birth.prompt_id {
                            match state {
                                IntentState::Sent => crash("after_sent"),
                                IntentState::Accepted => crash("after_accepted"),
                                _ => {}
                            }
                        }
                        if thread.intents[&id].state != state {
                            effects.push(Effect::IntentState { id, state });
                        }
                    }
                }
                Output::Event(HarnessEvent::NativeBound { native_id })
                    if !thread.native_bound
                        && Uuid::parse_str(&native_id).ok() == Some(thread.birth.native_id) =>
                {
                    effects.push(Effect::NativeBound);
                }
                Output::Event(HarnessEvent::TurnStarted { intent: Some(id) })
                    if id.0 == thread.birth.prompt_id.to_string() && !thread.status.done() =>
                {
                    effects.push(Effect::TurnStarted);
                }
                Output::Event(HarnessEvent::Stream { .. }) if !self.saw_stream => {
                    self.saw_stream = true;
                    crash("mid_turn");
                }
                Output::Event(HarnessEvent::TurnEnded {
                    outcome: result,
                    intents,
                    cost_usd,
                    final_text,
                    reason,
                    ..
                }) if !thread.status.done()
                    && intents
                        .iter()
                        .any(|id| id.0 == thread.birth.prompt_id.to_string()) =>
                {
                    let mut outcome = outcome(thread, Some(result), cost_usd, reason.as_deref());
                    if outcome.status == Status::Ok {
                        if !(thread.native_bound
                            || effects.iter().any(|e| matches!(e, Effect::NativeBound)))
                        {
                            outcome.status = Status::Failed;
                            outcome.reason =
                                Some("harness did not bind the reserved native session ID".into());
                        } else if let Some(text) = final_text {
                            report = Some(text);
                        } else {
                            outcome.status = Status::Failed;
                            outcome.reason = Some("harness result contained no final text".into());
                        }
                    }
                    effects.push(Effect::PromptEnded(outcome));
                }
                Output::Event(HarnessEvent::HarnessExited { exit }) => {
                    if !thread.status.done()
                        && !effects.iter().any(|e| matches!(e, Effect::PromptEnded(_)))
                    {
                        effects.push(Effect::PromptEnded(outcome(
                            thread,
                            None,
                            None,
                            Some("harness exited before reporting a result"),
                        )));
                    }
                    effects.push(Effect::ProcessEnded(End {
                        code: exit.code,
                        signal: exit.signal,
                        incomplete_cleanup: exit.incomplete_cleanup,
                        reason: None,
                    }));
                }
                _ => {}
            }
        }
        (effects, report)
    }
}

fn end_intents(thread: &Thread, effects: &mut Vec<Effect>, missing_input: IntentState) {
    effects.extend(thread.unsent_unjournaled_prompt());
    for intent in thread.intents.values().filter(|i| i.state.in_flight()) {
        if !effects
            .iter()
            .any(|e| matches!(e, Effect::IntentState { id, .. } if *id == intent.id))
        {
            effects.push(Effect::IntentState {
                id: intent.id,
                state: if intent.state == IntentState::Sent {
                    IntentState::Unknown
                } else {
                    missing_input
                },
            });
        }
    }
}

fn read_batch(path: PathBuf, reader: Option<Reader>, through: Option<u64>) -> Result<Batch> {
    let mut reader = match reader {
        Some(reader) => reader,
        None => match Reader::open(path) {
            Ok(reader) => reader,
            Err(err)
                if err
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|err| err.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok((None, VecDeque::new(), true));
            }
            Err(err) => return Err(err),
        },
    };
    let mut records = VecDeque::new();
    let start = reader.end;
    while records.len() < 64 && reader.end - start < 1024 * 1024 {
        if through.is_some_and(|seq| reader.seq == seq) {
            return Ok((Some(reader), records, true));
        }
        let Some(record) = reader.next_record()? else {
            return Ok((Some(reader), records, true));
        };
        records.push_back(record);
    }
    Ok((Some(reader), records, false))
}

pub fn outcome(
    thread: &Thread,
    result: Option<TurnOutcome>,
    cost_usd: Option<f64>,
    reason: Option<&str>,
) -> Outcome {
    let status = if thread.cancelled {
        Status::Cancelled
    } else if result == Some(TurnOutcome::Ok) {
        Status::Ok
    } else {
        Status::Failed
    };
    let cache_deadline_ms = state::now_ms()
        + thread
            .process
            .as_ref()
            .filter(|_| result == Some(TurnOutcome::Ok) && status == Status::Ok)
            .map_or(0, |p| p.recipe.cache_secs.saturating_mul(1000));
    Outcome {
        status,
        cache_deadline_ms,
        cost_usd,
        reason: reason.map(str::to_owned),
    }
}
