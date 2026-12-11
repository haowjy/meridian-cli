use std::{
    path::PathBuf,
    process::Child,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use meridian_harness::{
    Control, Decision, Exit, HarnessEvent, HolderAction, Input, Intent as HarnessIntent, IntentId,
    IntentRef, LogRecord, Output, StdioMachine, TurnOutcome, claude,
};
use tokio::net::UnixStream;
use uuid::Uuid;

use crate::{
    crash,
    holder::{self, Body, Identity, Launch, Lock, Reader},
    launch, platform,
    state::{self, Effect, End, Entry, Intent, IntentState, Outcome, Status, Thread},
};

pub struct Run {
    socket: PathBuf,
    launched: Option<Launch>,
    child: Option<Child>,
    reader: Option<Reader>,
    machine: claude::Machine,
    identity: Option<Identity>,
    writer: Option<UnixStream>,
    prompt: Option<String>,
    delay_until: Instant,
    admit_by: Instant,
    last_admission: Option<Instant>,
    ending: Ending,
    saw_stream: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Ending {
    Open,
    Closing,
    Stopping,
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
    pub fn new(thread: &Thread, launched: Option<Launch>, prompt: Option<String>) -> Result<Self> {
        let delay = if launched.is_some() {
            launch::test_number("MERIDIAN_NEXT_TEST_HOLDER_DELAY_MS").unwrap_or(0)
        } else {
            0
        };
        Ok(Self {
            socket: platform::socket_path(&thread.log())?,
            launched,
            child: None,
            reader: None,
            machine: claude::Machine::default(),
            identity: None,
            writer: None,
            prompt,
            delay_until: Instant::now() + Duration::from_millis(delay),
            admit_by: Instant::now() + Duration::from_millis(delay) + Duration::from_secs(15),
            last_admission: None,
            ending: Ending::Open,
            saw_stream: false,
        })
    }

    pub fn settled(&self, thread: &Thread) -> bool {
        self.writer.is_some() || thread.process.as_ref().is_some_and(|p| p.end.is_some())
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

    pub async fn tick(&mut self, thread: &mut Thread, accept_new: bool) -> Result<()> {
        self.reap()?;
        if thread
            .process
            .as_ref()
            .context("missing process")?
            .end
            .is_some()
        {
            return Ok(());
        }
        if let Some(launch) = &mut self.launched
            && launch.child.try_wait()?.is_some()
        {
            self.launched = None;
        }
        if self.writer.is_none() {
            match holder::lock_status(&thread.log())? {
                Lock::Held => {
                    if Instant::now() < self.delay_until {
                        return Ok(());
                    }
                    if self
                        .last_admission
                        .is_some_and(|t| t.elapsed() < Duration::from_millis(40))
                    {
                        return Ok(());
                    }
                    self.last_admission = Some(Instant::now());
                    let Some(admission) = holder::admit(&self.socket).await? else {
                        if Instant::now() >= self.admit_by
                            && let Some(mut launch) = self.launched.take()
                        {
                            let mut log = Reader::open(thread.log())?;
                            ensure!(
                                log.next()?.is_none(),
                                "holder has a log but did not admit its launcher"
                            );
                            launch.child.kill()?;
                            launch.child.wait()?;
                        }
                        return Ok(());
                    };
                    if let Some(Launch { child, .. }) = self.launched.take() {
                        self.child = Some(child);
                    }
                    self.read(thread, Some(admission.seq))?;
                    let reader = self.reader.as_ref().context("admission without a log")?;
                    ensure!(
                        reader.seq == admission.seq
                            && reader.end == admission.end
                            && self.identity.as_ref() == Some(&admission.identity),
                        "admission does not match log"
                    );
                    self.writer = Some(admission.socket);
                    self.restart_intents(thread)?;
                }
                Lock::Missing | Lock::Free => {
                    self.read(thread, None)?;
                    if thread.process.as_ref().unwrap().end.is_none() {
                        let complete = self
                            .identity
                            .as_ref()
                            .map(Identity::sweep)
                            .transpose()?
                            .unwrap_or(true);
                        self.end_lost(thread, complete)?;
                        platform::remove_socket(&self.socket)?;
                    }
                    return Ok(());
                }
            }
        }
        self.read(thread, None)?;
        if thread.process.as_ref().unwrap().end.is_some() {
            self.writer = None;
            return Ok(());
        }
        // An EOF between the read and lock check is fenced by a second read on the next tick.
        if !matches!(holder::lock_status(&thread.log())?, Lock::Held) {
            self.writer = None;
            return Ok(());
        }
        match self.plan(thread, accept_new, state::now_ms()) {
            Action::None => {}
            Action::Stop => {
                self.prompt.take();
                self.stop(true).await;
            }
            Action::Close => self.stop(false).await,
            Action::FailUnstarted => {
                self.end_unstarted(thread)?;
                self.stop(false).await;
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
                )
                .await?;
            }
            Action::DenyAsk(ask) => {
                self.answer(thread, ask, None).await?;
            }
        }
        Ok(())
    }

    pub fn open_asks(&self) -> impl Iterator<Item = &str> {
        self.machine.open_asks().map(|ask| ask.id.0.as_str())
    }

    pub fn answerable(&self, thread: &Thread, ask: &str) -> bool {
        self.writer.is_some()
            && !thread.cancelled
            && !thread.status.done()
            && self.open_asks().any(|id| id == ask)
            && !thread
                .intents
                .values()
                .any(|i| i.ask.as_deref() == Some(ask) && i.state != IntentState::NotSent)
    }

    pub async fn answer(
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
        )
        .await?;
        Ok(id)
    }

    fn plan(&self, thread: &Thread, allow_answers: bool, now_ms: u64) -> Action {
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
            if allow_answers
                && let Some(ask) = self.machine.open_asks().find(|ask| {
                    !thread.intents.values().any(|intent| {
                        intent.ask.as_deref() == Some(&ask.id.0)
                            && intent.state != IntentState::NotSent
                    })
                })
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
        let mut effects = self.effects(thread, outputs, None, false)?;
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
                        IntentState::NotSent
                    },
                });
            }
        }
        for effect in &mut effects {
            if let Effect::ProcessEnded(end) = effect {
                end.reason = Some("holder failed; exit status unknown".into());
            }
        }
        thread.append(Entry::Reconciled { effects })
    }

    pub fn warm_idle(&self) -> bool {
        self.ending == Ending::Open
    }

    pub fn has_prompt_pending(&self) -> bool {
        self.prompt.is_some()
    }
    pub async fn stop(&mut self, terminate: bool) {
        let (target, control) = if terminate {
            (Ending::Stopping, Control::Stop)
        } else {
            (Ending::Closing, Control::CloseStdin)
        };
        if self.ending >= target {
            return;
        }
        if let Some(writer) = &mut self.writer {
            if holder::frame(writer, HolderAction::Control(control))
                .await
                .is_ok()
            {
                self.ending = target;
            } else {
                self.writer = None;
            }
        }
    }

    fn step(&mut self, input: Input) -> Vec<Output> {
        let (machine, outputs) = std::mem::take(&mut self.machine).step(input);
        self.machine = machine;
        outputs
    }

    async fn send_intent(
        &mut self,
        thread: &mut Thread,
        intent: HarnessIntent,
        point: &str,
    ) -> Result<()> {
        let outputs = self.step(Input::Intent(intent));
        let mut facts = Vec::new();
        for output in outputs {
            if let Output::Holder(action) = output {
                if let Some(writer) = &mut self.writer {
                    match holder::frame(writer, action).await {
                        Ok(()) => crash(point),
                        Err(_) => self.writer = None,
                    }
                }
            } else {
                facts.push(output);
            }
        }
        let effects = self.effects(thread, facts, None, false)?;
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
        let effects = self.effects(thread, outputs, None, false)?;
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

    fn read(&mut self, thread: &mut Thread, through: Option<u64>) -> Result<()> {
        if self.reader.is_none() {
            match Reader::open(thread.log()) {
                Ok(reader) => self.reader = Some(reader),
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
        let cursor = thread.process.as_ref().unwrap().cursor.0;
        loop {
            let reader = self.reader.as_mut().unwrap();
            if through.is_some_and(|seq| reader.seq >= seq) {
                break;
            }
            let Some(record) = reader.next()? else {
                break;
            };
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
            let report = if record.seq > cursor {
                match &log {
                    LogRecord::Stdout(line) => result_text(line),
                    _ => None,
                }
            } else {
                None
            };
            let outputs = self.step(Input::Log(log));
            if record.seq <= cursor {
                continue;
            }
            if exiting {
                crash("after_exit_seen");
            }
            let mut effects = self.effects(thread, outputs, report, true)?;
            if exiting {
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
                                IntentState::NotSent
                            },
                        });
                    }
                }
            }
            if !effects.is_empty() {
                thread.append(Entry::Log {
                    seq: record.seq,
                    end: record.end,
                    effects,
                })?;
            }
        }
        Ok(())
    }

    fn effects(
        &mut self,
        thread: &Thread,
        outputs: Vec<Output>,
        report: Option<String>,
        log: bool,
    ) -> Result<Vec<Effect>> {
        let mut effects = Vec::new();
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
                    ..
                }) if !thread.status.done()
                    && intents
                        .iter()
                        .any(|id| id.0 == thread.birth.prompt_id.to_string()) =>
                {
                    let mut outcome = outcome(thread, Some(result), cost_usd, None);
                    if outcome.status == Status::Ok {
                        if !(thread.native_bound
                            || effects.iter().any(|e| matches!(e, Effect::NativeBound)))
                        {
                            outcome.status = Status::Failed;
                            outcome.reason =
                                Some("Claude did not bind the reserved native session ID".into());
                        } else if let Some(text) = &report {
                            crash("before_report_written");
                            state::atomic(&thread.report(), text.as_bytes())?;
                        } else {
                            outcome.status = Status::Failed;
                            outcome.reason = Some("Claude result contained no final text".into());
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
        Ok(effects)
    }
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

// The adapter's TurnEnded event carries correlation and cost, but not Claude's final result.
fn result_text(line: &str) -> Option<String> {
    if !line.contains("\"result\"") {
        return None;
    }
    let raw: serde_json::Value = serde_json::from_str(line).ok()?;
    if raw.get("type")?.as_str()? != "result" {
        return None;
    }
    Some(raw.get("result")?.as_str()?.to_owned())
}
