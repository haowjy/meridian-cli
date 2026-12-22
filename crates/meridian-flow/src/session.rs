//! Per-thread CLI session manager: holder lifecycle, `meridian_harness` (`claude`, `acp`, `codex`),
//! Stop unwind queue, warm-idle eviction, and `HarnessEvent` -> `RunnerRuntimeEvent` mapping.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use meridian_harness::{
    Control, HarnessEvent, HolderAction, Input, Intent, IntentId, LaunchRequest, LogRecord,
    NativeSession, Output, PermissionMode, Phase, PromptCache, StdioMachine as _, StreamKind,
    TurnOutcome, acp, claude, codex,
};
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;

use crate::{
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HarnessKind {
    Claude,
    Acp,
    Codex,
    OpenCode,
    Local,
}

impl HarnessKind {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "claude" => Ok(Self::Claude),
            "acp" | "agy" => Ok(Self::Acp),
            "codex" => Ok(Self::Codex),
            "opencode" => Ok(Self::OpenCode),
            "local" => Ok(Self::Local),
            other => anyhow::bail!(
                "unsupported harness {other:?}: expected \"claude\", \"acp\", \"agy\", \"codex\", \"opencode\", or \"local\""
            ),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Acp => "acp",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Local => "local",
        }
    }
}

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

/// Handle to one live CLI process (backed by `meridian-hold-client` in production,
/// or a mock in unit tests).
#[derive(Clone)]
pub struct ProcessHandle {
    pub cmd_tx: mpsc::UnboundedSender<HolderAction>,
}

impl ProcessHandle {
    pub fn send(&self, action: HolderAction) -> Result<()> {
        self.cmd_tx
            .send(action)
            .map_err(|_| anyhow!("holder process channel closed"))
    }
}

#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub harness: HarnessKind,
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

/// Production spawner backed by `meridian-hold-client` and `meridian_harness`
/// (`claude`, `acp`, and `codex`).
pub struct HolderProcessSpawner {
    pub home: PathBuf,
    pub holder_bin: PathBuf,
    pub proxy_exe: PathBuf,
    pub daemon_ipc: String,
}

impl ProcessSpawner for HolderProcessSpawner {
    fn spawn(
        &self,
        spec: SpawnSpec,
        log_tx: mpsc::UnboundedSender<LogRecord>,
    ) -> Result<ProcessHandle> {
        let recipe = match spec.harness {
            HarnessKind::Claude => {
                let request = LaunchRequest {
                    cwd: spec.workspace.root.clone(),
                    model: spec.model,
                    effort: spec.effort,
                    session: match spec.resume_session_id {
                        Some(id) => NativeSession::Resume { id, fork: false },
                        None => NativeSession::New { id: None },
                    },
                    replace_system_prompt_file: spec.workspace.system_prompt_file.clone(),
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
                    setting_sources: Some(String::new()),
                    settings_file: None,
                    lockdown_dir: None,
                    prompt_cache: PromptCache::FiveMinutes,
                    autocompact_pct: None,
                    // Never set CLAUDE_CONFIG_DIR in Flow writer-login mode.
                    account_dir: None,
                };
                claude::plan_launch(&request)
            }
            HarnessKind::Acp => {
                let (program, args) = crate::config::acp_command();
                acp::plan_launch(&acp::AcpLaunchRequest {
                    program: program.into(),
                    args: args.into_iter().map(Into::into).collect(),
                    cwd: spec.workspace.root.clone(),
                    env: BTreeMap::new(),
                    env_remove: Vec::new(),
                })
            }
            HarnessKind::Codex => {
                let log_dir = self.home.join("runs").join("codex-logs");
                let _ = std::fs::create_dir_all(&log_dir);
                codex::plan_launch(&codex::CodexLaunchRequest {
                    program: crate::config::codex_binary().into(),
                    cwd: spec.workspace.root.clone(),
                    log_dir: Some(log_dir),
                    mcp_servers: vec![codex::CodexMcpServer {
                        name: "flow".into(),
                        command: self.proxy_exe.to_string_lossy().into_owned(),
                        args: vec![
                            "mcp-proxy".into(),
                            "--thread".into(),
                            spec.thread_id.clone(),
                            "--socket".into(),
                            self.daemon_ipc.clone(),
                        ],
                    }],
                    lockdown: true,
                    env: BTreeMap::new(),
                    env_remove: Vec::new(),
                })
            }
            HarnessKind::OpenCode => {
                let env = opencode_isolation_env(
                    &self.home,
                    spec.workspace.system_prompt_file.as_deref(),
                )?;
                acp::plan_launch(&acp::AcpLaunchRequest {
                    program: crate::config::opencode_binary().into(),
                    args: vec!["acp".into()],
                    cwd: spec.workspace.root.clone(),
                    env,
                    env_remove: OPENCODE_ENV_REMOVE.iter().map(|k| (*k).into()).collect(),
                })
            }
            HarnessKind::Local => {
                anyhow::bail!("local harness runs in-process without meridian-hold")
            }
        };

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

        let holder_bin = self.holder_bin.clone();
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<HolderAction>();
        let log_path_reader = log_path.clone();

        tokio::spawn(async move {
            let adm = match meridian_hold_client::spawn_and_admit(
                &holder_bin,
                &log_path,
                &endpoint,
                &recipe.cwd,
                &argv,
                env,
                Duration::from_secs(5),
            )
            .await
            {
                Ok(adm) => adm,
                Err(err) => {
                    eprintln!("meridian-flow: holder launch/admission failed: {err:#}");
                    return;
                }
            };
            let mut writer = adm.writer;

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

            while let Some(action) = cmd_rx.recv().await {
                if writer.frame(action).await.is_err() {
                    break;
                }
            }
            let _ = tail_task.await;
        });

        Ok(ProcessHandle { cmd_tx })
    }
}

const OPENCODE_DENIED_ACTIONS: &[&str] = &[
    "shell",
    "read",
    "edit",
    "write",
    "grep",
    "glob",
    "list",
    "webfetch",
    "websearch",
    "task",
    "subagent",
];

const OPENCODE_EMPTY_MCP_CONFIG: &[u8] = b"{\"mcp\":{}}";

// OpenCode merges an `OPENCODE_CONFIG` file's MCP servers on top of the overlay; an
// empty `mcp` in `OPENCODE_CONFIG_CONTENT` does not remove them.
pub const OPENCODE_ENV_REMOVE: &[&str] = &["OPENCODE_CONFIG"];

/// Ensures `<home>/opencode-config/opencode.json` contains an empty MCP table and builds
/// the launch environment overrides that isolate `opencode acp` from user-global and
/// workspace MCPs while denying built-in file/shell/web/subagent tools.
///
/// With a `system_prompt_file`, `default_agent: "flow"` + `agents.flow.system` replace the
/// default coding persona. OpenCode silently drops `system` under the V1 key `agent`.
///
/// Must NOT deny `"*"` or `"execute"` because OpenCode exposes MCP servers through its
/// built-in `execute` tool (`await tools.flow.<tool>()`).
pub fn opencode_isolation_env(
    home: &Path,
    system_prompt_file: Option<&Path>,
) -> Result<BTreeMap<String, OsString>> {
    let config_dir = home.join("opencode-config");
    let config_path = config_dir.join("opencode.json");
    let needs_write = match std::fs::read(&config_path) {
        Ok(existing) => existing != OPENCODE_EMPTY_MCP_CONFIG,
        Err(_) => true,
    };
    if needs_write {
        crate::workspace::atomic_write(&config_path, OPENCODE_EMPTY_MCP_CONFIG)?;
    }

    let permissions: Vec<serde_json::Value> = OPENCODE_DENIED_ACTIONS
        .iter()
        .map(|action| {
            serde_json::json!({
                "action": action,
                "resource": "*",
                "effect": "deny",
            })
        })
        .collect();
    let mut config_obj = serde_json::Map::new();
    if let Some(path) = system_prompt_file {
        config_obj.insert("default_agent".into(), serde_json::json!("flow"));
        config_obj.insert(
            "agents".into(),
            serde_json::json!({
                "flow": {
                    "mode": "primary",
                    // By reference, never inline: OpenCode expands `{env:X}` and `{file:x}`
                    // anywhere in this text, so an inlined prompt could pull the user's
                    // secrets into the session. File contents are not expanded again. It also
                    // keeps a long prompt under the OS limits on one environment variable.
                    "system": format!("{{file:{}}}", path.display()),
                }
            }),
        );
    }
    config_obj.insert("permissions".into(), serde_json::json!(permissions));
    config_obj.insert("mcp".into(), serde_json::json!({}));
    let config_content = serde_json::Value::Object(config_obj).to_string();

    let mut env = BTreeMap::new();
    env.insert("OPENCODE_CONFIG_DIR".into(), config_dir.into_os_string());
    env.insert(
        "OPENCODE_DISABLE_PROJECT_CONFIG".into(),
        OsString::from("1"),
    );
    env.insert(
        "OPENCODE_CONFIG_PROJECT_DISABLE".into(),
        OsString::from("1"),
    );
    env.insert(
        "OPENCODE_CONFIG_CONTENT".into(),
        OsString::from(config_content),
    );
    Ok(env)
}

pub(crate) fn is_agy_command(program: &str) -> bool {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    matches!(
        base.to_ascii_lowercase().as_str(),
        "agy" | "agy.exe" | "agy.cmd"
    )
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

enum HarnessMachine {
    Claude(Box<claude::Machine>),
    Acp(Box<acp::Machine>),
    Codex(Box<codex::Machine>),
}

impl HarnessMachine {
    fn step(&mut self, input: Input) -> Vec<Output> {
        match self {
            Self::Claude(m) => {
                let taken = std::mem::take(m.as_mut());
                let (next, out) = taken.step(input);
                **m = next;
                out
            }
            Self::Acp(m) => {
                let taken = std::mem::take(m.as_mut());
                let (next, out) = taken.step(input);
                **m = next;
                out
            }
            Self::Codex(m) => {
                let taken = std::mem::take(m.as_mut());
                let (next, out) = taken.step(input);
                **m = next;
                out
            }
        }
    }

    fn exited(&self) -> bool {
        match self {
            Self::Claude(m) => m.exited(),
            Self::Acp(m) => m.exited(),
            Self::Codex(m) => m.exited(),
        }
    }
}

fn flow_acp_mcp_server(thread_id: &str, proxy_exe: &Path, daemon_ipc: &str) -> acp::AcpMcpServer {
    acp::AcpMcpServer {
        name: "flow".into(),
        command: proxy_exe.to_string_lossy().into_owned(),
        args: vec![
            "mcp-proxy".into(),
            "--thread".into(),
            thread_id.to_owned(),
            "--socket".into(),
            daemon_ipc.to_owned(),
        ],
        env: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_machine(
    harness: HarnessKind,
    thread_id: &str,
    workspace_root: &Path,
    agent_prompt: &str,
    resume_session_id: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    proxy_exe: &Path,
    daemon_ipc: &str,
) -> HarnessMachine {
    match harness {
        HarnessKind::Acp => {
            let (session_meta, initial_system_prompt) = if agent_prompt.is_empty() {
                (None, None)
            } else if is_agy_command(&crate::config::acp_command().0) {
                (
                    Some(serde_json::json!({
                        "antigravity": {
                            "systemPrompt": {
                                "append": agent_prompt,
                            }
                        }
                    })),
                    None,
                )
            } else {
                (None, Some(agent_prompt.to_owned()))
            };
            HarnessMachine::Acp(Box::new(acp::Machine::new(acp::AcpSessionConfig {
                cwd: workspace_root.to_path_buf(),
                mcp_servers: vec![flow_acp_mcp_server(thread_id, proxy_exe, daemon_ipc)],
                allowed_mcp_servers: vec!["flow".to_string()],
                model,
                effort,
                resume_session_id,
                session_meta,
                initial_system_prompt,
                client_name: "meridian-flow".into(),
                client_version: env!("CARGO_PKG_VERSION").into(),
            })))
        }
        HarnessKind::OpenCode => {
            HarnessMachine::Acp(Box::new(acp::Machine::new(acp::AcpSessionConfig {
                cwd: workspace_root.to_path_buf(),
                mcp_servers: vec![flow_acp_mcp_server(thread_id, proxy_exe, daemon_ipc)],
                allowed_mcp_servers: vec!["flow".to_string()],
                model,
                effort,
                resume_session_id,
                session_meta: None,
                initial_system_prompt: None,
                client_name: "meridian-flow".into(),
                client_version: env!("CARGO_PKG_VERSION").into(),
            })))
        }
        HarnessKind::Codex => {
            HarnessMachine::Codex(Box::new(codex::Machine::new(codex::CodexSessionConfig {
                cwd: workspace_root.to_path_buf(),
                model,
                effort,
                base_instructions: (!agent_prompt.is_empty()).then(|| agent_prompt.to_owned()),
                resume_thread_id: resume_session_id,
                allowed_mcp_servers: vec!["flow".to_string()],
                client_name: "meridian-flow".into(),
                client_version: env!("CARGO_PKG_VERSION").into(),
            })))
        }
        HarnessKind::Claude => HarnessMachine::Claude(Box::default()),
        HarnessKind::Local => unreachable!("local harness does not use StdioMachine"),
    }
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
    local_endpoints_override: Mutex<Option<Vec<String>>>,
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
            local_endpoints_override: Mutex::new(None),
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

    pub async fn set_local_endpoints(&self, endpoints: Vec<String>) {
        *self.local_endpoints_override.lock().await = Some(endpoints);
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
        let write_agy_plugin =
            harness == HarnessKind::Acp && is_agy_command(&crate::config::acp_command().0);
        let workspace = prepare_workspace(
            &self.config.home,
            &spec.cwd_key,
            &spec.thread_id,
            &spec.agent_prompt,
            &self.config.proxy_exe,
            &self.config.daemon_ipc,
            write_agy_plugin,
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
            while let Some(rec) = log_rx.recv().await {
                mgr.on_log_record(&thread_id, generation, rec).await;
            }
            mgr.on_log_closed(&thread_id, generation).await;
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

        let endpoints = match self.local_endpoints_override.lock().await.clone() {
            Some(eps) => eps,
            None => crate::config::local_endpoints(&self.config.home),
        };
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
                                RunnerRuntimeEvent::ResponseCompleted {
                                    response: RunnerGenerateResult {
                                        content: if result.accumulated_text.is_empty() {
                                            vec![]
                                        } else {
                                            vec![RunnerContentPart::Text {
                                                text: result.accumulated_text,
                                                provider_options: None,
                                            }]
                                        },
                                        tool_calls: vec![],
                                        finish_reason: Some(FinishReason::EndTurn),
                                        usage: result.usage,
                                        model: result.model,
                                        provider: "local".into(),
                                        metering_status: None,
                                        output_usage_incomplete: None,
                                        timing: None,
                                    },
                                },
                            ));
                            to_emit.push((
                                turn_id.clone(),
                                RunnerRuntimeEvent::TurnCompleted {
                                    turn_id: turn_id.clone(),
                                    runner_kind: "local".into(),
                                    external_session_ref: Some(ExternalSessionRef {
                                        harness: "local".into(),
                                        session_id: session.session_id.clone(),
                                        through_turn_id: turn_id.clone(),
                                        machine_id: Some(self.config.machine_id.clone()),
                                        installation_id: Some(session.installation_id.clone()),
                                    }),
                                },
                            ));
                            to_emit.push((
                                turn_id,
                                RunnerRuntimeEvent::RunEnded {
                                    status: RunEndedStatus::Ok,
                                    finish_reason: Some("end_turn".into()),
                                    error: None,
                                },
                            ));
                            mcp_sync
                                .merge(self.enter_idle_warm(session, SessionHandle::Local(None)));
                            should_evict_idle = true;
                        }
                        LocalTurnOutcome::Cancelled => {
                            to_emit.push((
                                turn_id,
                                RunnerRuntimeEvent::RunEnded {
                                    status: RunEndedStatus::Cancelled,
                                    finish_reason: None,
                                    error: None,
                                },
                            ));
                            mcp_sync
                                .merge(self.enter_idle_warm(session, SessionHandle::Local(None)));
                            should_evict_idle = true;
                        }
                        LocalTurnOutcome::Error(message) => {
                            session.local_messages.clear();
                            to_emit.push((
                                turn_id,
                                RunnerRuntimeEvent::RunEnded {
                                    status: RunEndedStatus::Error,
                                    finish_reason: Some("error".into()),
                                    error: Some(RunnerErrorDetail {
                                        code: "local_llm_error".into(),
                                        message,
                                    }),
                                },
                            ));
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
                                            let live = (!process_gone).then_some(handle);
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
    /// (the holder never admitted us, or its log became unreadable). Without this the
    /// turn would stay `Working` forever and every later prompt would be refused.
    async fn on_log_closed(&self, thread_id: &str, generation: u64) {
        let mcp_sync = {
            let mut sessions = self.sessions.lock().await;
            let Some(session) = sessions.get_mut(thread_id) else {
                return;
            };
            if session.generation != generation {
                return;
            }
            let mut events = Vec::new();
            let (prev, sync) = set_phase(session, SessionPhase::IdleCold);
            session.machine = None;
            let ended_turn = match prev {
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
            if let Some(turn_id) = ended_turn {
                events.push(RunnerRuntimeEvent::RunEnded {
                    status: RunEndedStatus::Error,
                    finish_reason: Some("error".into()),
                    error: Some(RunnerErrorDetail {
                        code: "crashed".into(),
                        message: "CLI process stopped without reporting an exit".into(),
                    }),
                });
                let mut outbox = self.outbox.lock().await;
                for ev in events {
                    record_event(&mut outbox, thread_id, &turn_id, ev);
                }
            }
            sync
        };
        self.apply_mcp_sync(thread_id, mcp_sync).await;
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

/// Best-effort startup recovery and stale artifact cleanup for `<home>/runs/*.log`.
///
/// Holders still holding their log lock are asked to close stdin so they exit cleanly;
/// dead logs have their `.log`, `.holder.stderr`, and (on Unix) socket files removed.
pub async fn sweep_orphaned_holders(home: &Path) {
    let run_dir = home.join("runs");
    let Ok(entries) = std::fs::read_dir(&run_dir) else {
        return;
    };

    for entry in entries.flatten() {
        let log_path = entry.path();
        let is_log = log_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".log"));
        if !is_log {
            continue;
        }

        #[cfg(unix)]
        let endpoint =
            meridian_hold_client::socket_path_for_log(&home.join("run").join("hold"), &log_path);
        #[cfg(windows)]
        let endpoint = PathBuf::from(meridian_hold_client::pipe_name_for_log(&log_path));

        match meridian_hold_client::lock_status(&log_path) {
            Ok(meridian_hold_client::Lock::Held) => {
                if let Ok(Some(mut adm)) = meridian_hold_client::admit(&endpoint).await {
                    let _ = adm
                        .writer
                        .frame(HolderAction::Control(Control::CloseStdin))
                        .await;
                }
            }
            Ok(meridian_hold_client::Lock::Free) | Ok(meridian_hold_client::Lock::Missing) => {
                let _ = std::fs::remove_file(&log_path);
                let _ = std::fs::remove_file(log_path.with_extension("holder.stderr"));
                #[cfg(unix)]
                let _ = std::fs::remove_file(&endpoint);
            }
            Err(_) => {}
        }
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
    match &s.phase {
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
    let harness_str = harness.as_str();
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
                provider: match harness {
                    HarnessKind::Claude => "anthropic".into(),
                    HarnessKind::Acp => "acp".into(),
                    HarnessKind::Codex => "openai".into(),
                    HarnessKind::OpenCode => "opencode".into(),
                    HarnessKind::Local => "local".into(),
                },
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
                        runner_kind: harness_str.to_owned(),
                        external_session_ref: Some(ExternalSessionRef {
                            harness: harness_str.to_owned(),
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockProcess {
        harness: HarnessKind,
        resume_session_id: Option<String>,
        commands: Arc<std::sync::Mutex<Vec<HolderAction>>>,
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
            spec: SpawnSpec,
            log_tx: mpsc::UnboundedSender<LogRecord>,
        ) -> Result<ProcessHandle> {
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
            let commands = Arc::new(std::sync::Mutex::new(Vec::new()));
            let commands_bg = Arc::clone(&commands);
            tokio::spawn(async move {
                while let Some(c) = cmd_rx.recv().await {
                    commands_bg.lock().unwrap().push(c);
                }
            });
            self.count.fetch_add(1, Ordering::SeqCst);
            self.spawned.lock().unwrap().push(MockProcess {
                harness: spec.harness,
                resume_session_id: spec.resume_session_id,
                commands,
                log_tx,
            });
            Ok(ProcessHandle { cmd_tx })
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
            proxy_exe: PathBuf::from("meridian-flow"),
            daemon_ipc: "/tmp/test.sock".into(),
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
    async fn open_session_rejects_unknown_harness() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            MockSpawner::new(),
            Arc::new(Mutex::new(
                TurnOutbox::open(dir.path().join("outbox")).unwrap(),
            )),
            McpRouter::new(),
        );
        let err = mgr
            .open_session(OpenSessionSpec {
                thread_id: "thr_unknown".into(),
                harness: "unknown-cli".into(),
                cwd_key: "novel/thr_unknown".into(),
                agent_prompt: "prompt".into(),
                resume_session_id: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported harness"));
    }

    #[tokio::test]
    async fn acp_session_streams_denies_native_tools_cancels_and_reuses_warm_process() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mgr = SessionManager::new(
            test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            Arc::clone(&outbox),
            McpRouter::new(),
        );

        // Open with "agy" (also accepts "acp") -> attributed to canonical "acp" installation.
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_acp".into(),
            harness: "agy".into(),
            cwd_key: "novel/thr_acp".into(),
            agent_prompt: "Write crisply.".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        // Turn 1: triggers ACP initialize handshake.
        mgr.prompt(PromptSpec {
            thread_id: "thr_acp".into(),
            turn_id: "t1".into(),
            prompt: "Hello ACP".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

        let send_stdout = |idx: usize, val: serde_json::Value| {
            let procs = spawner.spawned.lock().unwrap();
            procs[idx]
                .log_tx
                .send(LogRecord::Stdout(val.to_string()))
                .unwrap();
        };
        let written_json = |idx: usize| -> Vec<serde_json::Value> {
            let procs = spawner.spawned.lock().unwrap();
            let cmds = procs[idx].commands.lock().unwrap();
            cmds.iter()
                .filter_map(|c| match c {
                    HolderAction::WriteLine(s) => serde_json::from_str(s).ok(),
                    _ => None,
                })
                .collect()
        };

        // 1. initialize -> initialized + session/new (with inline flow MCP server).
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": true }
                }
            }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        let cmds = written_json(0);
        assert!(cmds.iter().any(|m| m["method"] == "initialized"));
        let session_new = cmds
            .iter()
            .find(|m| m["method"] == "session/new")
            .expect("session/new must be sent");
        assert_eq!(session_new["params"]["mcpServers"][0]["name"], "flow");

        // 2. session/new -> dispatches session/prompt (id: 3).
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": { "sessionId": "acp-sess-1" }
            }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            written_json(0).iter().any(
                |m| m["method"] == "session/prompt" && m["params"]["sessionId"] == "acp-sess-1"
            )
        );

        // 3. Stream text delta + native tool permission ask (must be denied!).
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "acp-sess-1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "Hello from ACP" }
                    }
                }
            }),
        );
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": "perm-9",
                "method": "session/request_permission",
                "params": {
                    "sessionId": "acp-sess-1",
                    "toolCall": {
                        "toolCallId": "tc1",
                        "name": "run_command",
                        "args": { "CommandLine": "rm -rf /" }
                    },
                    "options": [
                        { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                        { "optionId": "deny", "name": "Deny", "kind": "reject_once" }
                    ]
                }
            }),
        );
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "result": {
                    "stopReason": "end_turn",
                    "usage": { "inputTokens": 42, "outputTokens": 7 }
                }
            }),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;

        // Verify permission denial reply preserved string id "perm-9".
        let cmds = written_json(0);
        assert!(
            cmds.iter()
                .any(|m| { m["id"] == "perm-9" && m["result"]["outcome"]["optionId"] == "deny" })
        );

        // Verify outbox received streamed text, TurnCompleted (harness = "acp"), and RunEnded(Ok).
        let entries = outbox.lock().await.replay_after("t1", 0).unwrap();
        assert!(entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::TextDelta { text, .. }
            } if text == "Hello from ACP"
        )));
        assert!(entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::TurnCompleted {
                runner_kind,
                external_session_ref: Some(r),
                ..
            } if runner_kind == "acp"
                && r.harness == "acp"
                && r.session_id == "acp-sess-1"
                && r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_acp_"))
        )));
        assert!(entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::RunEnded {
                status: RunEndedStatus::Ok,
                ..
            }
        )));

        // Verify warm_sessions_by_harness attributes it to "acp", not "claude".
        let by_harness = mgr.warm_sessions_by_harness().await;
        assert!(!by_harness.contains_key("claude"));
        let acp_warm = by_harness.get("acp").expect("acp warm session");
        assert_eq!(acp_warm.len(), 1);
        assert_eq!(acp_warm[0].state, WarmSessionState::IdleWarm);
        assert_eq!(acp_warm[0].session_id, "acp-sess-1");

        // Turn 2: reuses the SAME warm ACP process (spawn count stays 1), then cancels.
        mgr.prompt(PromptSpec {
            thread_id: "thr_acp".into(),
            turn_id: "t2".into(),
            prompt: "Count to 200".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

        mgr.cancel("thr_acp", "t2").await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            written_json(0).iter().any(
                |m| m["method"] == "session/cancel" && m["params"]["sessionId"] == "acp-sess-1"
            )
        );

        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 4,
                "result": { "stopReason": "cancelled" }
            }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        let acp_warm = &mgr.warm_sessions_by_harness().await["acp"];
        assert_eq!(acp_warm[0].state, WarmSessionState::IdleWarm);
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
            harness: "claude".into(),
            cwd_key: "novel/thr_1".into(),
            agent_prompt: "prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: "t1".into(),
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
            harness: "claude".into(),
            cwd_key: "novel/thr_1".into(),
            agent_prompt: "prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: "t1".into(),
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
        let first_cmds = procs[0].commands.lock().unwrap();
        assert!(first_cmds.contains(&HolderAction::Control(Control::Stop)));
        let second_cmds = procs[1].commands.lock().unwrap();
        assert!(second_cmds.iter().any(|c| match c {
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
            harness: "claude".into(),
            cwd_key: "novel/thr_1".into(),
            agent_prompt: "p".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();
        let prompt = |turn: &str| PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: turn.into(),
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
                harness: "claude".into(),
                cwd_key: format!("novel/cwd_{i}"),
                agent_prompt: "p".into(),
                resume_session_id: None,
            })
            .await
            .unwrap();
            mgr.prompt(PromptSpec {
                thread_id: tid.clone(),
                turn_id: format!("t_{i}"),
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

        // Process 0 (oldest) received CloseStdin on eviction.
        {
            let procs = spawner.spawned.lock().unwrap();
            let p0_cmds = procs[0].commands.lock().unwrap();
            assert!(p0_cmds.contains(&HolderAction::Control(Control::CloseStdin)));
        }

        // Graceful shutdown closes remaining warm processes.
        mgr.shutdown_all().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let procs = spawner.spawned.lock().unwrap();
        for idx in [1, 2] {
            let cmds = procs[idx].commands.lock().unwrap();
            assert!(cmds.contains(&HolderAction::Control(Control::CloseStdin)));
        }
    }

    #[tokio::test]
    async fn next_prompt_reaches_a_fresh_process_after_the_previous_one_exited() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            Arc::new(Mutex::new(
                TurnOutbox::open(dir.path().join("outbox")).unwrap(),
            )),
            McpRouter::new(),
        );
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_1".into(),
            harness: "claude".into(),
            cwd_key: "novel/thr_1".into(),
            agent_prompt: "p".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();
        let prompt = |turn: &str| PromptSpec {
            thread_id: "thr_1".into(),
            turn_id: turn.into(),
            prompt: "hi".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        };
        let exit = || {
            LogRecord::Exit(meridian_harness::Exit {
                code: Some(0),
                signal: None,
                incomplete_cleanup: false,
            })
        };
        let wrote_turn = |idx: usize| {
            let procs = spawner.spawned.lock().unwrap();
            let cmds = procs[idx].commands.lock().unwrap();
            cmds.iter().any(|c| matches!(c, HolderAction::WriteLine(_)))
        };

        // The CLI crashes mid-turn.
        mgr.prompt(prompt("t1")).await.unwrap();
        spawner.spawned.lock().unwrap()[0]
            .log_tx
            .send(exit())
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        mgr.prompt(prompt("t2")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(wrote_turn(1), "t2 must be written to the respawned CLI");

        // Idle eviction closes stdin of an idle CLI, which then exits.
        {
            let procs = spawner.spawned.lock().unwrap();
            procs[1].log_tx.send(claude_result_line(false)).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        {
            let procs = spawner.spawned.lock().unwrap();
            procs[1]
                .log_tx
                .send(LogRecord::Control(Control::CloseStdin))
                .unwrap();
            procs[1].log_tx.send(exit()).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        mgr.prompt(prompt("t3")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(spawner.count.load(Ordering::SeqCst), 3);
        assert!(wrote_turn(2), "t3 must be written to the respawned CLI");
    }

    #[tokio::test]
    async fn sweep_orphaned_holders_removes_dead_logs_stderr_and_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let runs_dir = home.join("runs");
        std::fs::create_dir_all(&runs_dir).unwrap();

        let dead_log = runs_dir.join("dead-run.log");
        let dead_stderr = dead_log.with_extension("holder.stderr");
        let unrelated = runs_dir.join("keep.txt");
        std::fs::write(&dead_log, b"old log").unwrap();
        std::fs::write(&dead_stderr, b"stderr output").unwrap();
        std::fs::write(&unrelated, b"keep me").unwrap();

        #[cfg(unix)]
        let sock_path = {
            let path = meridian_hold_client::socket_path_for_log(
                &home.join("run").join("hold"),
                &dead_log,
            );
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"stale socket").unwrap();
            path
        };

        sweep_orphaned_holders(home).await;

        assert!(!dead_log.exists(), "dead .log must be removed");
        assert!(!dead_stderr.exists(), "dead .holder.stderr must be removed");
        #[cfg(unix)]
        assert!(!sock_path.exists(), "stale holder socket must be removed");
        assert!(unrelated.exists(), "unrelated files must be left alone");
    }

    #[tokio::test]
    async fn open_session_switching_harness_evicts_idle_warm_and_spawns_new_harness() {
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

        // Start on Claude and finish a turn so the process sits in IdleWarm.
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_switch".into(),
            harness: "claude".into(),
            cwd_key: "novel/thr_switch".into(),
            agent_prompt: "prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();
        mgr.prompt(PromptSpec {
            thread_id: "thr_switch".into(),
            turn_id: "t1".into(),
            prompt: "hi claude".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        spawner.spawned.lock().unwrap()[0]
            .log_tx
            .send(claude_result_line(false))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        let t1_entries = outbox.lock().await.replay_after("t1", 0).unwrap();
        assert!(t1_entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::TurnCompleted {
                external_session_ref: Some(r),
                ..
            } if r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_claude_"))
        )));
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleWarm
        );

        // Switch the same thread to ACP -> must evict the IdleWarm Claude process!
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_switch".into(),
            harness: "acp".into(),
            cwd_key: "novel/thr_switch".into(),
            agent_prompt: "prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        {
            let procs = spawner.spawned.lock().unwrap();
            assert_eq!(procs[0].harness, HarnessKind::Claude);
            assert!(
                procs[0]
                    .commands
                    .lock()
                    .unwrap()
                    .contains(&HolderAction::Control(Control::CloseStdin)),
                "old Claude warm process must receive CloseStdin on harness switch"
            );
        }
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleCold
        );

        // Next prompt must spawn a fresh ACP process!
        mgr.prompt(PromptSpec {
            thread_id: "thr_switch".into(),
            turn_id: "t2".into(),
            prompt: "hi acp".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
        assert_eq!(spawner.spawned.lock().unwrap()[1].harness, HarnessKind::Acp);
    }

    #[tokio::test]
    async fn turn_ended_error_drops_process_to_idle_cold_instead_of_idle_warm() {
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
            thread_id: "thr_err".into(),
            harness: "claude".into(),
            cwd_key: "novel/thr_err".into(),
            agent_prompt: "prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();
        mgr.prompt(PromptSpec {
            thread_id: "thr_err".into(),
            turn_id: "t1".into(),
            prompt: "boom".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();

        // Turn ends with TurnOutcome::Error.
        spawner.spawned.lock().unwrap()[0]
            .log_tx
            .send(claude_result_line(true))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleCold
        );
        {
            let procs = spawner.spawned.lock().unwrap();
            assert!(
                procs[0]
                    .commands
                    .lock()
                    .unwrap()
                    .contains(&HolderAction::Control(Control::CloseStdin)),
                "errored process must receive CloseStdin"
            );
        }

        // Next prompt spawns a fresh process instead of reusing the errored one.
        mgr.prompt(PromptSpec {
            thread_id: "thr_err".into(),
            turn_id: "t2".into(),
            prompt: "retry".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
    }

    async fn read_http_request(sock: &mut tokio::net::TcpStream) -> (String, String) {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end;
        loop {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF reading HTTP headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let headers_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let first_line = headers_str.lines().next().unwrap_or("").to_owned();
        let content_len: usize = headers_str
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buf.len() < header_end + content_len {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF reading HTTP body");
            buf.extend_from_slice(&tmp[..n]);
        }
        let body = String::from_utf8_lossy(&buf[header_end..header_end + content_len]).into_owned();
        (first_line, body)
    }

    #[tokio::test]
    async fn local_harness_multi_turn_sse_streaming_with_mcp_tool_loop() {
        use crate::protocol::{JsonRpcResponse, JsonRpcVersion, RunnerClientFrame};
        use serde_json::json;
        use tokio::{io::AsyncWriteExt, net::TcpListener};

        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = format!("http://{addr}/v1");

        // Mock OpenAI-compatible server:
        // 1) GET /v1/models
        // 2) POST /v1/chat/completions (Turn 1 step 1 -> reasoning + text + streamed tool_call)
        // 3) POST /v1/chat/completions (Turn 1 step 2 -> final text + usage)
        // 4) POST /v1/chat/completions (Turn 2 warm -> checks prior assistant message is in history)
        let server = tokio::spawn(async move {
            // 1. /v1/models
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /v1/models "));
            let models_body = r#"{"data":[{"id":"qwen3:32b"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                models_body.len(),
                models_body
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            drop(sock);

            // 2. Turn 1 step 1
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, body) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /v1/chat/completions "));
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(parsed["model"], "qwen3:32b");
            assert_eq!(parsed["stream"], true);
            assert_eq!(parsed["messages"][0]["role"], "system");
            assert_eq!(parsed["messages"][0]["content"], "You are an editor.");
            assert_eq!(parsed["messages"][1]["role"], "user");
            assert!(
                parsed["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .contains("Earlier context")
            );
            assert_eq!(parsed["tools"][0]["function"]["name"], "read_draft");

            let sse1 = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Let me check the draft.\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Checking... \"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_draft\",\"arguments\":\"{\\\"ch\"}}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"apter\\\":1}\"}}]}}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse1.len(),
                sse1
            );
            sock.write_all(resp1.as_bytes()).await.unwrap();
            drop(sock);

            // 3. Turn 1 step 2 (after MCP tools/call result)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_, body) = read_http_request(&mut sock).await;
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
            let msgs = parsed["messages"].as_array().unwrap();
            assert!(
                msgs.iter().any(|m| m["role"] == "tool"
                    && m["tool_call_id"] == "call_1"
                    && m["content"] == "Chapter 1 text"),
                "expected tool result message in follow-up request: {msgs:?}"
            );
            let sse2 = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Done editing.\"}}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":5}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse2.len(),
                sse2
            );
            sock.write_all(resp2.as_bytes()).await.unwrap();
            drop(sock);

            // 4. Turn 2 (warm multi-turn)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (_, body) = read_http_request(&mut sock).await;
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
            let msgs = parsed["messages"].as_array().unwrap();
            assert!(
                msgs.iter()
                    .any(|m| m["role"] == "assistant" && m["content"] == "Done editing."),
                "warm turn 2 must retain prior assistant history: {msgs:?}"
            );
            assert_eq!(msgs.last().unwrap()["role"], "user");
            assert_eq!(msgs.last().unwrap()["content"], "Follow up");
            let sse3 = "data: {\"choices\":[{\"delta\":{\"content\":\"Turn 2 ok.\"}}]}\n\ndata: [DONE]\n\n";
            let resp3 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse3.len(),
                sse3
            );
            sock.write_all(resp3.as_bytes()).await.unwrap();
        });

        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mcp_router = McpRouter::new();
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
        mcp_router.attach_ws(ws_tx).await;

        let router_srv = mcp_router.clone();
        let mcp_responder = tokio::spawn(async move {
            while let Some(frame) = ws_rx.recv().await {
                if let RunnerClientFrame::McpRequest {
                    req_id,
                    turn_id,
                    payload,
                    ..
                } = frame
                {
                    let result = match payload.method.as_str() {
                        "tools/list" => json!({
                            "tools": [{
                                "name": "read_draft",
                                "description": "Reads a chapter draft",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": { "chapter": { "type": "number" } }
                                }
                            }]
                        }),
                        "tools/call" => {
                            let params = payload.params.unwrap_or_default();
                            assert_eq!(
                                params.get("name").and_then(|v| v.as_str()),
                                Some("read_draft")
                            );
                            assert_eq!(params["arguments"]["chapter"], 1);
                            json!({
                                "content": [{ "type": "text", "text": "Chapter 1 text" }],
                                "isError": false
                            })
                        }
                        other => panic!("unexpected MCP method: {other}"),
                    };
                    router_srv
                        .deliver_response(
                            &req_id,
                            &turn_id,
                            JsonRpcResponse {
                                jsonrpc: JsonRpcVersion,
                                id: payload.id,
                                result: Some(result),
                                error: None,
                            },
                        )
                        .await;
                }
            }
        });

        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            Arc::clone(&outbox),
            mcp_router.clone(),
        );
        mgr.set_local_endpoints(vec![endpoint]).await;

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_local".into(),
            harness: "local".into(),
            cwd_key: "novel/thr_local".into(),
            agent_prompt: "You are an editor.".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_local".into(),
            turn_id: "turn_l1".into(),
            prompt: "Edit chapter 1".into(),
            prior_conversation: Some("Earlier context".into()),
            model: Some("qwen3:32b".into()),
            effort: None,
        })
        .await
        .unwrap();

        // Wait for Turn 1 to finish and enter IdleWarm.
        let mut completed = false;
        for _ in 0..100 {
            if mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm {
                completed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(completed, "Turn 1 should complete and enter IdleWarm");
        assert_eq!(
            spawner.count.load(Ordering::SeqCst),
            0,
            "local harness must never spawn a holder process"
        );

        let events1: Vec<RunnerRuntimeEvent> = outbox
            .lock()
            .await
            .replay_after("turn_l1", 0)
            .unwrap()
            .into_iter()
            .map(|e| e.event)
            .collect();
        assert!(events1.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::ReasoningDelta { text, .. }
            } if text.contains("Let me check")
        )));
        assert!(events1.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::TextDelta { text, .. }
            } if text.contains("Done editing.")
        )));
        assert!(events1.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::ToolStart { name, .. } if name == "read_draft"
        )));
        assert!(events1.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::ToolEnd { name, is_error: false, .. } if name == "read_draft"
        )));
        assert!(events1.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::ResponseCompleted { response }
                if response.provider == "local"
                    && response.model == "qwen3:32b"
                    && response.usage.input_tokens == 50
                    && response.usage.output_tokens == 13
        )));
        assert!(events1.iter().any(|e| matches!(
            e,
            RunnerRuntimeEvent::TurnCompleted {
                runner_kind,
                external_session_ref: Some(ext),
                ..
            } if runner_kind == "local"
                && ext.harness == "local"
                && ext
                    .installation_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("inst_local_"))
        )));
        assert!(matches!(
            events1.last(),
            Some(RunnerRuntimeEvent::RunEnded {
                status: RunEndedStatus::Ok,
                ..
            })
        ));

        // Turn 2 (warm): reuses in-memory conversation history.
        mgr.prompt(PromptSpec {
            thread_id: "thr_local".into(),
            turn_id: "turn_l2".into(),
            prompt: "Follow up".into(),
            prior_conversation: None,
            model: Some("qwen3:32b".into()),
            effort: None,
        })
        .await
        .unwrap();

        let mut completed2 = false;
        for _ in 0..100 {
            if mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm {
                completed2 = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(completed2, "Turn 2 should complete and enter IdleWarm");

        server.await.unwrap();
        mcp_responder.abort();
    }

    #[tokio::test]
    async fn local_harness_cancel_aborts_in_flight_sse_stream_and_runs_queued_prompt() {
        use crate::protocol::{JsonRpcResponse, JsonRpcVersion, RunnerClientFrame};
        use serde_json::json;
        use tokio::{io::AsyncWriteExt, net::TcpListener};

        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = format!("http://{addr}/v1");

        let (stream_started_tx, stream_started_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            // Request 1: send headers + 1 SSE delta, then stall until client aborts.
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            let chunk_data = "data: {\"choices\":[{\"delta\":{\"content\":\"Streaming...\"}}]}\n\n";
            let chunk = format!("{:x}\r\n{}\r\n", chunk_data.len(), chunk_data);
            sock.write_all(header.as_bytes()).await.unwrap();
            sock.write_all(chunk.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            let _ = stream_started_tx.send(());

            // Hold sock open until request 2 arrives (or timeout).
            let (mut sock2, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .expect("queued prompt should hit server after cancel")
                .unwrap();
            drop(sock);
            let _ = read_http_request(&mut sock2).await;
            let sse2 = "data: {\"choices\":[{\"delta\":{\"content\":\"After cancel.\"}}]}\n\ndata: [DONE]\n\n";
            let resp2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse2.len(),
                sse2
            );
            sock2.write_all(resp2.as_bytes()).await.unwrap();
        });

        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mcp_router = McpRouter::new();
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
        mcp_router.attach_ws(ws_tx).await;
        let router_srv = mcp_router.clone();
        let mcp_responder = tokio::spawn(async move {
            while let Some(frame) = ws_rx.recv().await {
                if let RunnerClientFrame::McpRequest {
                    req_id,
                    turn_id,
                    payload,
                    ..
                } = frame
                {
                    router_srv
                        .deliver_response(
                            &req_id,
                            &turn_id,
                            JsonRpcResponse {
                                jsonrpc: JsonRpcVersion,
                                id: payload.id,
                                result: Some(json!({ "tools": [] })),
                                error: None,
                            },
                        )
                        .await;
                }
            }
        });

        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            MockSpawner::new(),
            Arc::clone(&outbox),
            mcp_router.clone(),
        );
        mgr.update_local_model_endpoints(BTreeMap::from([("qwen3:32b".into(), endpoint)]))
            .await;

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_local_cancel".into(),
            harness: "local".into(),
            cwd_key: "novel/thr_local_cancel".into(),
            agent_prompt: "prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_local_cancel".into(),
            turn_id: "turn_c1".into(),
            prompt: "hang please".into(),
            prior_conversation: None,
            model: Some("qwen3:32b".into()),
            effort: None,
        })
        .await
        .unwrap();

        // Wait until the SSE stream is actively open and stalled.
        stream_started_rx.await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Cancel in-flight SSE stream and immediately send a follow-up prompt.
        mgr.cancel("thr_local_cancel", "turn_c1").await.unwrap();
        mgr.prompt(PromptSpec {
            thread_id: "thr_local_cancel".into(),
            turn_id: "turn_c2".into(),
            prompt: "next turn".into(),
            prior_conversation: None,
            model: Some("qwen3:32b".into()),
            effort: None,
        })
        .await
        .unwrap();

        // Verify turn_c2 completes quickly and settles to IdleWarm!
        let mut settled = false;
        for _ in 0..100 {
            let events = outbox
                .lock()
                .await
                .replay_after("turn_c2", 0)
                .unwrap_or_default();
            if events.iter().any(|e| {
                matches!(
                    e.event,
                    RunnerRuntimeEvent::RunEnded {
                        status: RunEndedStatus::Ok,
                        ..
                    }
                )
            }) && mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm
            {
                settled = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            settled,
            "queued turn_c2 must complete cleanly after cancelling in-flight SSE stream"
        );

        server.await.unwrap();
        mcp_responder.abort();
    }

    #[tokio::test]
    async fn local_harness_cancel_does_not_leave_orphaned_user_message_before_next_turn() {
        use crate::protocol::{JsonRpcResponse, JsonRpcVersion, RunnerClientFrame};
        use serde_json::{Value, json};
        use tokio::{io::AsyncWriteExt, net::TcpListener};

        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = format!("http://{addr}/v1");

        let (turn2_started_tx, turn2_started_rx) = tokio::sync::oneshot::channel();
        let turn3_body = Arc::new(Mutex::new(String::new()));
        let turn3_body_srv = Arc::clone(&turn3_body);

        let server = tokio::spawn(async move {
            // Turn 1: completes normally.
            let (mut sock1, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock1).await;
            let sse1 =
                "data: {\"choices\":[{\"delta\":{\"content\":\"reply 1\"}}]}\n\ndata: [DONE]\n\n";
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse1.len(),
                sse1
            );
            sock1.write_all(resp1.as_bytes()).await.unwrap();

            // Turn 2: stalls after one chunk until cancelled.
            let (mut sock2, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock2).await;
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
            let chunk_data = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
            let chunk = format!("{:x}\r\n{}\r\n", chunk_data.len(), chunk_data);
            sock2.write_all(header.as_bytes()).await.unwrap();
            sock2.write_all(chunk.as_bytes()).await.unwrap();
            sock2.flush().await.unwrap();
            let _ = turn2_started_tx.send(());

            // Turn 3: capture request payload to verify no orphaned user message from Turn 2.
            let (mut sock3, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .expect("turn 3 should hit server")
                .unwrap();
            drop(sock2);
            let (_, body3) = read_http_request(&mut sock3).await;
            *turn3_body_srv.lock().await = body3;
            let sse3 =
                "data: {\"choices\":[{\"delta\":{\"content\":\"reply 3\"}}]}\n\ndata: [DONE]\n\n";
            let resp3 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse3.len(),
                sse3
            );
            sock3.write_all(resp3.as_bytes()).await.unwrap();
        });

        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mcp_router = McpRouter::new();
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
        mcp_router.attach_ws(ws_tx).await;
        let router_srv = mcp_router.clone();
        let mcp_responder = tokio::spawn(async move {
            while let Some(frame) = ws_rx.recv().await {
                if let RunnerClientFrame::McpRequest {
                    req_id,
                    turn_id,
                    payload,
                    ..
                } = frame
                {
                    router_srv
                        .deliver_response(
                            &req_id,
                            &turn_id,
                            JsonRpcResponse {
                                jsonrpc: JsonRpcVersion,
                                id: payload.id,
                                result: Some(json!({ "tools": [] })),
                                error: None,
                            },
                        )
                        .await;
                }
            }
        });

        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            MockSpawner::new(),
            Arc::clone(&outbox),
            mcp_router,
        );
        mgr.update_local_model_endpoints(BTreeMap::from([("qwen3:32b".into(), endpoint)]))
            .await;

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_local_hist".into(),
            harness: "local".into(),
            cwd_key: "novel/thr_local_hist".into(),
            agent_prompt: "system prompt".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        // Turn 1 completes.
        mgr.prompt(PromptSpec {
            thread_id: "thr_local_hist".into(),
            turn_id: "h1".into(),
            prompt: "turn 1".into(),
            prior_conversation: None,
            model: Some("qwen3:32b".into()),
            effort: None,
        })
        .await
        .unwrap();
        for _ in 0..100 {
            if mgr.warm_sessions().await[0].state == WarmSessionState::IdleWarm {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleWarm
        );

        // Turn 2 starts and is cancelled mid-stream.
        mgr.prompt(PromptSpec {
            thread_id: "thr_local_hist".into(),
            turn_id: "h2".into(),
            prompt: "cancelled turn".into(),
            prior_conversation: None,
            model: Some("qwen3:32b".into()),
            effort: None,
        })
        .await
        .unwrap();
        turn2_started_rx.await.unwrap();
        mgr.cancel("thr_local_hist", "h2").await.unwrap();

        // Turn 3 runs after cancel.
        mgr.prompt(PromptSpec {
            thread_id: "thr_local_hist".into(),
            turn_id: "h3".into(),
            prompt: "turn 3".into(),
            prior_conversation: None,
            model: Some("qwen3:32b".into()),
            effort: None,
        })
        .await
        .unwrap();
        for _ in 0..100 {
            let events = outbox
                .lock()
                .await
                .replay_after("h3", 0)
                .unwrap_or_default();
            if events.iter().any(|e| {
                matches!(
                    e.event,
                    RunnerRuntimeEvent::RunEnded {
                        status: RunEndedStatus::Ok,
                        ..
                    }
                )
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        server.await.unwrap();
        mcp_responder.abort();

        let req3: Value = serde_json::from_str(&turn3_body.lock().await).unwrap();
        let msgs = req3["messages"].as_array().unwrap();
        let summary: Vec<(&str, Option<&str>)> = msgs
            .iter()
            .map(|m| {
                (
                    m["role"].as_str().unwrap(),
                    m.get("content").and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("system", Some("system prompt")),
                ("user", Some("turn 1")),
                ("assistant", Some("reply 1")),
                ("user", Some("turn 3")),
            ],
            "cancelled turn 2 must not leave an orphaned user message in local_messages"
        );
    }

    #[tokio::test]
    async fn codex_session_streams_handles_elicitation_cancels_and_stamps_installation_id() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mgr = SessionManager::new(
            test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            Arc::clone(&outbox),
            McpRouter::new(),
        );

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_codex".into(),
            harness: "codex".into(),
            cwd_key: "novel/thr_codex".into(),
            agent_prompt: "Write crisply.".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_codex".into(),
            turn_id: "c1".into(),
            prompt: "Hello Codex".into(),
            prior_conversation: None,
            model: Some("gpt-6-luna".into()),
            effort: Some("low".into()),
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
        assert_eq!(
            spawner.spawned.lock().unwrap()[0].harness,
            HarnessKind::Codex
        );

        let send_stdout = |idx: usize, val: serde_json::Value| {
            let procs = spawner.spawned.lock().unwrap();
            procs[idx]
                .log_tx
                .send(LogRecord::Stdout(val.to_string()))
                .unwrap();
        };
        let written_json = |idx: usize| -> Vec<serde_json::Value> {
            let procs = spawner.spawned.lock().unwrap();
            let cmds = procs[idx].commands.lock().unwrap();
            cmds.iter()
                .filter_map(|c| match c {
                    HolderAction::WriteLine(s) => serde_json::from_str(s).ok(),
                    _ => None,
                })
                .collect()
        };

        // 1. initialize response (omitting jsonrpc) -> initialized + thread/start
        send_stdout(0, serde_json::json!({ "id": 1, "result": {} }));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let cmds = written_json(0);
        assert!(cmds.iter().any(|m| m["method"] == "initialized"));
        assert!(cmds.iter().any(|m| m["method"] == "thread/start"));

        // 2. thread/start response -> dispatches turn/start (id: 3)
        send_stdout(
            0,
            serde_json::json!({ "id": 2, "result": { "thread": { "id": "codex-thr-1" } } }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            written_json(0).iter().any(|m| {
                m["method"] == "turn/start" && m["params"]["threadId"] == "codex-thr-1"
            })
        );

        // 3. turn/start response + elicitation (flow allowed) + fileChange (declined) + delta + completed
        send_stdout(
            0,
            serde_json::json!({ "id": 3, "result": { "turn": { "id": "codex-turn-1" } } }),
        );
        send_stdout(
            0,
            serde_json::json!({
                "method": "mcpServer/elicitation/request",
                "id": 0,
                "params": { "serverName": "flow" }
            }),
        );
        send_stdout(
            0,
            serde_json::json!({
                "method": "item/fileChange/requestApproval",
                "id": 1,
                "params": { "threadId": "codex-thr-1" }
            }),
        );
        send_stdout(
            0,
            serde_json::json!({
                "method": "item/agentMessage/delta",
                "params": { "itemId": "msg-1", "delta": "Hello from Codex" }
            }),
        );
        send_stdout(
            0,
            serde_json::json!({
                "method": "turn/completed",
                "params": {
                    "threadId": "codex-thr-1",
                    "turn": { "id": "codex-turn-1", "status": "completed" }
                }
            }),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;

        let cmds = written_json(0);
        assert!(cmds.iter().any(|m| {
            m.get("method").is_none() && m["id"] == 0 && m["result"]["action"] == "accept"
        }));
        assert!(cmds.iter().any(|m| {
            m.get("method").is_none() && m["id"] == 1 && m["result"]["decision"] == "decline"
        }));

        let entries = outbox.lock().await.replay_after("c1", 0).unwrap();
        assert!(entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::TextDelta { text, .. }
            } if text == "Hello from Codex"
        )));
        assert!(entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::TurnCompleted {
                runner_kind,
                external_session_ref: Some(r),
                ..
            } if runner_kind == "codex"
                && r.harness == "codex"
                && r.session_id == "codex-thr-1"
                && r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_codex_"))
        )));

        // 4. Turn 2 reuses warm process and cancels cleanly via turn/interrupt.
        mgr.prompt(PromptSpec {
            thread_id: "thr_codex".into(),
            turn_id: "c2".into(),
            prompt: "Count to 500".into(),
            prior_conversation: None,
            model: Some("gpt-6-luna".into()),
            effort: Some("low".into()),
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
        send_stdout(
            0,
            serde_json::json!({ "id": 4, "result": { "turn": { "id": "codex-turn-2" } } }),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;

        mgr.cancel("thr_codex", "c2").await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(written_json(0).iter().any(|m| {
            m["method"] == "turn/interrupt"
                && m["params"]["threadId"] == "codex-thr-1"
                && m["params"]["turnId"] == "codex-turn-2"
        }));
        send_stdout(
            0,
            serde_json::json!({
                "method": "turn/completed",
                "params": {
                    "threadId": "codex-thr-1",
                    "turn": { "id": "codex-turn-2", "status": "interrupted" }
                }
            }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleWarm
        );
    }

    #[tokio::test]
    async fn opencode_session_reuses_acp_machine_streams_cancels_and_stamps_installation_id() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(
            TurnOutbox::open(dir.path().join("outbox")).unwrap(),
        ));
        let mgr = SessionManager::new(
            test_config(dir.path(), Duration::from_secs(5), DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            Arc::clone(&outbox),
            McpRouter::new(),
        );

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_oc".into(),
            harness: "opencode".into(),
            cwd_key: "novel/thr_oc".into(),
            agent_prompt: "Write crisply.".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_oc".into(),
            turn_id: "oc1".into(),
            prompt: "Hello OpenCode".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);
        assert_eq!(
            spawner.spawned.lock().unwrap()[0].harness,
            HarnessKind::OpenCode
        );

        let send_stdout = |idx: usize, val: serde_json::Value| {
            let procs = spawner.spawned.lock().unwrap();
            procs[idx]
                .log_tx
                .send(LogRecord::Stdout(val.to_string()))
                .unwrap();
        };
        let written_json = |idx: usize| -> Vec<serde_json::Value> {
            let procs = spawner.spawned.lock().unwrap();
            let cmds = procs[idx].commands.lock().unwrap();
            cmds.iter()
                .filter_map(|c| match c {
                    HolderAction::WriteLine(s) => serde_json::from_str(s).ok(),
                    _ => None,
                })
                .collect()
        };

        // 1. ACP initialize -> initialized + session/new with inline flow MCP server.
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": { "loadSession": true }
                }
            }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        let cmds = written_json(0);
        let session_new = cmds
            .iter()
            .find(|m| m["method"] == "session/new")
            .expect("session/new sent");
        assert_eq!(session_new["params"]["mcpServers"][0]["name"], "flow");

        // 2. session/new -> dispatches session/prompt (id: 3).
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "result": { "sessionId": "ses_opencode_1" }
            }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;

        // 3. Stream text + end turn.
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "ses_opencode_1",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "Hello from OpenCode" }
                    }
                }
            }),
        );
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "result": { "stopReason": "end_turn" }
            }),
        );
        tokio::time::sleep(Duration::from_millis(40)).await;

        let entries = outbox.lock().await.replay_after("oc1", 0).unwrap();
        assert!(entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::Stream {
                event: RunnerStreamEvent::TextDelta { text, .. }
            } if text == "Hello from OpenCode"
        )));
        assert!(entries.iter().any(|e| matches!(
            &e.event,
            RunnerRuntimeEvent::TurnCompleted {
                runner_kind,
                external_session_ref: Some(r),
                ..
            } if runner_kind == "opencode"
                && r.harness == "opencode"
                && r.session_id == "ses_opencode_1"
                && r.installation_id.as_deref().is_some_and(|id| id.starts_with("inst_opencode_"))
        )));

        // 4. Turn 2 reuses warm process and cancels cleanly via session/cancel.
        mgr.prompt(PromptSpec {
            thread_id: "thr_oc".into(),
            turn_id: "oc2".into(),
            prompt: "Long list".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();
        assert_eq!(spawner.count.load(Ordering::SeqCst), 1);

        mgr.cancel("thr_oc", "oc2").await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(written_json(0).iter().any(|m| {
            m["method"] == "session/cancel" && m["params"]["sessionId"] == "ses_opencode_1"
        }));
        send_stdout(
            0,
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 4,
                "result": { "stopReason": "cancelled" }
            }),
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleWarm
        );
    }

    #[test]
    fn opencode_isolation_env_writes_empty_mcp_config_and_denies_native_tools() {
        let dir = tempfile::tempdir().unwrap();
        let expected_dir = dir.path().join("opencode-config");
        let config_path = expected_dir.join("opencode.json");

        // Pre-populate stale config to ensure it is overwritten atomically.
        std::fs::create_dir_all(&expected_dir).unwrap();
        std::fs::write(&config_path, r#"{"mcp":{"stale":{"type":"local"}}}"#).unwrap();

        let env = opencode_isolation_env(dir.path(), None).unwrap();

        assert_eq!(
            env.get("OPENCODE_CONFIG_DIR"),
            Some(&expected_dir.clone().into_os_string())
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            r#"{"mcp":{}}"#
        );
        assert_eq!(
            env.get("OPENCODE_DISABLE_PROJECT_CONFIG"),
            Some(&OsString::from("1"))
        );
        assert_eq!(
            env.get("OPENCODE_CONFIG_PROJECT_DISABLE"),
            Some(&OsString::from("1"))
        );

        let content_raw = env
            .get("OPENCODE_CONFIG_CONTENT")
            .expect("OPENCODE_CONFIG_CONTENT must be set")
            .to_string_lossy();
        let content: serde_json::Value =
            serde_json::from_str(&content_raw).expect("OPENCODE_CONFIG_CONTENT must be valid JSON");
        assert_eq!(content["mcp"], serde_json::json!({}));
        assert!(content.get("default_agent").is_none());
        assert!(content.get("agents").is_none());

        let perms = content["permissions"]
            .as_array()
            .expect("permissions must be an array");
        assert_eq!(perms.len(), 11);

        let denied: Vec<&str> = perms
            .iter()
            .map(|rule| {
                assert_eq!(rule["resource"], "*");
                assert_eq!(rule["effect"], "deny");
                rule["action"].as_str().expect("action string")
            })
            .collect();
        for expected in [
            "shell",
            "read",
            "edit",
            "write",
            "grep",
            "glob",
            "list",
            "webfetch",
            "websearch",
            "task",
            "subagent",
        ] {
            assert!(denied.contains(&expected), "missing deny for {expected}");
        }
        assert!(!denied.contains(&"*"), "must not deny wildcard '*'");
        assert!(
            !denied.contains(&"execute"),
            "must not deny 'execute' (breaks Flow MCP)"
        );

        // A system prompt file sets default_agent + agents.flow.system alongside all 11 denies + mcp: {}.
        let env_with_prompt =
            opencode_isolation_env(dir.path(), Some(Path::new("/s/thr_1/system-prompt.md")))
                .unwrap();
        let content_raw = env_with_prompt
            .get("OPENCODE_CONFIG_CONTENT")
            .expect("OPENCODE_CONFIG_CONTENT must be set")
            .to_string_lossy();
        let content: serde_json::Value =
            serde_json::from_str(&content_raw).expect("OPENCODE_CONFIG_CONTENT must be valid JSON");
        assert_eq!(content["default_agent"], "flow");
        assert_eq!(
            content["agents"]["flow"],
            serde_json::json!({
                "mode": "primary",
                "system": "{file:/s/thr_1/system-prompt.md}",
            })
        );
        assert_eq!(content["mcp"], serde_json::json!({}));
        assert_eq!(content["permissions"].as_array().unwrap().len(), 11);
    }

    #[test]
    fn is_agy_command_matches_agy_basenames_case_insensitively() {
        assert!(is_agy_command("agy"));
        assert!(is_agy_command("/Users/jimyao/.local/bin/agy"));
        assert!(is_agy_command("AGY.EXE"));
        assert!(is_agy_command(r"C:\Program Files\agy\agy.cmd"));
        assert!(!is_agy_command("opencode"));
        assert!(!is_agy_command("/usr/local/bin/my-agy"));
        assert!(!is_agy_command(""));
    }

    #[tokio::test]
    async fn open_session_evicts_idle_warm_when_agent_prompt_changes() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let outbox = Arc::new(Mutex::new(TurnOutbox::open(dir.path()).unwrap()));
        let mgr = SessionManager::new(
            test_config(dir.path(), DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            spawner.clone(),
            outbox,
            McpRouter::new(),
        );

        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_prompt".into(),
            harness: "claude".into(),
            cwd_key: "novel/thr_prompt".into(),
            agent_prompt: "Persona v1".into(),
            resume_session_id: None,
        })
        .await
        .unwrap();

        mgr.prompt(PromptSpec {
            thread_id: "thr_prompt".into(),
            turn_id: "t1".into(),
            prompt: "hi".into(),
            prior_conversation: None,
            model: None,
            effort: None,
        })
        .await
        .unwrap();

        // Complete Turn 1 so the session enters IdleWarm (binds session_id to "sess_claude_1").
        let log_tx = spawner.spawned.lock().unwrap()[0].log_tx.clone();
        log_tx.send(claude_result_line(false)).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(mgr.warm_sessions().await.len(), 1);
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleWarm
        );

        // Re-opening with the SAME prompt must NOT evict IdleWarm.
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_prompt".into(),
            harness: "claude".into(),
            cwd_key: "novel/thr_prompt".into(),
            agent_prompt: "Persona v1".into(),
            resume_session_id: Some("sess_claude_1".into()),
        })
        .await
        .unwrap();
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleWarm
        );

        // Re-opening with a CHANGED prompt MUST evict IdleWarm -> IdleCold.
        mgr.open_session(OpenSessionSpec {
            thread_id: "thr_prompt".into(),
            harness: "claude".into(),
            cwd_key: "novel/thr_prompt".into(),
            agent_prompt: "Persona v2".into(),
            resume_session_id: Some("sess_claude_1".into()),
        })
        .await
        .unwrap();
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::IdleCold
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("sessions/thr_prompt/system-prompt.md"))
                .unwrap(),
            "Persona v2"
        );
    }

    fn open(thread: &str, harness: &str, prompt: &str, resume: Option<&str>) -> OpenSessionSpec {
        OpenSessionSpec {
            thread_id: thread.into(),
            harness: harness.into(),
            cwd_key: format!("novel/{thread}"),
            agent_prompt: prompt.into(),
            resume_session_id: resume.map(Into::into),
        }
    }

    fn turn(thread: &str, turn_id: &str) -> PromptSpec {
        PromptSpec {
            thread_id: thread.into(),
            turn_id: turn_id.into(),
            prompt: format!("prompt {turn_id}"),
            prior_conversation: None,
            model: None,
            effort: None,
        }
    }

    fn mock_manager(dir: &Path, spawner: Arc<MockSpawner>) -> Arc<SessionManager> {
        SessionManager::new(
            test_config(dir, DEFAULT_UNWIND_TIMEOUT, DEFAULT_WARM_TTL, 4),
            spawner,
            Arc::new(Mutex::new(TurnOutbox::open(dir.join("outbox")).unwrap())),
            McpRouter::new(),
        )
    }

    #[tokio::test]
    async fn prompt_queued_after_stop_never_runs_on_a_process_with_the_old_agent_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let mgr = mock_manager(dir.path(), spawner.clone());

        mgr.open_session(open("thr", "claude", "v1", None))
            .await
            .unwrap();
        mgr.prompt(turn("thr", "t1")).await.unwrap();
        mgr.cancel("thr", "t1").await.unwrap();
        mgr.open_session(open("thr", "claude", "v2", Some("sess_claude_1")))
            .await
            .unwrap();
        mgr.prompt(turn("thr", "t2")).await.unwrap();

        let log_tx = spawner.spawned.lock().unwrap()[0].log_tx.clone();
        log_tx.send(claude_result_line(false)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let procs = spawner.spawned.lock().unwrap();
        assert_eq!(procs.len(), 2);
        assert!(
            procs[0]
                .commands
                .lock()
                .unwrap()
                .contains(&HolderAction::Control(Control::CloseStdin))
        );
        assert_eq!(
            procs[1].resume_session_id.as_deref(),
            Some("sess_claude_1"),
            "Flow omitted the history because it asked to resume"
        );
    }

    #[tokio::test]
    async fn prompt_queued_after_stop_survives_the_cli_exiting() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = MockSpawner::new();
        let mgr = mock_manager(dir.path(), spawner.clone());

        mgr.open_session(open("thr", "acp", "v1", None))
            .await
            .unwrap();
        mgr.prompt(turn("thr", "t1")).await.unwrap();
        let log_tx = spawner.spawned.lock().unwrap()[0].log_tx.clone();
        for reply in [
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
            serde_json::json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "s1"}}),
        ] {
            log_tx.send(LogRecord::Stdout(reply.to_string())).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        mgr.cancel("thr", "t1").await.unwrap();
        mgr.prompt(turn("thr", "t2")).await.unwrap();
        log_tx
            .send(LogRecord::Exit(meridian_harness::Exit {
                code: Some(0),
                signal: None,
                incomplete_cleanup: false,
            }))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(spawner.count.load(Ordering::SeqCst), 2);
        let active = mgr.active_turns().await;
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].turn_id, "t2");
        assert_eq!(
            mgr.warm_sessions().await[0].state,
            WarmSessionState::Working
        );
    }

    #[tokio::test]
    async fn local_prompt_change_replaces_the_system_message_and_keeps_history() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = mock_manager(dir.path(), MockSpawner::new());
        mgr.open_session(open("thr", "local", "v1", None))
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

        mgr.open_session(open("thr", "local", "v2", Some(&session_id)))
            .await
            .unwrap();
        let mut sessions = mgr.sessions.lock().await;
        let (_, launch) = prepare_local_turn(sessions.get_mut("thr").unwrap(), turn("thr", "t2"));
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
