//! Per-thread CLI session manager: holder lifecycle, `meridian_harness::claude::Machine`,
//! Stop unwind queue, warm-idle eviction, and `HarnessEvent` -> `RunnerRuntimeEvent` mapping.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use meridian_harness::{
    Control, HarnessEvent, HolderAction, Input, Intent, IntentId, LaunchRequest, LogRecord,
    NativeSession, Output, PermissionMode, Phase, PromptCache, StdioMachine as _, StreamKind,
    TurnOutcome, claude,
};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

use crate::{
    mcp_proxy::McpRouter,
    outbox::{DeltaCoalescer, TurnOutbox},
    protocol::{
        ActiveTurnRef, ExternalSessionRef, FinishReason, RunEndedStatus, RunnerContentPart,
        RunnerErrorDetail, RunnerGenerateResult, RunnerPhase, RunnerRuntimeEvent,
        RunnerStreamEvent, RunnerUsage, SkillBundle, WarmSessionInfo, WarmSessionState,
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
    pub installation_id: String,
    pub proxy_exe: PathBuf,
    pub daemon_ipc: String,
    pub holder_bin: PathBuf,
    pub unwind_timeout: Duration,
    pub warm_ttl: Duration,
    pub warm_idle_cap: usize,
}

#[derive(Debug, Clone)]
pub struct OpenSessionSpec {
    pub thread_id: String,
    pub space_slug: String,
    pub harness: String,
    pub cwd_key: String,
    pub agent_prompt: String,
    pub skills: Vec<SkillBundle>,
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PromptSpec {
    pub thread_id: String,
    pub turn_id: String,
    pub execution_id: String,
    pub prompt: String,
    pub prior_conversation: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// Handle to one live CLI process (backed by `meridian-hold-client` in production,
/// or a mock in unit tests).
#[derive(Clone)]
pub struct ProcessHandle {
    pub action_tx: mpsc::UnboundedSender<HolderAction>,
}

impl ProcessHandle {
    pub fn send(&self, action: HolderAction) -> Result<()> {
        self.action_tx
            .send(action)
            .map_err(|_| anyhow!("holder process channel closed"))
    }
}

#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub thread_id: String,
    pub workspace: PreparedWorkspace,
    pub resume_session_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// Abstraction over launching a held CLI process so tests can drive synthetic holder logs.
pub trait ProcessSpawner: Send + Sync {
    fn spawn(
        &self,
        spec: SpawnSpec,
        log_tx: mpsc::UnboundedSender<LogRecord>,
    ) -> Result<ProcessHandle>;
}

/// Production spawner backed by `meridian-hold-client` and `meridian_harness::claude`.
pub struct HolderProcessSpawner {
    pub home: PathBuf,
    pub holder_bin: PathBuf,
}

impl ProcessSpawner for HolderProcessSpawner {
    fn spawn(
        &self,
        spec: SpawnSpec,
        log_tx: mpsc::UnboundedSender<LogRecord>,
    ) -> Result<ProcessHandle> {
        let request = LaunchRequest {
            cwd: spec.workspace.root.clone(),
            model: spec.model,
            effort: spec.effort,
            session: match spec.resume_session_id {
                Some(id) => NativeSession::Resume { id, fork: false },
                None => NativeSession::New { id: None },
            },
            system_prompt_file: None,
            agent: None,
            permission_mode: PermissionMode::DontAsk,
            permission_prompt_stdio: false,
            include_partial_messages: true,
            tools: Some(Vec::new()),
            allowed_tools: vec!["mcp__flow__*".to_string()],
            disallowed_tools: Vec::new(),
            mcp_config: Some(spec.workspace.mcp_config.clone()),
            strict_mcp_config: true,
            setting_sources: Some("project".to_string()),
            settings_file: None,
            lockdown_dir: None,
            prompt_cache: PromptCache::FiveMinutes,
            autocompact_pct: None,
            // Never set CLAUDE_CONFIG_DIR in Flow writer-login mode.
            account_dir: None,
        };
        let recipe = claude::plan_launch(&request);

        let run_dir = self.home.join("runs");
        std::fs::create_dir_all(&run_dir)?;
        let run_id = Uuid::new_v4();
        let log_path = run_dir.join(format!("{run_id}.log"));

        #[cfg(unix)]
        let endpoint = {
            let sock_dir = self.home.join("run").join("hold");
            meridian_hold_client::socket_path_for_log(&sock_dir, &log_path)
        };
        #[cfg(windows)]
        let endpoint = PathBuf::from(meridian_hold_client::pipe_name_for_log(&log_path));

        let mut env: BTreeMap<String, OsString> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v)))
            .collect();
        for key in &recipe.env_remove {
            env.remove(key);
        }
        for (k, v) in recipe.env {
            env.insert(k, v);
        }

        let argv: Vec<String> = recipe
            .argv
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();

        let launch = meridian_hold_client::start(
            &self.holder_bin,
            &log_path,
            &endpoint,
            &recipe.cwd,
            &argv,
            env,
        )?;

        let (action_tx, mut action_rx) = mpsc::unbounded_channel::<HolderAction>();
        let log_path_reader = log_path.clone();

        tokio::spawn(async move {
            let _launch = launch;
            // Poll for holder admission.
            let mut writer = None;
            for _ in 0..100 {
                if let Ok(Some(adm)) = meridian_hold_client::admit(&endpoint).await {
                    writer = Some(adm.writer);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let Some(mut writer) = writer else {
                return;
            };

            // Spawn log tailer.
            let tail_task = tokio::spawn(async move {
                let Ok(mut reader) = meridian_hold_client::Reader::open(log_path_reader) else {
                    return;
                };
                loop {
                    match reader.next_record() {
                        Ok(Some(rec)) => {
                            if let meridian_hold_client::Body::Log(log_rec) = rec.body {
                                let is_exit = matches!(log_rec, LogRecord::Exit(_));
                                if log_tx.send(log_rec).is_err() || is_exit {
                                    break;
                                }
                            }
                        }
                        Ok(None) => tokio::time::sleep(Duration::from_millis(15)).await,
                        Err(_) => break,
                    }
                }
            });

            while let Some(action) = action_rx.recv().await {
                if writer.frame(action).await.is_err() {
                    break;
                }
            }
            let _ = tail_task.await;
        });

        Ok(ProcessHandle { action_tx })
    }
}

enum SessionPhase {
    IdleCold,
    IdleWarm {
        warm_until: DateTime<Utc>,
        last_active: Instant,
        handle: ProcessHandle,
    },
    Working {
        turn_id: String,
        #[allow(dead_code)]
        execution_id: String,
        model: Option<String>,
        handle: ProcessHandle,
        coalescer: DeltaCoalescer,
        accumulated_text: String,
    },
    Unwinding {
        since: Instant,
        queued: Option<PromptSpec>,
        handle: ProcessHandle,
    },
}

struct ThreadSession {
    spec: OpenSessionSpec,
    workspace: PreparedWorkspace,
    session_id: String,
    machine: claude::Machine,
    phase: SessionPhase,
    generation: u64,
}

pub struct SessionManager {
    config: SessionConfig,
    spawner: Arc<dyn ProcessSpawner>,
    outbox: Arc<Mutex<TurnOutbox>>,
    mcp_router: McpRouter,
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
            sessions: Mutex::new(HashMap::new()),
        })
    }

    /// Prepares the managed workspace and records/updates the thread session.
    pub async fn open_session(&self, spec: OpenSessionSpec) -> Result<()> {
        let workspace = prepare_workspace(
            &self.config.home,
            &spec.cwd_key,
            &spec.thread_id,
            &spec.agent_prompt,
            &spec.skills,
            &self.config.proxy_exe,
            &self.config.daemon_ipc,
        )?;
        let mut sessions = self.sessions.lock().await;
        if let Some(existing) = sessions.get_mut(&spec.thread_id) {
            existing.workspace = workspace;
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
                workspace,
                session_id,
                machine: claude::Machine::default(),
                phase: SessionPhase::IdleCold,
                generation: 0,
            },
        );
        Ok(())
    }

    /// Starts a turn or queues it if a previous `session.cancel` is still unwinding.
    /// Never refuses with `turn_in_flight` during Stop unwind.
    pub async fn prompt(self: &Arc<Self>, req: PromptSpec) -> Result<()> {
        let mut sessions = self.sessions.lock().await;
        let session = sessions
            .get_mut(&req.thread_id)
            .with_context(|| format!("session not opened for thread {}", req.thread_id))?;

        match &mut session.phase {
            SessionPhase::Unwinding { queued, .. } => {
                *queued = Some(req);
                return Ok(());
            }
            SessionPhase::Working { .. } => {
                anyhow::bail!("turn already active for thread {}", req.thread_id);
            }
            SessionPhase::IdleWarm { .. } | SessionPhase::IdleCold => {}
        }

        let is_cold = matches!(session.phase, SessionPhase::IdleCold);
        let handle = match std::mem::replace(&mut session.phase, SessionPhase::IdleCold) {
            SessionPhase::IdleWarm { handle, .. } => handle,
            SessionPhase::IdleCold => self.spawn_for_session(
                session,
                session.spec.resume_session_id.clone(),
                req.model.clone(),
                req.effort.clone(),
            )?,
            _ => unreachable!(),
        };

        let text = build_prompt_text(&req.prompt, req.prior_conversation.as_deref(), is_cold);
        let intent = Intent::SendTurn {
            id: IntentId(req.turn_id.clone()),
            text,
        };
        let machine = std::mem::take(&mut session.machine);
        let (next_machine, outputs) = machine.step(Input::Intent(intent));
        session.machine = next_machine;

        for out in outputs {
            if let Output::Holder(action) = out {
                handle.send(action)?;
            }
        }

        session.phase = SessionPhase::Working {
            turn_id: req.turn_id.clone(),
            execution_id: req.execution_id,
            model: req.model,
            handle,
            coalescer: DeltaCoalescer::default(),
            accumulated_text: String::new(),
        };
        drop(sessions);

        self.mcp_router
            .set_active_turn(&req.thread_id, &req.turn_id)
            .await;
        Ok(())
    }

    /// Cancels an active turn by sending in-band `Intent::Interrupt` and transitioning to `Unwinding`.
    pub async fn cancel(self: &Arc<Self>, thread_id: &str, turn_id: &str) -> Result<()> {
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

        let SessionPhase::Working {
            turn_id,
            handle,
            mut coalescer,
            ..
        } = std::mem::replace(&mut session.phase, SessionPhase::IdleCold)
        else {
            unreachable!();
        };

        // Flush any buffered deltas immediately on cancel.
        let flushed = coalescer.flush();

        let machine = std::mem::take(&mut session.machine);
        let (next_machine, outputs) = machine.step(Input::Intent(Intent::Interrupt {
            id: IntentId(format!("cancel-{turn_id}")),
        }));
        session.machine = next_machine;

        for out in outputs {
            if let Output::Holder(action) = out {
                let _ = handle.send(action);
            }
        }

        let since = Instant::now();
        let generation = session.generation;
        session.phase = SessionPhase::Unwinding {
            since,
            queued: None,
            handle,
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
        drop(sessions);

        self.mcp_router
            .clear_active_turn(thread_id, Some(&turn_id))
            .await;

        // Schedule unwind timeout watchdog (5 s default).
        let mgr = Arc::clone(self);
        let tid = thread_id.to_owned();
        let timeout = self.config.unwind_timeout;
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            mgr.check_unwind_timeout(&tid, generation).await;
        });

        Ok(())
    }

    /// Kills a stuck unwinding holder after `unwind_timeout` and dispatches any queued prompt
    /// on a fresh process seeded with `priorConversation`.
    pub async fn check_unwind_timeout(self: &Arc<Self>, thread_id: &str, expected_gen: u64) {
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
        let SessionPhase::Unwinding { queued, handle, .. } =
            std::mem::replace(&mut session.phase, SessionPhase::IdleCold)
        else {
            return;
        };

        // Kill the stuck holder.
        let _ = handle.send(HolderAction::Control(Control::Stop));
        session.machine = claude::Machine::default();
        session.generation += 1;

        if let Some(req) = queued {
            // Fresh process seeded with `priorConversation` (do not resume interrupted session).
            let spawned =
                self.spawn_for_session(session, None, req.model.clone(), req.effort.clone());
            if let Err(err) = &spawned {
                let mut outbox = self.outbox.lock().await;
                record_event(&mut outbox, thread_id, &req.turn_id, launch_failed(err));
            }
            if let Ok(fresh) = spawned {
                let text = build_prompt_text(&req.prompt, req.prior_conversation.as_deref(), true);
                let machine = std::mem::take(&mut session.machine);
                let (next_machine, outputs) = machine.step(Input::Intent(Intent::SendTurn {
                    id: IntentId(req.turn_id.clone()),
                    text,
                }));
                session.machine = next_machine;
                for out in outputs {
                    if let Output::Holder(action) = out {
                        let _ = fresh.send(action);
                    }
                }
                session.phase = SessionPhase::Working {
                    turn_id: req.turn_id.clone(),
                    execution_id: req.execution_id,
                    model: req.model,
                    handle: fresh,
                    coalescer: DeltaCoalescer::default(),
                    accumulated_text: String::new(),
                };
                drop(sessions);
                self.mcp_router
                    .set_active_turn(thread_id, &req.turn_id)
                    .await;
            }
        }
    }

    fn spawn_for_session(
        self: &Arc<Self>,
        session: &mut ThreadSession,
        resume_session_id: Option<String>,
        model: Option<String>,
        effort: Option<String>,
    ) -> Result<ProcessHandle> {
        session.generation += 1;
        let generation = session.generation;
        let (log_tx, mut log_rx) = mpsc::unbounded_channel();
        let handle = self.spawner.spawn(
            SpawnSpec {
                thread_id: session.spec.thread_id.clone(),
                workspace: session.workspace.clone(),
                resume_session_id,
                model,
                effort,
            },
            log_tx,
        )?;

        let mgr = Arc::clone(self);
        let thread_id = session.spec.thread_id.clone();
        tokio::spawn(async move {
            while let Some(rec) = log_rx.recv().await {
                mgr.on_log_record(&thread_id, generation, rec).await;
            }
            mgr.on_log_closed(&thread_id, generation).await;
        });

        Ok(handle)
    }

    async fn on_log_record(self: &Arc<Self>, thread_id: &str, generation: u64, record: LogRecord) {
        let mut to_emit: Vec<(String, RunnerRuntimeEvent)> = Vec::new();
        let mut clear_mcp_turn: Option<String> = None;
        let mut new_mcp_turn: Option<String> = None;
        let mut should_evict_idle = false;

        {
            let mut sessions = self.sessions.lock().await;
            let Some(session) = sessions.get_mut(thread_id) else {
                return;
            };
            if session.generation != generation {
                return;
            }

            let machine = std::mem::take(&mut session.machine);
            let (next_machine, outputs) = machine.step(Input::Log(record));
            session.machine = next_machine;

            let now = Instant::now();
            for out in outputs {
                match out {
                    Output::Holder(action) => match &session.phase {
                        SessionPhase::Working { handle, .. }
                        | SessionPhase::Unwinding { handle, .. }
                        | SessionPhase::IdleWarm { handle, .. } => {
                            let _ = handle.send(action);
                        }
                        SessionPhase::IdleCold => {}
                    },
                    Output::Intent { .. } => {}
                    Output::Event(ev) => {
                        if let HarnessEvent::NativeBound { ref native_id } = ev {
                            session.session_id = native_id.clone();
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
                                    &tid,
                                    &session.session_id,
                                    &self.config.machine_id,
                                    &self.config.installation_id,
                                    model.as_deref().unwrap_or("claude"),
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
                                    clear_mcp_turn = Some(tid);
                                    let old = std::mem::replace(
                                        &mut session.phase,
                                        SessionPhase::IdleCold,
                                    );
                                    if let SessionPhase::Working { handle, .. } = old
                                        && !matches!(ev, HarnessEvent::HarnessExited { .. })
                                    {
                                        let warm_until = Utc::now()
                                            + chrono::Duration::from_std(self.config.warm_ttl)
                                                .unwrap_or_else(|_| chrono::Duration::seconds(300));
                                        session.phase = SessionPhase::IdleWarm {
                                            warm_until,
                                            last_active: Instant::now(),
                                            handle,
                                        };
                                        should_evict_idle = true;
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
                                    let old = std::mem::replace(
                                        &mut session.phase,
                                        SessionPhase::IdleCold,
                                    );
                                    if let SessionPhase::Unwinding { queued, handle, .. } = old {
                                        if let Some(req) = queued {
                                            let (proc_handle, is_cold) = if exited {
                                                session.machine = claude::Machine::default();
                                                match self.spawn_for_session(
                                                    session,
                                                    None,
                                                    req.model.clone(),
                                                    req.effort.clone(),
                                                ) {
                                                    Ok(h) => (h, true),
                                                    Err(err) => {
                                                        to_emit.push((
                                                            req.turn_id,
                                                            launch_failed(&err),
                                                        ));
                                                        continue;
                                                    }
                                                }
                                            } else {
                                                (handle, false)
                                            };
                                            let text = build_prompt_text(
                                                &req.prompt,
                                                req.prior_conversation.as_deref(),
                                                is_cold,
                                            );
                                            let m = std::mem::take(&mut session.machine);
                                            let (nm, outs) =
                                                m.step(Input::Intent(Intent::SendTurn {
                                                    id: IntentId(req.turn_id.clone()),
                                                    text,
                                                }));
                                            session.machine = nm;
                                            for o in outs {
                                                if let Output::Holder(a) = o {
                                                    let _ = proc_handle.send(a);
                                                }
                                            }
                                            new_mcp_turn = Some(req.turn_id.clone());
                                            session.phase = SessionPhase::Working {
                                                turn_id: req.turn_id,
                                                execution_id: req.execution_id,
                                                model: req.model,
                                                handle: proc_handle,
                                                coalescer: DeltaCoalescer::default(),
                                                accumulated_text: String::new(),
                                            };
                                        } else if !exited {
                                            let warm_until = Utc::now()
                                                + chrono::Duration::from_std(self.config.warm_ttl)
                                                    .unwrap_or_else(|_| {
                                                        chrono::Duration::seconds(300)
                                                    });
                                            session.phase = SessionPhase::IdleWarm {
                                                warm_until,
                                                last_active: Instant::now(),
                                                handle,
                                            };
                                            should_evict_idle = true;
                                        }
                                    }
                                }
                            }
                            SessionPhase::IdleWarm { .. } => {
                                if matches!(ev, HarnessEvent::HarnessExited { .. }) {
                                    session.phase = SessionPhase::IdleCold;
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

        if let Some(tid) = clear_mcp_turn {
            self.mcp_router
                .clear_active_turn(thread_id, Some(&tid))
                .await;
        }
        if let Some(tid) = new_mcp_turn {
            self.mcp_router.set_active_turn(thread_id, &tid).await;
        }
        if should_evict_idle {
            self.evict_idle_sessions().await;
        }
    }

    /// Settles a session whose holder log stream ended without the CLI's exit record
    /// (the holder never admitted us, or its log became unreadable). Without this the
    /// turn would stay `Working` forever and every later prompt would be refused.
    async fn on_log_closed(&self, thread_id: &str, generation: u64) {
        let mut sessions = self.sessions.lock().await;
        let Some(session) = sessions.get_mut(thread_id) else {
            return;
        };
        if session.generation != generation {
            return;
        }
        let mut events = Vec::new();
        let ended_turn = match std::mem::replace(&mut session.phase, SessionPhase::IdleCold) {
            SessionPhase::Working {
                turn_id,
                mut coalescer,
                ..
            } => {
                events.extend(coalescer.flush());
                Some(turn_id)
            }
            SessionPhase::Unwinding { queued, .. } => queued.map(|req| req.turn_id),
            SessionPhase::IdleWarm { .. } | SessionPhase::IdleCold => None,
        };
        session.machine = claude::Machine::default();
        let Some(turn_id) = ended_turn else {
            return;
        };
        events.push(RunnerRuntimeEvent::RunEnded {
            status: RunEndedStatus::Error,
            finish_reason: Some("error".into()),
            error: Some(RunnerErrorDetail {
                code: "crashed".into(),
                message: "CLI process stopped without reporting an exit".into(),
            }),
        });
        {
            let mut outbox = self.outbox.lock().await;
            for ev in events {
                record_event(&mut outbox, thread_id, &turn_id, ev);
            }
        }
        drop(sessions);
        self.mcp_router
            .clear_active_turn(thread_id, Some(&turn_id))
            .await;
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
            if expired
                && let SessionPhase::IdleWarm { handle, .. } =
                    std::mem::replace(&mut session.phase, SessionPhase::IdleCold)
            {
                let _ = handle.send(HolderAction::Control(Control::CloseStdin));
                session.machine = claude::Machine::default();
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
                if let Some(session) = sessions.get_mut(&tid)
                    && let SessionPhase::IdleWarm { handle, .. } =
                        std::mem::replace(&mut session.phase, SessionPhase::IdleCold)
                {
                    let _ = handle.send(HolderAction::Control(Control::CloseStdin));
                    session.machine = claude::Machine::default();
                }
            }
        }
    }

    pub async fn warm_sessions(&self) -> Vec<WarmSessionInfo> {
        let sessions = self.sessions.lock().await;
        sessions
            .values()
            .map(|s| match &s.phase {
                SessionPhase::Working { .. } | SessionPhase::Unwinding { .. } => WarmSessionInfo {
                    thread_id: s.spec.thread_id.clone(),
                    session_id: s.session_id.clone(),
                    state: WarmSessionState::Working,
                    warm_until: None,
                },
                SessionPhase::IdleWarm { warm_until, .. } => WarmSessionInfo {
                    thread_id: s.spec.thread_id.clone(),
                    session_id: s.session_id.clone(),
                    state: WarmSessionState::IdleWarm,
                    warm_until: Some(warm_until.to_rfc3339()),
                },
                SessionPhase::IdleCold => WarmSessionInfo {
                    thread_id: s.spec.thread_id.clone(),
                    session_id: s.session_id.clone(),
                    state: WarmSessionState::IdleCold,
                    warm_until: None,
                },
            })
            .collect()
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

pub fn map_harness_event(
    event: &HarnessEvent,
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
        HarnessEvent::ResponseCompleted { usage } => vec![RunnerRuntimeEvent::ResponseCompleted {
            response: RunnerGenerateResult {
                content: if accumulated_text.is_empty() {
                    vec![]
                } else {
                    vec![RunnerContentPart::Text {
                        text: accumulated_text.to_owned(),
                        provider_options: None,
                    }]
                },
                tool_calls: vec![],
                finish_reason: Some(FinishReason::EndTurn),
                usage: RunnerUsage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    reasoning_tokens: None,
                    cache_read_tokens: Some(usage.cache_read_input_tokens),
                    cache_write_tokens: Some(usage.cache_creation_input_tokens),
                    cache_write_long_tokens: None,
                },
                model: model.to_owned(),
                provider: "anthropic".into(),
                metering_status: None,
                output_usage_incomplete: None,
                timing: None,
            },
        }],
        HarnessEvent::TurnEnded {
            outcome, reason, ..
        } => {
            let mut out = Vec::with_capacity(2);
            match outcome {
                TurnOutcome::Ok => {
                    out.push(RunnerRuntimeEvent::TurnCompleted {
                        turn_id: turn_id.to_owned(),
                        runner_kind: "claude".into(),
                        external_session_ref: Some(ExternalSessionRef {
                            harness: "claude".into(),
                            session_id: session_id.to_owned(),
                            through_turn_id: turn_id.to_owned(),
                            machine_id: Some(machine_id.to_owned()),
                            installation_id: Some(installation_id.to_owned()),
                        }),
                    });
                    out.push(RunnerRuntimeEvent::RunEnded {
                        status: RunEndedStatus::Ok,
                        finish_reason: Some("end_turn".into()),
                        error: None,
                    });
                }
                TurnOutcome::Interrupted => {
                    out.push(RunnerRuntimeEvent::RunEnded {
                        status: RunEndedStatus::Cancelled,
                        finish_reason: None,
                        error: None,
                    });
                }
                TurnOutcome::Error => {
                    out.push(RunnerRuntimeEvent::RunEnded {
                        status: RunEndedStatus::Error,
                        finish_reason: Some("error".into()),
                        error: Some(RunnerErrorDetail {
                            code: "harness_error".into(),
                            message: reason.clone().unwrap_or_else(|| "turn failed".into()),
                        }),
                    });
                }
            }
            out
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
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockProcess {
        actions: Arc<std::sync::Mutex<Vec<HolderAction>>>,
        log_tx: mpsc::UnboundedSender<LogRecord>,
    }

    struct MockSpawner {
        spawned: Arc<std::sync::Mutex<Vec<MockProcess>>>,
        count: Arc<AtomicUsize>,
    }

    impl MockSpawner {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                spawned: Arc::new(std::sync::Mutex::new(Vec::new())),
                count: Arc::new(AtomicUsize::new(0)),
            })
        }
    }

    impl ProcessSpawner for MockSpawner {
        fn spawn(
            &self,
            _spec: SpawnSpec,
            log_tx: mpsc::UnboundedSender<LogRecord>,
        ) -> Result<ProcessHandle> {
            let (action_tx, mut action_rx) = mpsc::unbounded_channel();
            let actions = Arc::new(std::sync::Mutex::new(Vec::new()));
            let actions_bg = Arc::clone(&actions);
            tokio::spawn(async move {
                while let Some(a) = action_rx.recv().await {
                    actions_bg.lock().unwrap().push(a);
                }
            });
            self.count.fetch_add(1, Ordering::SeqCst);
            self.spawned
                .lock()
                .unwrap()
                .push(MockProcess { actions, log_tx });
            Ok(ProcessHandle { action_tx })
        }
    }

    fn test_config(
        dir: &Path,
        unwind_timeout: Duration,
        warm_ttl: Duration,
        cap: usize,
    ) -> SessionConfig {
        SessionConfig {
            home: dir.to_path_buf(),
            machine_id: "mach_1".into(),
            installation_id: "inst_1".into(),
            proxy_exe: PathBuf::from("meridian-flow"),
            daemon_ipc: "/tmp/test.sock".into(),
            holder_bin: PathBuf::from("meridian-hold"),
            unwind_timeout,
            warm_ttl,
            warm_idle_cap: cap,
        }
    }

    fn claude_result_line(is_error: bool) -> LogRecord {
        LogRecord::Stdout(
            serde_json::json!({
                "type": "result",
                "subtype": if is_error { "error_during_execution" } else { "success" },
                "is_error": is_error,
                "result": "done",
                "session_id": "sess_claude_1"
            })
            .to_string(),
        )
    }

    #[tokio::test]
    async fn stop_unwind_queues_prompt_and_dispatches_on_warm_process_when_clean() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mgr = SessionManager::new(
            test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            outbox,
            McpRouter::new(),
        );
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_1".into(),
            space_slug: "s".into(),
            harness: "claude".into(),
            cwd_key: "cwd_1".into(),
            agent_prompt: "prompt".into(),
            skills: vec![],
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: "t1".into(),
            execution_id: "e1".into(),
            prompt: "first".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

        // Cancel t1 -> Unwinding.
        mgr.cancel("thr_1", "t1").await.unwrap();

        // New prompt arrives during unwind -> queued (NOT refused!).
        mgr.prompt(PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: "t2".into(),
            execution_id: "e2".into(),
            prompt: "second".into(),
            prior_conversation: Some("<prior>".into()),
            model: None,
            effort: None,
        })
        .await
        .unwrap();

        // Simulate CLI finishing t1 cleanly before 5 s timeout.
        {
            let procs = spawner.spawned.lock().unwrap();
            procs[0].log_tx.send(claude_result_line(true)).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Dispatched on the SAME warm process (spawn count stays 1).
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
        let active = mgr.active_turns().await;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].turn_id, "t2");
    }

    #[tokio::test]
    async fn stop_unwind_timeout_kills_holder_and_fresh_seeds_with_prior_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mgr = SessionManager::new(
            test_config(dir.path(), Duration::from_millis(60), DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            outbox,
            McpRouter::new(),
        );

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_1".into(),
            space_slug: "s".into(),
            harness: "claude".into(),
            cwd_key: "cwd_1".into(),
            agent_prompt: "prompt".into(),
            skills: vec![],
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: "t1".into(),
            execution_id: "e1".into(),
            prompt: "first".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        mgr.cancel("thr_1", "t1").await.unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: "t2".into(),
            execution_id: "e2".into(),
            prompt: "second".into(),
            prior_conversation: Some("<prior_ctx>".into()),
            model: None,
            effort: None,
        })
        .await
        .unwrap();

        // Wait past unwind timeout (60 ms) without CLI finishing.
        tokio::time::sleep(Duration::from_millis(120)).await;

        // Old holder got Control::Stop and a fresh process (count == 2) was spawned with priorConversation!
        assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
        let procs = spawner.spawned.lock().unwrap();
        let first_actions = procs[0].actions.lock().unwrap();
        assert!(first_actions.contains(&HolderAction::Control(Control::Stop)));
        let second_actions = procs[1].actions.lock().unwrap();
        assert!(second_actions.iter().any(|a| match a {
            HolderAction::WriteLine(s) => s.contains("<prior_ctx>") && s.contains("second"),
            _ => false,
        }));
    }

    #[tokio::test]
    async fn holder_log_closing_without_exit_settles_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            Arc::clone(&outbox),
            McpRouter::new(),
        );
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_1".into(),
            space_slug: "s".into(),
            harness: "claude".into(),
            cwd_key: "cwd_1".into(),
            agent_prompt: "p".into(),
            skills: vec![],
            resume_session_id: None,
        })
        .await
        .unwrap();
        let prompt = |turn: &str| PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: turn.into(),
            execution_id: "e".into(),
            prompt: "hi".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        };
        mgr.prompt(prompt("t1")).await.unwrap();

        // The holder never admitted us: its log stream ends with no exit record.
        spawner.spawned.lock().unwrap().clear();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let entries = outbox.lock().await.replay_after("t1", 0).unwrap();
        assert!(
            matches!(
                entries.last().map(|e| &e.event),
                Some(RunnerRuntimeEvent::RunEnded {
                    status: RunEndedStatus::Error,
                    ..
                })
            ),
            "turn must settle: {entries:?}"
        );
        // The thread takes its next prompt instead of refusing it as still in flight.
        mgr.prompt(prompt("t2")).await.unwrap();
    }

    #[tokio::test]
    async fn warm_idle_cap_evicts_oldest_idle_process() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 2),
            spawner.clone(),
            outbox,
            McpRouter::new(),
        );

        for i in 1..=3 {
            let tid = format!("thr_{i}");
            mgr.open_session(OpenSessionSpec {
                thread_id: tid.clone(),
                space_slug: "s".into(),
                harness: "claude".into(),
                cwd_key: format!("cwd_{i}"),
                agent_prompt: "p".into(),
                skills: vec![],
                resume_session_id: None,
            })
            .await
            .unwrap();
            mgr.prompt(PromptSpec {
                thread_id: tid.clone(),
                turn_id: format!("t_{i}"),
                execution_id: format!("e_{i}"),
                prompt: "hi".into(),
                prior_conversation: None,
                model: None,
                effort: None,
            })
            .await
            .unwrap();
            // Finish turn so it becomes IdleWarm.
            {
                let procs = spawner.spawned.lock().unwrap();
                procs[i - 1].log_tx.send(claude_result_line(false)).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        let warm = mgr.warm_sessions().await;
        let cold_count = warm
            .iter()
            .filter(|w| w.state == WarmSessionState::IdleCold)
            .count();
        let warm_count = warm
            .iter()
            .filter(|w| w.state == WarmSessionState::IdleWarm)
            .count();
        assert_eq!(warm_count, 2);
        assert_eq!(cold_count, 1);

        // Process 0 (oldest) received CloseStdin.
        let procs = spawner.spawned.lock().unwrap();
        let p0_actions = procs[0].actions.lock().unwrap();
        assert!(p0_actions.contains(&HolderAction::Control(Control::CloseStdin)));
    }
}
