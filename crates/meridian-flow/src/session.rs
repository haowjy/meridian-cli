//! Per-thread CLI session manager: session lifecycle, Stop unwind queue, warm-idle eviction,
//! and `HarnessEvent` -> `RunnerRuntimeEvent` mapping.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use meridian_harness::{
    Control, HarnessEvent, HolderAction, Input, Intent, IntentId, LogRecord, Output, Phase,
    StreamKind, TurnOutcome,
};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

pub use crate::driver::{
    HarnessKind, HolderProcessSpawner, LogSender, OPENCODE_ENV_REMOVE, ProcessHandle,
    ProcessSpawner, SpawnSpec, opencode_isolation_env, sweep_orphaned_holders,
};
use crate::{
    driver::{HarnessMachine, is_agy_command, make_machine},
    local_llm::{self, ChatMessage, LocalTurnOutcome, LocalTurnResult},
    mcp_proxy::McpRouter,
    model_discovery::{DiscoveredHarnessModels, ModelDiscoveryStore},
    outbox::{DeltaCoalescer, TurnOutbox},
    protocol::{
        ActiveTurnRef, ExternalSessionRef, FinishReason, RunEndedStatus, RunnerContentPart,
        RunnerErrorDetail, RunnerGenerateResult, RunnerPhase, RunnerRuntimeEvent,
        RunnerStreamEvent, RunnerUsage, WarmSessionInfo, WarmSessionState,
    },
    workspace::{PreparedWorkspace, prepare_workspace},
};

pub const DEFAULT_UNWIND_TIMEOUT: Duration = Duration::from_secs(5);
pub const DEFAULT_WARM_TTL: Duration = Duration::from_secs(300);
pub const DEFAULT_WARM_IDLE_CAP: usize = 4;

#[derive(Debug, Clone)]
pub struct SessionConfig {
    pub home: PathBuf,
    pub machine_id: String,
    pub proxy_exe: PathBuf,
    pub daemon_ipc: String,
    pub unwind_timeout: Duration,
    pub warm_ttl: Duration,
    pub warm_idle_cap: usize,
}

#[derive(Debug, Clone)]
pub struct OpenSessionSpec {
    pub thread_id: String,
    pub harness: String,
    pub cwd_key: String,
    pub agent_prompt: String,
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PromptSpec {
    pub thread_id: String,
    pub turn_id: String,
    pub prompt: String,
    pub prior_conversation: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Clone)]
enum SessionHandle {
    Process(ProcessHandle),
    Local(Option<tokio::sync::watch::Sender<bool>>),
}

impl SessionHandle {
    fn send_holder(&self, action: HolderAction) -> Result<()> {
        match self {
            Self::Process(h) => h.send(action),
            Self::Local(_) => Ok(()),
        }
    }

    fn cancel_local(&self) {
        if let Self::Local(Some(tx)) = self {
            let _ = tx.send(true);
        }
    }
}

struct LocalTurnLaunch {
    thread_id: String,
    generation: u64,
    model: Option<String>,
    messages: Vec<ChatMessage>,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
}

enum SessionPhase {
    IdleCold,
    IdleWarm {
        warm_until: DateTime<Utc>,
        last_active: Instant,
        handle: SessionHandle,
    },
    Working {
        turn_id: String,
        model: Option<String>,
        handle: SessionHandle,
        coalescer: DeltaCoalescer,
        accumulated_text: String,
    },
    Unwinding {
        since: Instant,
        queued: Option<PromptSpec>,
        handle: SessionHandle,
    },
}

/// What a CLI process was launched with. A process serves a turn only when the turn needs
/// exactly this; `session.open` can change `spec` while the process is still busy.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchKey {
    harness: HarnessKind,
    agent_prompt: String,
    model: Option<String>,
    effort: Option<String>,
}

struct ThreadSession {
    spec: OpenSessionSpec,
    harness: HarnessKind,
    installation_id: String,
    workspace: PreparedWorkspace,
    session_id: String,
    /// The live process's launch; `None` until one is spawned and for `local`.
    launched: Option<LaunchKey>,
    machine: Option<HarnessMachine>,
    local_messages: Vec<ChatMessage>,
    phase: SessionPhase,
    generation: u64,
}

pub struct SessionManager {
    config: SessionConfig,
    spawner: Arc<dyn ProcessSpawner>,
    outbox: Arc<Mutex<TurnOutbox>>,
    mcp_router: McpRouter,
    installation_ids: std::sync::Mutex<BTreeMap<HarnessKind, String>>,
    model_discovery: std::sync::Mutex<Option<Arc<ModelDiscoveryStore>>>,
    local_model_endpoints: Mutex<BTreeMap<String, String>>,
    /// Lock order: `sessions` before `outbox`. Events are appended while `sessions` is
    /// held so a coalescer flush can never overtake the event that preceded it.
    sessions: Mutex<HashMap<String, ThreadSession>>,
}

impl SessionManager {
    pub fn new(
        config: SessionConfig,
        spawner: Arc<dyn ProcessSpawner>,
        outbox: Arc<Mutex<TurnOutbox>>,
        mcp_router: McpRouter,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            spawner,
            outbox,
            mcp_router,
            installation_ids: std::sync::Mutex::new(BTreeMap::new()),
            model_discovery: std::sync::Mutex::new(None),
            local_model_endpoints: Mutex::new(BTreeMap::new()),
            sessions: Mutex::new(HashMap::new()),
        })
    }

    pub fn set_model_discovery(&self, store: Arc<ModelDiscoveryStore>) {
        *self.model_discovery.lock().unwrap() = Some(store);
    }

    pub async fn update_local_model_endpoints(&self, endpoints: BTreeMap<String, String>) {
        *self.local_model_endpoints.lock().await = endpoints;
    }

    fn installation_id_for(&self, harness: HarnessKind) -> Result<String> {
        let mut cache = self.installation_ids.lock().unwrap();
        if let Some(id) = cache.get(&harness) {
            return Ok(id.clone());
        }
        let id =
            crate::config::load_or_create_installation_id(&self.config.home, harness.as_str())?;
        cache.insert(harness, id.clone());
        Ok(id)
    }

    /// Prepares the managed workspace and records/updates the thread session.
    pub async fn open_session(&self, spec: OpenSessionSpec) -> Result<()> {
        let harness = HarnessKind::parse(&spec.harness)?;
        let installation_id = self.installation_id_for(harness)?;
        let is_agy = harness == HarnessKind::Acp && is_agy_command(&crate::config::acp_command().0);
        let workspace = prepare_workspace(
            &self.config.home,
            harness,
            &spec.cwd_key,
            &spec.thread_id,
            &spec.agent_prompt,
            &self.config.proxy_exe,
            &self.config.daemon_ipc,
            is_agy,
        )?;
        let mut sessions = self.sessions.lock().await;
        if let Some(existing) = sessions.get_mut(&spec.thread_id) {
            let harness_changed = existing.harness != harness;
            let process_outdated = existing
                .launched
                .as_ref()
                .is_some_and(|l| l.harness != harness || l.agent_prompt != spec.agent_prompt);
            // Flow sends `resumeSessionId: None` on Turn 1 and `Some(native_id)` on Turn 2
            // once `NativeBound` has bound `existing.session_id`; that confirms the same
            // live session and must NOT evict the warm process.
            let resume_changed = match spec.resume_session_id.as_deref() {
                Some(id) => {
                    id != existing.session_id
                        && Some(id) != existing.spec.resume_session_id.as_deref()
                }
                None => existing.spec.resume_session_id.is_some(),
            };
            existing.workspace = workspace;
            if (harness_changed || resume_changed || process_outdated)
                && matches!(existing.phase, SessionPhase::IdleWarm { .. })
            {
                evict_to_cold(existing);
            }
            if harness_changed {
                existing.harness = harness;
                existing.installation_id = installation_id;
            }
            existing.spec = spec;
            return Ok(());
        }
        let session_id = spec
            .resume_session_id
            .clone()
            .unwrap_or_else(|| format!("sess_{}", Uuid::new_v4()));
        sessions.insert(
            spec.thread_id.clone(),
            ThreadSession {
                spec,
                harness,
                installation_id,
                workspace,
                session_id,
                launched: None,
                machine: None,
                local_messages: Vec::new(),
                phase: SessionPhase::IdleCold,
                generation: 0,
            },
        );
        Ok(())
    }

    /// Spawns background timers for delta coalescer flushing and idle session eviction
    /// so they keep running even while the WebSocket is disconnected or backing off.
    pub fn spawn_housekeeping(
        self: &Arc<Self>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let mut flush_tick = tokio::time::interval(Duration::from_millis(25));
            flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut evict_tick = tokio::time::interval(Duration::from_secs(10));
            evict_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        if *shutdown.borrow() {
                            break;
                        }
                    }
                    _ = flush_tick.tick() => {
                        mgr.flush_due_deltas().await;
                    }
                    _ = evict_tick.tick() => {
                        mgr.evict_idle_sessions().await;
                    }
                }
            }
        })
    }

    /// Gracefully shuts down all warm and active sessions so holder/CLI processes are not orphaned.
    pub async fn shutdown_all(&self) {
        let mut mcp_syncs = Vec::new();
        {
            let mut sessions = self.sessions.lock().await;
            for (thread_id, session) in sessions.iter_mut() {
                let (prev, sync) = set_phase(session, SessionPhase::IdleCold);
                session.machine = None;
                mcp_syncs.push((thread_id.clone(), sync));
                match prev {
                    SessionPhase::IdleWarm { handle, .. } => {
                        let _ = handle.send_holder(HolderAction::Control(Control::CloseStdin));
                        session.local_messages.clear();
                        session.generation += 1;
                    }
                    SessionPhase::Working { handle, .. }
                    | SessionPhase::Unwinding { handle, .. } => {
                        handle.cancel_local();
                        let _ = handle.send_holder(HolderAction::Control(Control::Stop));
                        session.local_messages.clear();
                        session.generation += 1;
                    }
                    SessionPhase::IdleCold => {}
                }
            }
        }
        for (thread_id, sync) in mcp_syncs {
            self.apply_mcp_sync(&thread_id, sync).await;
        }
    }

    /// Starts a turn or queues it if a previous `session.cancel` is still unwinding.
    /// Never refuses with `turn_in_flight` during Stop unwind.
    pub async fn prompt(self: &Arc<Self>, req: PromptSpec) -> Result<()> {
        let thread_id = req.thread_id.clone();
        let (mcp_sync, local_launch) = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(&thread_id)
                .with_context(|| format!("session not opened for thread {thread_id}"))?;

            match &mut session.phase {
                SessionPhase::Unwinding { queued, .. } => {
                    *queued = Some(req);
                    return Ok(());
                }
                SessionPhase::Working { .. } => {
                    anyhow::bail!("turn already active for thread {thread_id}");
                }
                SessionPhase::IdleWarm { .. } | SessionPhase::IdleCold => {}
            }

            let (prev, mut sync) = set_phase(session, SessionPhase::IdleCold);
            let live = match prev {
                SessionPhase::IdleWarm { handle, .. } => Some(handle),
                _ => None,
            };
            let (turn_sync, launch) = self.begin_turn(session, req, live)?;
            sync.merge(turn_sync);
            (sync, launch)
        };
        self.apply_mcp_sync(&thread_id, mcp_sync).await;
        if let Some(launch) = local_launch {
            self.spawn_local_turn(launch);
        }
        Ok(())
    }

    /// Cancels an active turn by sending in-band `Intent::Interrupt` and transitioning to `Unwinding`.
    pub async fn cancel(self: &Arc<Self>, thread_id: &str, turn_id: &str) -> Result<()> {
        let (mcp_sync, unwind_generation) = {
            let mut sessions = self.sessions.lock().await;
            let Some(session) = sessions.get_mut(thread_id) else {
                return Ok(());
            };
            let working = matches!(
                &session.phase,
                SessionPhase::Working { turn_id: cur, .. } if cur == turn_id
            );
            if !working {
                return Ok(());
            }

            let (prev, mut sync) = set_phase(session, SessionPhase::IdleCold);
            let SessionPhase::Working {
                turn_id,
                handle,
                mut coalescer,
                ..
            } = prev
            else {
                unreachable!();
            };

            // Flush any buffered deltas immediately on cancel.
            let flushed = coalescer.flush();

            let settled_immediately = if matches!(handle, SessionHandle::Local(_)) {
                handle.cancel_local();
                false
            } else {
                let outputs = session
                    .machine
                    .as_mut()
                    .map(|m| {
                        m.step(Input::Intent(Intent::Interrupt {
                            id: IntentId(format!("cancel-{turn_id}")),
                        }))
                    })
                    .unwrap_or_default();

                let mut settled = false;
                for out in outputs {
                    match out {
                        Output::Holder(action) => {
                            let _ = handle.send_holder(action);
                        }
                        Output::Event(HarnessEvent::TurnEnded { .. }) => {
                            settled = true;
                        }
                        _ => {}
                    }
                }
                settled
            };

            let unwind_generation = if settled_immediately {
                sync.merge(self.enter_idle_warm(session, handle));
                None
            } else {
                let since = Instant::now();
                let generation = session.generation;
                let (_, unwind_sync) = set_phase(
                    session,
                    SessionPhase::Unwinding {
                        since,
                        queued: None,
                        handle,
                    },
                );
                sync.merge(unwind_sync);
                Some(generation)
            };
            {
                // Flow settles a stopped turn on its own and drops later events for it, so the
                // last delta goes out now and the turn's outbox is done.
                let mut outbox = self.outbox.lock().await;
                if let Some(ev) = flushed {
                    record_event(&mut outbox, thread_id, &turn_id, ev);
                }
                outbox.discard(std::slice::from_ref(&turn_id));
            }
            (sync, unwind_generation)
        };

        self.apply_mcp_sync(thread_id, mcp_sync).await;

        if let Some(generation) = unwind_generation {
            // Schedule unwind timeout watchdog (5 s default).
            let mgr = Arc::clone(self);
            let tid = thread_id.to_owned();
            let timeout = self.config.unwind_timeout;
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                mgr.check_unwind_timeout(&tid, generation).await;
            });
        }

        Ok(())
    }

    /// Kills a stuck unwinding holder after `unwind_timeout` and dispatches any queued prompt
    /// on a fresh process.
    pub async fn check_unwind_timeout(self: &Arc<Self>, thread_id: &str, expected_gen: u64) {
        let (mcp_sync, local_launch) = {
            let mut sessions = self.sessions.lock().await;
            let Some(session) = sessions.get_mut(thread_id) else {
                return;
            };
            if session.generation != expected_gen {
                return;
            }
            let timed_out = matches!(
                &session.phase,
                SessionPhase::Unwinding { since, .. } if since.elapsed() >= self.config.unwind_timeout
            );
            if !timed_out {
                return;
            }
            let (prev, mut sync) = set_phase(session, SessionPhase::IdleCold);
            let SessionPhase::Unwinding { queued, handle, .. } = prev else {
                return;
            };

            // Kill the stuck holder or cancel stuck local task.
            handle.cancel_local();
            let _ = handle.send_holder(HolderAction::Control(Control::Stop));
            session.machine = None;
            session.local_messages.clear();
            session.generation += 1;

            let mut local_launch = None;
            if let Some(req) = queued {
                let turn_id = req.turn_id.clone();
                match self.begin_turn(session, req, None) {
                    Ok((s, launch)) => {
                        sync.merge(s);
                        local_launch = launch;
                    }
                    Err(err) => {
                        let mut outbox = self.outbox.lock().await;
                        record_event(&mut outbox, thread_id, &turn_id, launch_failed(&err));
                    }
                }
            }
            (sync, local_launch)
        };
        self.apply_mcp_sync(thread_id, mcp_sync).await;
        if let Some(launch) = local_launch {
            self.spawn_local_turn(launch);
        }
    }

    /// Starts `req` on `live` when that process was launched with exactly what the turn needs,
    /// else closes it and launches a new one. The caller spawns a returned `LocalTurnLaunch`.
    fn begin_turn(
        self: &Arc<Self>,
        session: &mut ThreadSession,
        req: PromptSpec,
        live: Option<SessionHandle>,
    ) -> Result<(McpTurnSync, Option<LocalTurnLaunch>)> {
        let needed = LaunchKey {
            harness: session.harness,
            agent_prompt: session.spec.agent_prompt.clone(),
            model: req.model.clone(),
            effort: req.effort.clone(),
        };
        if let Some(handle @ SessionHandle::Process(_)) = &live
            && session.launched.as_ref() == Some(&needed)
        {
            let sync = start_turn(session, handle.clone(), req, false)?;
            return Ok((sync, None));
        }
        if let Some(handle) = live {
            let _ = handle.send_holder(HolderAction::Control(Control::CloseStdin));
        }
        if session.harness == HarnessKind::Local {
            session.machine = None;
            session.launched = None;
            let (sync, launch) = prepare_local_turn(session, req);
            return Ok((sync, Some(launch)));
        }
        session.local_messages.clear();
        // Flow leaves out `priorConversation` exactly when it sends `resumeSessionId`, so a
        // new process must resume whenever it was told to or the history is lost.
        let resume = session.spec.resume_session_id.clone();
        let process = self.spawn_for_session(session, resume, needed)?;
        let sync = start_turn(session, SessionHandle::Process(process), req, true)?;
        Ok((sync, None))
    }

    fn spawn_for_session(
        self: &Arc<Self>,
        session: &mut ThreadSession,
        resume_session_id: Option<String>,
        launch: LaunchKey,
    ) -> Result<ProcessHandle> {
        session.generation += 1;
        let generation = session.generation;
        // The machine tracks one CLI process; a stale one that saw its process close
        // stdin or exit would never write the next turn to the new process.
        session.machine = Some(make_machine(
            launch.harness,
            &session.spec.thread_id,
            &session.workspace.root,
            &launch.agent_prompt,
            resume_session_id.clone(),
            launch.model.clone(),
            launch.effort.clone(),
            &self.config.proxy_exe,
            &self.config.daemon_ipc,
        ));
        let (log_tx, mut log_rx) = mpsc::unbounded_channel();
        let handle = self.spawner.spawn(
            SpawnSpec {
                harness: launch.harness,
                thread_id: session.spec.thread_id.clone(),
                workspace: session.workspace.clone(),
                resume_session_id,
                model: launch.model.clone(),
                effort: launch.effort.clone(),
            },
            log_tx,
        )?;
        session.launched = Some(launch);

        let mgr = Arc::clone(self);
        let thread_id = session.spec.thread_id.clone();
        tokio::spawn(async move {
            let mut launch_error = None;
            while let Some(rec) = log_rx.recv().await {
                match rec {
                    Ok(rec) => mgr.on_log_record(&thread_id, generation, rec).await,
                    Err(err) => launch_error = Some(err),
                }
            }
            mgr.on_log_closed(&thread_id, generation, launch_error)
                .await;
        });

        Ok(handle)
    }

    fn enter_idle_warm(&self, session: &mut ThreadSession, handle: SessionHandle) -> McpTurnSync {
        let warm_until = Utc::now()
            + chrono::Duration::from_std(self.config.warm_ttl)
                .unwrap_or_else(|_| chrono::Duration::seconds(300));
        let (_, sync) = set_phase(
            session,
            SessionPhase::IdleWarm {
                warm_until,
                last_active: Instant::now(),
                handle,
            },
        );
        sync
    }

    async fn resolve_local_model_endpoint(
        &self,
        requested: Option<&str>,
    ) -> Result<(String, String)> {
        {
            let cache = self.local_model_endpoints.lock().await;
            if let Some(m) = requested
                && let Some(ep) = cache.get(m)
            {
                return Ok((m.to_owned(), ep.clone()));
            }
            if requested.is_none()
                && let Some((m, ep)) = cache.iter().next()
            {
                return Ok((m.clone(), ep.clone()));
            }
        }

        let endpoints = crate::config::local_endpoints(&self.config.home);
        let discovered =
            local_llm::discover_local_models(&endpoints, local_llm::DEFAULT_DISCOVERY_TIMEOUT)
                .await;
        if !discovered.model_endpoints.is_empty() {
            let mut cache = self.local_model_endpoints.lock().await;
            for (m, ep) in &discovered.model_endpoints {
                cache.insert(m.clone(), ep.clone());
            }
        }

        let cache = self.local_model_endpoints.lock().await;
        if let Some(m) = requested {
            if let Some(ep) = cache.get(m) {
                return Ok((m.to_owned(), ep.clone()));
            }
            if let Some(first_ep) = endpoints
                .iter()
                .find_map(|e| local_llm::normalize_endpoint(e))
            {
                return Ok((m.to_owned(), first_ep));
            }
            anyhow::bail!("no local model endpoint available for model {m:?}");
        }
        if let Some((m, ep)) = cache.iter().next() {
            return Ok((m.clone(), ep.clone()));
        }
        anyhow::bail!("no local open-weight models discovered on configured endpoints")
    }

    fn spawn_local_turn(self: &Arc<Self>, launch: LocalTurnLaunch) {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let resolved = mgr
                .resolve_local_model_endpoint(launch.model.as_deref())
                .await;
            let (model, endpoint) = match resolved {
                Ok(pair) => pair,
                Err(err) => {
                    mgr.on_local_turn_finished(
                        &launch.thread_id,
                        launch.generation,
                        LocalTurnResult {
                            outcome: LocalTurnOutcome::Error(format!("{err:#}")),
                            messages: launch.messages,
                            accumulated_text: String::new(),
                            usage: RunnerUsage::default(),
                            model: launch.model.unwrap_or_else(|| "local".into()),
                        },
                    )
                    .await;
                    return;
                }
            };

            let mgr_emit = Arc::clone(&mgr);
            let tid_emit = launch.thread_id.clone();
            let gen_emit = launch.generation;
            let result = local_llm::run_local_turn(
                &endpoint,
                &model,
                &launch.thread_id,
                launch.messages,
                mgr.mcp_router.clone(),
                launch.cancel_rx,
                move |ev| {
                    let mgr_cb = Arc::clone(&mgr_emit);
                    let tid_cb = tid_emit.clone();
                    async move {
                        mgr_cb.on_local_runtime_event(&tid_cb, gen_emit, ev).await;
                    }
                },
            )
            .await;

            mgr.on_local_turn_finished(&launch.thread_id, launch.generation, result)
                .await;
        });
    }

    async fn on_local_runtime_event(
        &self,
        thread_id: &str,
        generation: u64,
        ev: RunnerRuntimeEvent,
    ) {
        let mut sessions = self.sessions.lock().await;
        let Some(session) = sessions.get_mut(thread_id) else {
            return;
        };
        if session.generation != generation {
            return;
        }
        let SessionPhase::Working {
            turn_id, coalescer, ..
        } = &mut session.phase
        else {
            return;
        };
        let tid = turn_id.clone();
        let ready = coalescer.push(ev, Instant::now());
        if !ready.is_empty() {
            let mut outbox = self.outbox.lock().await;
            for item in ready {
                record_event(&mut outbox, thread_id, &tid, item);
            }
        }
    }

    async fn on_local_turn_finished(
        self: &Arc<Self>,
        thread_id: &str,
        generation: u64,
        result: LocalTurnResult,
    ) {
        let mut mcp_sync = McpTurnSync::None;
        let mut should_evict_idle = false;
        let mut next_launch: Option<LocalTurnLaunch> = None;

        {
            let mut sessions = self.sessions.lock().await;
            let Some(session) = sessions.get_mut(thread_id) else {
                return;
            };
            if session.generation != generation {
                return;
            }

            let mut to_emit: Vec<(String, RunnerRuntimeEvent)> = Vec::new();
            let (prev, sync) = set_phase(session, SessionPhase::IdleCold);
            mcp_sync.merge(sync);

            match prev {
                SessionPhase::Working {
                    turn_id,
                    mut coalescer,
                    ..
                } => {
                    if let Some(flushed) = coalescer.flush() {
                        to_emit.push((turn_id.clone(), flushed));
                    }
                    match result.outcome {
                        LocalTurnOutcome::Completed => {
                            session.local_messages = result.messages;
                            to_emit.push((
                                turn_id.clone(),
                                build_response_completed(
                                    HarnessKind::Local,
                                    &result.model,
                                    &result.accumulated_text,
                                    result.usage,
                                ),
                            ));
                            for ev in turn_terminal_events(
                                TurnTerminalOutcome::Ok,
                                HarnessKind::Local,
                                &turn_id,
                                &session.session_id,
                                &self.config.machine_id,
                                &session.installation_id,
                            ) {
                                to_emit.push((turn_id.clone(), ev));
                            }
                            mcp_sync
                                .merge(self.enter_idle_warm(session, SessionHandle::Local(None)));
                            should_evict_idle = true;
                        }
                        LocalTurnOutcome::Cancelled => {
                            for ev in turn_terminal_events(
                                TurnTerminalOutcome::Cancelled,
                                HarnessKind::Local,
                                &turn_id,
                                &session.session_id,
                                &self.config.machine_id,
                                &session.installation_id,
                            ) {
                                to_emit.push((turn_id.clone(), ev));
                            }
                            mcp_sync
                                .merge(self.enter_idle_warm(session, SessionHandle::Local(None)));
                            should_evict_idle = true;
                        }
                        LocalTurnOutcome::Error(message) => {
                            session.local_messages.clear();
                            for ev in turn_terminal_events(
                                TurnTerminalOutcome::Error {
                                    code: "local_llm_error",
                                    message,
                                },
                                HarnessKind::Local,
                                &turn_id,
                                &session.session_id,
                                &self.config.machine_id,
                                &session.installation_id,
                            ) {
                                to_emit.push((turn_id.clone(), ev));
                            }
                        }
                    }
                }
                SessionPhase::Unwinding { queued, handle, .. } => {
                    if let Some(req) = queued {
                        let turn_id = req.turn_id.clone();
                        match self.begin_turn(session, req, Some(handle)) {
                            Ok((s, launch)) => {
                                mcp_sync.merge(s);
                                next_launch = launch;
                            }
                            Err(err) => to_emit.push((turn_id, launch_failed(&err))),
                        }
                    } else {
                        mcp_sync.merge(self.enter_idle_warm(session, SessionHandle::Local(None)));
                        should_evict_idle = true;
                    }
                }
                SessionPhase::IdleWarm { .. } | SessionPhase::IdleCold => {}
            }

            if !to_emit.is_empty() {
                let mut outbox = self.outbox.lock().await;
                for (tid, ev) in to_emit {
                    record_event(&mut outbox, thread_id, &tid, ev);
                }
            }
        }

        self.apply_mcp_sync(thread_id, mcp_sync).await;
        if let Some(launch) = next_launch {
            self.spawn_local_turn(launch);
        }
        if should_evict_idle {
            self.evict_idle_sessions().await;
        }
    }

    async fn apply_mcp_sync(&self, thread_id: &str, sync: McpTurnSync) {
        match sync {
            McpTurnSync::None => {}
            McpTurnSync::Set(turn_id) => {
                self.mcp_router.set_active_turn(thread_id, &turn_id).await;
            }
            McpTurnSync::Clear(turn_id) => {
                self.mcp_router
                    .clear_active_turn(thread_id, turn_id.as_deref())
                    .await;
            }
        }
    }

    async fn on_log_record(self: &Arc<Self>, thread_id: &str, generation: u64, record: LogRecord) {
        let mut to_emit: Vec<(String, RunnerRuntimeEvent)> = Vec::new();
        let mut mcp_sync = McpTurnSync::None;
        let mut should_evict_idle = false;
        let mut discovered_models: Option<(&'static str, DiscoveredHarnessModels)> = None;
        let mut next_launch: Option<LocalTurnLaunch> = None;

        {
            let mut sessions = self.sessions.lock().await;
            let Some(session) = sessions.get_mut(thread_id) else {
                return;
            };
            if session.generation != generation {
                return;
            }

            let Some(machine) = session.machine.as_mut() else {
                return;
            };
            let outputs = machine.step(Input::Log(record));
            // An exit reports `TurnEnded` before `HarnessExited`.
            let process_gone = machine.exited();

            let now = Instant::now();
            for out in outputs {
                // A queued turn moved to a new process; the rest is about the old one.
                if session.generation != generation {
                    break;
                }
                match out {
                    Output::Holder(action) => match &session.phase {
                        SessionPhase::Working { handle, .. }
                        | SessionPhase::Unwinding { handle, .. }
                        | SessionPhase::IdleWarm { handle, .. } => {
                            let _ = handle.send_holder(action);
                        }
                        SessionPhase::IdleCold => {}
                    },
                    Output::Intent { .. } => {}
                    Output::Event(ev) => {
                        if let HarnessEvent::NativeBound { ref native_id } = ev {
                            session.session_id = native_id.clone();
                        }
                        if session.harness == HarnessKind::Acp
                            && let HarnessEvent::ModelsDiscovered {
                                ref models,
                                ref model_names,
                            } = ev
                            && !models.is_empty()
                        {
                            discovered_models = Some((
                                session.harness.as_str(),
                                DiscoveredHarnessModels {
                                    models: models.clone(),
                                    model_names: model_names.clone(),
                                },
                            ));
                        }

                        match &mut session.phase {
                            SessionPhase::Working {
                                turn_id,
                                model,
                                coalescer,
                                accumulated_text,
                                ..
                            } => {
                                let tid = turn_id.clone();
                                if let HarnessEvent::Stream {
                                    kind: StreamKind::Text,
                                    ref text,
                                } = ev
                                {
                                    accumulated_text.push_str(text);
                                }
                                let mapped = map_harness_event(
                                    &ev,
                                    session.harness,
                                    &tid,
                                    &session.session_id,
                                    &self.config.machine_id,
                                    &session.installation_id,
                                    model.as_deref().unwrap_or(session.harness.as_str()),
                                    accumulated_text,
                                );
                                for runtime_ev in mapped {
                                    for ready in coalescer.push(runtime_ev, now) {
                                        to_emit.push((tid.clone(), ready));
                                    }
                                }
                                if matches!(
                                    ev,
                                    HarnessEvent::TurnEnded { .. }
                                        | HarnessEvent::HarnessExited { .. }
                                ) {
                                    if let Some(flushed) = coalescer.flush() {
                                        to_emit.push((tid.clone(), flushed));
                                    }
                                    let (old, sync) = set_phase(session, SessionPhase::IdleCold);
                                    mcp_sync.merge(sync);
                                    if let SessionPhase::Working { handle, .. } = old {
                                        let exited =
                                            matches!(ev, HarnessEvent::HarnessExited { .. });
                                        let errored = matches!(
                                            ev,
                                            HarnessEvent::TurnEnded {
                                                outcome: TurnOutcome::Error,
                                                ..
                                            }
                                        );
                                        if exited || errored {
                                            if !exited {
                                                let _ = handle.send_holder(HolderAction::Control(
                                                    Control::CloseStdin,
                                                ));
                                            }
                                            session.machine = None;
                                        } else {
                                            mcp_sync.merge(self.enter_idle_warm(session, handle));
                                            should_evict_idle = true;
                                        }
                                    }
                                }
                            }
                            SessionPhase::Unwinding { .. } => {
                                if matches!(
                                    ev,
                                    HarnessEvent::TurnEnded { .. }
                                        | HarnessEvent::HarnessExited { .. }
                                ) {
                                    let exited = matches!(ev, HarnessEvent::HarnessExited { .. });
                                    let errored = matches!(
                                        ev,
                                        HarnessEvent::TurnEnded {
                                            outcome: TurnOutcome::Error,
                                            ..
                                        }
                                    );
                                    let (old, sync) = set_phase(session, SessionPhase::IdleCold);
                                    mcp_sync.merge(sync);
                                    if let SessionPhase::Unwinding { queued, handle, .. } = old {
                                        if let Some(req) = queued {
                                            let turn_id = req.turn_id.clone();
                                            let live = if !process_gone && !errored {
                                                Some(handle)
                                            } else {
                                                if !process_gone && !exited {
                                                    let _ = handle.send_holder(
                                                        HolderAction::Control(Control::CloseStdin),
                                                    );
                                                }
                                                session.machine = None;
                                                None
                                            };
                                            match self.begin_turn(session, req, live) {
                                                Ok((s, launch)) => {
                                                    mcp_sync.merge(s);
                                                    next_launch = launch;
                                                }
                                                Err(err) => {
                                                    to_emit.push((turn_id, launch_failed(&err)));
                                                }
                                            }
                                        } else if exited || errored {
                                            if !exited {
                                                let _ = handle.send_holder(HolderAction::Control(
                                                    Control::CloseStdin,
                                                ));
                                            }
                                            session.machine = None;
                                        } else {
                                            mcp_sync.merge(self.enter_idle_warm(session, handle));
                                            should_evict_idle = true;
                                        }
                                    }
                                }
                            }
                            SessionPhase::IdleWarm { .. } => {
                                if matches!(ev, HarnessEvent::HarnessExited { .. }) {
                                    let (_, sync) = set_phase(session, SessionPhase::IdleCold);
                                    mcp_sync.merge(sync);
                                    session.machine = None;
                                }
                            }
                            SessionPhase::IdleCold => {}
                        }
                    }
                }
            }

            let mut outbox = self.outbox.lock().await;
            for (tid, ev) in to_emit {
                record_event(&mut outbox, thread_id, &tid, ev);
            }
        }

        self.apply_mcp_sync(thread_id, mcp_sync).await;
        if let Some(launch) = next_launch {
            self.spawn_local_turn(launch);
        }
        if let Some((harness, discovered)) = discovered_models {
            let store = self.model_discovery.lock().unwrap().clone();
            if let Some(store) = store {
                store.record_live_models(harness, discovered).await;
            }
        }
        if should_evict_idle {
            self.evict_idle_sessions().await;
        }
    }

    /// Settles a session whose holder log stream ended without the CLI's exit record
    /// (`launch_error`: it never started; otherwise the holder died or its log became
    /// unreadable). Without this the turn would stay `Working` forever and every later
    /// prompt would be refused.
    async fn on_log_closed(
        self: &Arc<Self>,
        thread_id: &str,
        generation: u64,
        launch_error: Option<anyhow::Error>,
    ) {
        let mut next_launch = None;
        let mcp_sync = {
            let mut sessions = self.sessions.lock().await;
            let Some(session) = sessions.get_mut(thread_id) else {
                return;
            };
            if session.generation != generation {
                return;
            }
            let mut to_emit: Vec<(String, RunnerRuntimeEvent)> = Vec::new();
            let (prev, mut sync) = set_phase(session, SessionPhase::IdleCold);
            session.machine = None;
            match prev {
                SessionPhase::Working {
                    turn_id,
                    mut coalescer,
                    ..
                } => {
                    if let Some(flushed) = coalescer.flush() {
                        to_emit.push((turn_id.clone(), flushed));
                    }
                    let ended = match &launch_error {
                        Some(err) => launch_failed(err),
                        None => RunnerRuntimeEvent::RunEnded {
                            status: RunEndedStatus::Error,
                            finish_reason: Some("error".into()),
                            error: Some(RunnerErrorDetail {
                                code: "crashed".into(),
                                message: "CLI process stopped without reporting an exit".into(),
                            }),
                        },
                    };
                    to_emit.push((turn_id, ended));
                }
                SessionPhase::Unwinding {
                    queued: Some(req), ..
                } => {
                    let turn_id = req.turn_id.clone();
                    match self.begin_turn(session, req, None) {
                        Ok((s, launch)) => {
                            sync.merge(s);
                            next_launch = launch;
                        }
                        Err(err) => to_emit.push((turn_id, launch_failed(&err))),
                    }
                }
                SessionPhase::Unwinding { queued: None, .. }
                | SessionPhase::IdleWarm { .. }
                | SessionPhase::IdleCold => {}
            }
            let mut outbox = self.outbox.lock().await;
            for (tid, ev) in to_emit {
                record_event(&mut outbox, thread_id, &tid, ev);
            }
            sync
        };
        self.apply_mcp_sync(thread_id, mcp_sync).await;
        if let Some(launch) = next_launch {
            self.spawn_local_turn(launch);
        }
    }

    /// Flushes any due 75 ms delta coalescers across working sessions.
    pub async fn flush_due_deltas(&self) {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().await;
        let mut outbox = self.outbox.lock().await;
        for (thread_id, session) in sessions.iter_mut() {
            if let SessionPhase::Working {
                turn_id, coalescer, ..
            } = &mut session.phase
                && let Some(ev) = coalescer.flush_if_due(now)
            {
                record_event(&mut outbox, thread_id, turn_id, ev);
            }
        }
    }

    /// Stops local turns Flow has already settled (`hello.ack.terminalTurnIds`, e.g. past the
    /// reconnect grace window), so the thread can take its next prompt.
    pub async fn abandon_turns(self: &Arc<Self>, turn_ids: &[String]) {
        let working: Vec<(String, String)> = {
            let sessions = self.sessions.lock().await;
            sessions
                .iter()
                .filter_map(|(thread_id, s)| match &s.phase {
                    SessionPhase::Working { turn_id, .. } if turn_ids.contains(turn_id) => {
                        Some((thread_id.clone(), turn_id.clone()))
                    }
                    _ => None,
                })
                .collect()
        };
        for (thread_id, turn_id) in working {
            let _ = self.cancel(&thread_id, &turn_id).await;
        }
    }

    /// Evicts expired `IdleWarm` sessions and enforces `warm_idle_cap` (evicting oldest first).
    pub async fn evict_idle_sessions(&self) {
        let now = Utc::now();
        let mut sessions = self.sessions.lock().await;

        // 1. Evict TTL-expired idle sessions.
        for session in sessions.values_mut() {
            let expired = matches!(
                &session.phase,
                SessionPhase::IdleWarm { warm_until, .. } if now >= *warm_until
            );
            if expired {
                evict_to_cold(session);
            }
        }

        // 2. Enforce warm_idle_cap by evicting oldest `last_active`.
        let mut warm: Vec<(String, Instant)> = sessions
            .iter()
            .filter_map(|(tid, s)| match &s.phase {
                SessionPhase::IdleWarm { last_active, .. } => Some((tid.clone(), *last_active)),
                _ => None,
            })
            .collect();
        if warm.len() > self.config.warm_idle_cap {
            warm.sort_by_key(|(_, ts)| *ts);
            let excess = warm.len() - self.config.warm_idle_cap;
            for (tid, _) in warm.into_iter().take(excess) {
                if let Some(session) = sessions.get_mut(&tid) {
                    evict_to_cold(session);
                }
            }
        }
    }

    pub async fn warm_sessions(&self) -> Vec<WarmSessionInfo> {
        let sessions = self.sessions.lock().await;
        sessions.values().map(session_warm_info).collect()
    }

    pub async fn warm_sessions_by_harness(&self) -> BTreeMap<String, Vec<WarmSessionInfo>> {
        let sessions = self.sessions.lock().await;
        let mut by_harness: BTreeMap<String, Vec<WarmSessionInfo>> = BTreeMap::new();
        for s in sessions.values() {
            let key = s.harness.as_str().to_owned();
            by_harness
                .entry(key)
                .or_default()
                .push(session_warm_info(s));
        }
        by_harness
    }

    /// Working turns plus every turn the outbox still holds (one that ended while
    /// disconnected or before a restart), so `register` lets Flow claim each tail.
    pub async fn active_turns(&self) -> Vec<ActiveTurnRef> {
        let sessions = self.sessions.lock().await;
        let outbox = self.outbox.lock().await;
        let mut turns = outbox.turns();
        for s in sessions.values() {
            if let SessionPhase::Working { turn_id, .. } = &s.phase
                && !turns.iter().any(|t| &t.turn_id == turn_id)
            {
                turns.push(ActiveTurnRef {
                    thread_id: s.spec.thread_id.clone(),
                    turn_id: turn_id.clone(),
                    last_seq: 0,
                });
            }
        }
        turns
    }

    /// Returns `true` when any session is working or unwinding (including queued prompts),
    /// or when the outbox still has unacked turns.
    pub async fn has_active_or_queued_turns(&self) -> bool {
        let sessions = self.sessions.lock().await;
        if sessions.values().any(|s| {
            matches!(
                s.phase,
                SessionPhase::Working { .. } | SessionPhase::Unwinding { .. }
            )
        }) {
            return true;
        }
        let outbox = self.outbox.lock().await;
        !outbox.turns().is_empty()
    }
}

enum McpTurnSync {
    None,
    Set(String),
    Clear(Option<String>),
}

impl McpTurnSync {
    fn merge(&mut self, next: Self) {
        if !matches!(next, Self::None) {
            *self = next;
        }
    }
}

/// Centralizes every `SessionPhase` transition so `McpRouter`'s active turn
/// stays derived from the phase instead of hand-synced at each call site.
fn set_phase(session: &mut ThreadSession, next: SessionPhase) -> (SessionPhase, McpTurnSync) {
    let next_turn = match &next {
        SessionPhase::Working { turn_id, .. } => Some(turn_id.clone()),
        _ => None,
    };
    let prev = std::mem::replace(&mut session.phase, next);
    let sync = if let Some(tid) = next_turn {
        McpTurnSync::Set(tid)
    } else if let SessionPhase::Working { ref turn_id, .. } = prev {
        McpTurnSync::Clear(Some(turn_id.clone()))
    } else {
        McpTurnSync::None
    };
    (prev, sync)
}

fn prepare_local_turn(
    session: &mut ThreadSession,
    req: PromptSpec,
) -> (McpTurnSync, LocalTurnLaunch) {
    // Build the turn's message snapshot without mutating `session.local_messages` so a
    // cancelled or errored turn never leaves an orphaned `user` message in history.
    let is_cold = session.local_messages.is_empty();
    let mut messages_snapshot = Vec::new();
    if !session.spec.agent_prompt.trim().is_empty() {
        messages_snapshot.push(ChatMessage::system(session.spec.agent_prompt.clone()));
    }
    messages_snapshot.extend(
        session
            .local_messages
            .iter()
            .filter(|m| m.role != "system")
            .cloned(),
    );
    let prompt_text = build_prompt_text(&req.prompt, req.prior_conversation.as_deref(), is_cold);
    messages_snapshot.push(ChatMessage::user(prompt_text));

    session.generation += 1;
    let generation = session.generation;

    let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let (_, sync) = set_phase(
        session,
        SessionPhase::Working {
            turn_id: req.turn_id,
            model: req.model.clone(),
            handle: SessionHandle::Local(Some(cancel_tx)),
            coalescer: DeltaCoalescer::default(),
            accumulated_text: String::new(),
        },
    );

    (
        sync,
        LocalTurnLaunch {
            thread_id: session.spec.thread_id.clone(),
            generation,
            model: req.model,
            messages: messages_snapshot,
            cancel_rx,
        },
    )
}

fn start_turn(
    session: &mut ThreadSession,
    handle: SessionHandle,
    req: PromptSpec,
    is_cold: bool,
) -> Result<McpTurnSync> {
    let text = build_prompt_text(&req.prompt, req.prior_conversation.as_deref(), is_cold);
    let intent = Intent::SendTurn {
        id: IntentId(req.turn_id.clone()),
        text,
    };
    let outputs = session
        .machine
        .as_mut()
        .context("session machine not initialized")?
        .step(Input::Intent(intent));

    for out in outputs {
        if let Output::Holder(action) = out {
            handle.send_holder(action)?;
        }
    }

    let (_, sync) = set_phase(
        session,
        SessionPhase::Working {
            turn_id: req.turn_id,
            model: req.model,
            handle,
            coalescer: DeltaCoalescer::default(),
            accumulated_text: String::new(),
        },
    );
    Ok(sync)
}

fn evict_to_cold(session: &mut ThreadSession) {
    let (prev, _) = set_phase(session, SessionPhase::IdleCold);
    if let SessionPhase::IdleWarm { handle, .. } = prev {
        let _ = handle.send_holder(HolderAction::Control(Control::CloseStdin));
    }
    session.machine = None;
    session.local_messages.clear();
}

fn record_event(
    outbox: &mut TurnOutbox,
    thread_id: &str,
    turn_id: &str,
    event: RunnerRuntimeEvent,
) {
    if let Err(err) = outbox.append(thread_id, turn_id, event) {
        eprintln!("meridian-flow: failed to record event for turn {turn_id}: {err:#}");
    }
}

fn launch_failed(err: &anyhow::Error) -> RunnerRuntimeEvent {
    RunnerRuntimeEvent::RunEnded {
        status: RunEndedStatus::Error,
        finish_reason: Some("error".into()),
        error: Some(RunnerErrorDetail {
            code: "launch_failed".into(),
            message: format!("{err:#}"),
        }),
    }
}

fn build_prompt_text(
    prompt: &str,
    prior_conversation: Option<&str>,
    include_prior: bool,
) -> String {
    if include_prior
        && let Some(prior) = prior_conversation
        && !prior.is_empty()
    {
        return format!("{prior}\n\n{prompt}");
    }
    prompt.to_owned()
}

fn session_warm_info(s: &ThreadSession) -> WarmSessionInfo {
    let installation_id = Some(s.installation_id.clone());
    match &s.phase {
        SessionPhase::Working { .. } | SessionPhase::Unwinding { .. } => WarmSessionInfo {
            thread_id: s.spec.thread_id.clone(),
            session_id: s.session_id.clone(),
            state: WarmSessionState::Working,
            warm_until: None,
            installation_id,
        },
        SessionPhase::IdleWarm { warm_until, .. } => WarmSessionInfo {
            thread_id: s.spec.thread_id.clone(),
            session_id: s.session_id.clone(),
            state: WarmSessionState::IdleWarm,
            warm_until: Some(warm_until.to_rfc3339()),
            installation_id,
        },
        SessionPhase::IdleCold => WarmSessionInfo {
            thread_id: s.spec.thread_id.clone(),
            session_id: s.session_id.clone(),
            state: WarmSessionState::IdleCold,
            warm_until: None,
            installation_id,
        },
    }
}

enum TurnTerminalOutcome {
    Ok,
    Cancelled,
    Error { code: &'static str, message: String },
}

fn build_response_completed(
    harness: HarnessKind,
    model: &str,
    accumulated_text: &str,
    usage: RunnerUsage,
) -> RunnerRuntimeEvent {
    RunnerRuntimeEvent::ResponseCompleted {
        response: RunnerGenerateResult {
            content: if accumulated_text.is_empty() {
                vec![]
            } else {
                vec![RunnerContentPart::Text {
                    text: accumulated_text.to_owned(),
                }]
            },
            tool_calls: vec![],
            finish_reason: Some(FinishReason::EndTurn),
            usage,
            model: model.to_owned(),
            provider: match harness {
                HarnessKind::Claude => "anthropic".into(),
                HarnessKind::Acp => "acp".into(),
                HarnessKind::Codex => "openai".into(),
                HarnessKind::OpenCode => "opencode".into(),
                HarnessKind::Local => "local".into(),
            },
        },
    }
}

fn turn_terminal_events(
    outcome: TurnTerminalOutcome,
    harness: HarnessKind,
    turn_id: &str,
    session_id: &str,
    machine_id: &str,
    installation_id: &str,
) -> Vec<RunnerRuntimeEvent> {
    let harness_str = harness.as_str();
    match outcome {
        TurnTerminalOutcome::Ok => vec![
            RunnerRuntimeEvent::TurnCompleted {
                turn_id: turn_id.to_owned(),
                runner_kind: harness_str.to_owned(),
                external_session_ref: Some(ExternalSessionRef {
                    harness: harness_str.to_owned(),
                    session_id: session_id.to_owned(),
                    through_turn_id: turn_id.to_owned(),
                    machine_id: Some(machine_id.to_owned()),
                    installation_id: Some(installation_id.to_owned()),
                }),
            },
            RunnerRuntimeEvent::RunEnded {
                status: RunEndedStatus::Ok,
                finish_reason: Some("end_turn".into()),
                error: None,
            },
        ],
        TurnTerminalOutcome::Cancelled => vec![RunnerRuntimeEvent::RunEnded {
            status: RunEndedStatus::Cancelled,
            finish_reason: None,
            error: None,
        }],
        TurnTerminalOutcome::Error { code, message } => vec![RunnerRuntimeEvent::RunEnded {
            status: RunEndedStatus::Error,
            finish_reason: Some("error".into()),
            error: Some(RunnerErrorDetail {
                code: code.into(),
                message,
            }),
        }],
    }
}

#[allow(clippy::too_many_arguments)]
pub fn map_harness_event(
    event: &HarnessEvent,
    harness: HarnessKind,
    turn_id: &str,
    session_id: &str,
    machine_id: &str,
    installation_id: &str,
    model: &str,
    accumulated_text: &str,
) -> Vec<RunnerRuntimeEvent> {
    match event {
        HarnessEvent::Phase { phase } => vec![RunnerRuntimeEvent::Phase {
            phase: match phase {
                Phase::Generating => RunnerPhase::Generating,
                Phase::Waiting => RunnerPhase::Waiting,
                Phase::Compacting => RunnerPhase::Compacting,
            },
        }],
        HarnessEvent::Stream { kind, text } => vec![RunnerRuntimeEvent::Stream {
            event: match kind {
                StreamKind::Text => RunnerStreamEvent::TextDelta {
                    text: text.clone(),
                    part_index: None,
                },
                StreamKind::Reasoning => RunnerStreamEvent::ReasoningDelta {
                    text: text.clone(),
                    part_index: None,
                },
            },
        }],
        HarnessEvent::ResponseCompleted { usage } => vec![build_response_completed(
            harness,
            model,
            accumulated_text,
            RunnerUsage {
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                reasoning_tokens: None,
                cache_read_tokens: Some(usage.cache_read_input_tokens),
                cache_write_tokens: Some(usage.cache_creation_input_tokens),
                cache_write_long_tokens: None,
            },
        )],
        HarnessEvent::TurnEnded {
            outcome, reason, ..
        } => {
            let terminal = match outcome {
                TurnOutcome::Ok => TurnTerminalOutcome::Ok,
                TurnOutcome::Interrupted => TurnTerminalOutcome::Cancelled,
                TurnOutcome::Error => TurnTerminalOutcome::Error {
                    code: "harness_error",
                    message: reason.clone().unwrap_or_else(|| "turn failed".into()),
                },
            };
            turn_terminal_events(
                terminal,
                harness,
                turn_id,
                session_id,
                machine_id,
                installation_id,
            )
        }
        HarnessEvent::HarnessExited { exit } => vec![RunnerRuntimeEvent::RunEnded {
            status: RunEndedStatus::Error,
            finish_reason: Some("error".into()),
            error: Some(RunnerErrorDetail {
                code: "crashed".into(),
                message: format!(
                    "CLI exited unexpectedly (code={:?}, signal={:?})",
                    exit.code, exit.signal
                ),
            }),
        }],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoopSpawner;

    impl ProcessSpawner for NoopSpawner {
        fn spawn(&self, _spec: SpawnSpec, _log_tx: LogSender) -> Result<ProcessHandle> {
            anyhow::bail!("unexpected spawn in local white-box test")
        }
    }

    #[tokio::test]
    async fn local_prompt_change_replaces_the_system_message_and_keeps_history() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::new(
            SessionConfig {
                home: dir.path().to_path_buf(),
                machine_id: "mach_1".into(),
                proxy_exe: PathBuf::from("meridian-flow"),
                daemon_ipc: "/tmp/test.sock".into(),
                unwind_timeout: DEFAULT_UNWIND_TIMEOUT,
                warm_ttl: DEFAULT_WARM_TTL,
                warm_idle_cap: 4,
            },
            Arc::new(NoopSpawner),
            Arc::new(Mutex::new(
                TurnOutbox::open(dir.path().join("outbox")).unwrap(),
            )),
            McpRouter::new(),
        );
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr".into(),
            harness: "local".into(),
            cwd_key: "novel/thr".into(),
            agent_prompt: "v1".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();
        let session_id = {
            let mut sessions = mgr.sessions.lock().await;
            let session = sessions.get_mut("thr").unwrap();
            session.local_messages = vec![
                ChatMessage::system("v1"),
                ChatMessage::user("My hero is called Ilse."),
            ];
            mgr.enter_idle_warm(session, SessionHandle::Local(None));
            session.session_id.clone()
        };

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr".into(),
            harness: "local".into(),
            cwd_key: "novel/thr".into(),
            agent_prompt: "v2".into(),
            resume_session_id: Some(session_id),
        })
        .await
        .unwrap();
        let mut sessions = mgr.sessions.lock().await;
        let (_, launch) = prepare_local_turn(
            sessions.get_mut("thr").unwrap(),
            PromptSpec {
                thread_id: "thr".into(),
                turn_id: "t2".into(),
                prompt: "prompt t2".into(),
                prior_conversation: None,
                model: None,
                effort: None,
            },
        );
        let sent: Vec<_> = launch
            .messages
            .iter()
            .map(|m| (m.role.as_str(), m.content.as_deref().unwrap()))
            .collect();
        assert_eq!(
            sent,
            [
                ("system", "v2"),
                ("user", "My hero is called Ilse."),
                ("user", "prompt t2"),
            ]
        );
    }
}
