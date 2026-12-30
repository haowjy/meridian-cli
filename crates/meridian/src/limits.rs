//! Who is asking, and what they may do. A caller is known by the token of the process it runs in, by
//! the limits Python Meridian gave its session, or by presenting neither: then it is the owner, unless the
//! daemon sees that an agent runs it (`Daemon::must_show_token`).
//!
//! This keeps agents inside what they were given. It is no defence against a program that means to get out:
//! one that sheds its environment and detaches itself is taken for the owner.

use crate::git::{Linked, root_around};
use crate::grants::{Grant, Grants};
use crate::places::{Place, Places};
use crate::platform;
use crate::transport::{HOME_VARIABLE, error, hash};
use meridian_engine::adapter::{HarnessKind, NetworkPolicy, RootMode, ToolCaller};
use meridian_engine::plain_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

pub const TOKEN_VARIABLE: &str = "MERIDIAN_NEXT_TOKEN";
/// The root of a session's project, absent outside of any. Python Meridian's sessions have it by the same name, so of two sessions,
/// one inside the other, the inner one's counts. It says where to look and proves nothing.
pub const PROJECT_VARIABLE: &str = "MERIDIAN_PROJECT_DIR";
/// Lets a TUI into the server behind it. Only the TUI's own environment has it: Codex writes its server's to
/// a file, and what the agent runs could open the server with it.
pub const PROXY_SECRET_VARIABLE: &str = "MERIDIAN_NEXT_PROXY_SECRET";
/// In the environment of a chat's server: what Meridian has set there for that server alone, and what was there before
/// ([`Before`]). An older build drops what begins with `MERIDIAN_` and leaves the rest, so this doesn't.
const BEFORE_VARIABLE: &str = "BEFORE_MERIDIAN_NEXT";
const PYTHON_BOUNDARY: &str = "_MERIDIAN_CALLER_BOUNDARY";
/// How many spawns deep a person's own go in Python Meridian, unless its session says otherwise.
const PYTHON_MAX_DEPTH: u32 = 3;

pub fn refused(message: impl Into<String>) -> io::Error {
    error(io::ErrorKind::PermissionDenied, message)
}

/// Narrowest first. What a harness does by default is unknown, so that counts as the widest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sandbox {
    ReadOnly,
    WorkspaceWrite,
    /// Also as config files and Mars's profiles have it.
    #[serde(alias = "full-access")]
    DangerFullAccess,
    Default,
}

impl Sandbox {
    /// Its agent is **limited**: held to its grants and its network, and to starting nothing of its own making. In a wider
    /// one a shell does all that the user can, so nothing else is asked of it.
    pub fn is_limited(self) -> bool {
        self <= Self::WorkspaceWrite
    }

    /// Where nothing says more.
    pub fn network(self) -> NetworkPolicy {
        match self.is_limited() {
            true => NetworkPolicy::Off,
            false => NetworkPolicy::Open,
        }
    }
}

/// What one process was given. A child's are never wider than its parent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Recorded")]
pub struct Limits {
    pub may_spawn: bool,
    /// How many more levels of spawns fit below it.
    pub remaining_depth: u32,
    /// Where it may work, and what is below it. Only a limited agent is held to them. None is to write in a sandbox that
    /// only reads.
    grants: Grants,
    sandbox: Sandbox,
    pub network: NetworkPolicy,
}

/// What an agent's profile holds it to, whoever starts it. It only narrows what that one gives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cap {
    pub may_spawn: bool,
    pub sandbox: Sandbox,
    pub network: NetworkPolicy,
}

/// Also as an earlier build wrote them, with one `workspace` and nothing about the network.
#[derive(Deserialize)]
struct Recorded {
    may_spawn: bool,
    remaining_depth: u32,
    #[serde(alias = "workspace")]
    grants: Grants,
    sandbox: Sandbox,
    network: Option<NetworkPolicy>,
}

impl From<Recorded> for Limits {
    fn from(recorded: Recorded) -> Self {
        let network = recorded.network;
        Self::new(
            recorded.may_spawn,
            recorded.remaining_depth,
            recorded.sandbox,
            recorded.grants,
            network.unwrap_or_else(|| recorded.sandbox.network()),
        )
    }
}

impl Limits {
    pub fn new(
        may_spawn: bool,
        remaining_depth: u32,
        sandbox: Sandbox,
        grants: Grants,
        network: NetworkPolicy,
    ) -> Self {
        let grants = match sandbox {
            Sandbox::ReadOnly => grants.read_only(),
            _ => grants,
        };
        Self {
            may_spawn,
            remaining_depth,
            grants,
            sandbox,
            network,
        }
    }

    pub fn grants(&self) -> &Grants {
        &self.grants
    }

    pub fn sandbox(&self) -> Sandbox {
        self.sandbox
    }

    pub fn may_start(&self) -> io::Result<()> {
        if !self.may_spawn {
            return Err(refused(
                "this session may not spawn. An agent may where its profile or one of its skills names `subagents`, or its profile \
                 has `mode: primary` or `harness-overrides.meridian-cli.capabilities.spawn: true`, unless whoever started it may \
                 not. `spawn: false` there rules it out",
            ));
        }
        if self.remaining_depth == 0 {
            return Err(refused("this session is at the deepest level of spawns"));
        }
        Ok(())
    }

    /// The grants of a limited agent.
    pub fn held_to(&self) -> Option<&Grants> {
        self.sandbox.is_limited().then_some(&self.grants)
    }

    /// The narrower of both in each respect.
    pub fn and(&self, other: &Self) -> Self {
        let grants = match (self.held_to(), other.held_to()) {
            (Some(own), Some(others)) => own.and(others),
            (None, Some(others)) => others.clone(),
            (_, None) => self.grants.clone(),
        };
        Self::new(
            self.may_spawn && other.may_spawn,
            self.remaining_depth.min(other.remaining_depth),
            self.sandbox.min(other.sandbox),
            grants,
            self.network.and(&other.network),
        )
    }

    /// Whether an agent with these can reach all that one with the others can.
    pub fn cover(&self, others: &Self) -> bool {
        let covers = |own: &Grants| own.covers(&others.grants);
        others.sandbox <= self.sandbox
            && self.held_to().is_none_or(covers)
            && self.network.covers(&others.network)
    }

    /// Also kept to this sandbox.
    pub fn capped(self, sandbox: Sandbox) -> Self {
        let network = match self.sandbox.is_limited() {
            true => self.network.clone(),
            false => sandbox.network(),
        };
        self.held_by(&Cap {
            may_spawn: true,
            sandbox,
            network,
        })
    }

    /// Whoever is held by it can do as much as one with these.
    pub fn as_cap(&self) -> Cap {
        Cap {
            may_spawn: self.may_spawn,
            sandbox: self.sandbox,
            network: self.network.clone(),
        }
    }

    /// Its network counts where the sandbox is what limits it. An agent without limits isn't held to a network either.
    pub fn held_by(self, cap: &Cap) -> Self {
        let was_limited = self.sandbox.is_limited();
        let sandbox = self.sandbox.min(cap.sandbox);
        let network = match (was_limited, sandbox.is_limited()) {
            (true, _) => self.network.and(&cap.network),
            (false, true) => cap.network.clone(),
            (false, false) => sandbox.network(),
        };
        Self::new(
            self.may_spawn && cap.may_spawn,
            self.remaining_depth,
            sandbox,
            self.grants,
            network,
        )
    }
}

/// Who reads a text with commands in it, and so gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// One that this build started.
    Agent,
    /// The person, or a session that Python Meridian started.
    Person,
}

impl Audience {
    /// What this program is called where they are. The `PATH` of an agent of ours has it as `meridian`
    /// (`Home::launchers`), and as `meridian-next` only where the person installed that. For everyone else `meridian` is
    /// the Python one.
    pub const fn program(self) -> &'static str {
        match self {
            Self::Agent => "meridian",
            Self::Person => "meridian-next",
        }
    }
}

/// What a client says of itself. Presenting something invalid never makes it the owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Claim {
    Owner,
    Token(String),
    Python(PythonCaller),
    /// A session that Python Meridian started inside a process of this build's.
    PythonWithin {
        token: String,
        session: PythonCaller,
    },
    /// Which of its callers another machine's Meridian asks for. It is believed only on a connection with that
    /// machine.
    Elsewhere(Who),
}

/// Where a request comes from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Origin {
    pub claim: Claim,
    /// Every conversation that something here names, by the harness that would have named it. A harness's
    /// variable is handed on to what runs below it, another harness included, so only the daemon knows
    /// which of them counts.
    #[serde(default)]
    pub conversations: Vec<(HarnessKind, String)>,
    /// Of a call that names none: its harness's own ID, by which a hook has told whose it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    /// It was asked through the `meridian` tool, which a sandboxed agent can use too.
    #[serde(default)]
    pub from_mcp: bool,
}

impl Origin {
    /// A person, or what does a person's bidding outside every session.
    pub fn owner() -> Self {
        Self {
            claim: Claim::Owner,
            conversations: Vec::new(),
            tool_use_id: None,
            from_mcp: false,
        }
    }

    /// One of this machine's callers, as another machine is told. Their token stays here.
    pub fn elsewhere(who: Who) -> Self {
        Self {
            claim: Claim::Elsewhere(who),
            ..Self::owner()
        }
    }

    /// Of a command in a shell.
    pub fn from_environment() -> io::Result<Self> {
        let named = HarnessKind::ALL.into_iter().filter_map(|harness| {
            let id = std::env::var(harness.session_variable()?).ok()?;
            (!id.is_empty()).then_some((harness, id))
        });
        Ok(Self {
            claim: Claim::from_environment()?,
            conversations: named.collect(),
            tool_use_id: None,
            from_mcp: false,
        })
    }

    /// Of a call of the `meridian` tool. Its server's environment names the conversation that the server
    /// was started in, whichever one calls.
    pub fn of_mcp_call(caller: ToolCaller) -> io::Result<Self> {
        Ok(Self {
            claim: Claim::from_environment()?,
            conversations: caller.conversations,
            tool_use_id: caller.tool_use_id,
            from_mcp: true,
        })
    }
}

/// A session that Python Meridian started.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonCaller {
    /// Its spawn or chat.
    pub id: String,
    pub limits: Limits,
    /// The project that it was given, and where it works. Its commands run anywhere. Either may be gone by now: whoever
    /// starts something there is told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_dir: Option<PathBuf>,
}

/// The parts of Python Meridian's record that matter here. A field it adds later is skipped.
#[derive(Deserialize)]
struct PythonBoundary {
    pid_namespace: Option<String>,
    sandbox: Sandbox,
    spawn: Option<bool>,
    primary: Option<bool>,
}

impl Claim {
    pub fn audience(&self) -> Audience {
        match self {
            Self::Token(_) => Audience::Agent,
            Self::Owner | Self::Python(_) | Self::PythonWithin { .. } => Audience::Person,
            Self::Elsewhere(who) => who.audience(),
        }
    }

    pub fn from_environment() -> io::Result<Self> {
        Self::read(|name| std::env::var_os(name), &std::env::current_dir()?)
    }

    pub fn read(variable: impl Fn(&str) -> Option<OsString>, directory: &Path) -> io::Result<Self> {
        let token = variable(TOKEN_VARIABLE).map(|token| token.to_string_lossy().into_owned());
        let session = PythonCaller::read(variable, directory)?;
        Ok(match (token, session) {
            (None, None) => Self::Owner,
            (Some(token), None) => Self::Token(token),
            (None, Some(session)) => Self::Python(session),
            // A CLI of ours is started without Python's variables, so the Python session is the inner one.
            (Some(token), Some(session)) => Self::PythonWithin { token, session },
        })
    }
}

impl PythonCaller {
    fn read(
        variable: impl Fn(&str) -> Option<OsString>,
        directory: &Path,
    ) -> io::Result<Option<Self>> {
        let Some(record) = variable(PYTHON_BOUNDARY) else {
            return Ok(None);
        };
        let unreadable =
            |what: &str| refused(format!("this session's {what} from Python can't be read"));
        let record: serde_json::Value = serde_json::from_str(&record.to_string_lossy())
            .map_err(|_| unreadable("caller boundary"))?;
        let has_namespace = record.get("pid_namespace").is_some();
        let boundary: PythonBoundary =
            serde_json::from_value(record).map_err(|_| unreadable("caller boundary"))?;
        if !has_namespace {
            return Err(unreadable("caller boundary"));
        }
        let text = |name: &str| {
            let value = variable(name)?.to_string_lossy().trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        let number = |name: &str| match text(name) {
            Some(value) => value.parse().map(Some).map_err(|_| unreadable(name)),
            None => Ok(None),
        };
        let depth: u32 = number("_MERIDIAN_DEPTH")?.unwrap_or(0);
        let deepest = number("_MERIDIAN_CALLER_MAX_DEPTH")?.unwrap_or(PYTHON_MAX_DEPTH);
        let given = |name: &str| {
            let path = directory.join(text(name)?);
            Some(path.canonicalize().unwrap_or(path))
        };
        let task_dir = given("MERIDIAN_TASK_DIR");
        // It was given both, and may work in either. Where one workspace can't hold both, the task directory counts, since
        // its commands start in the other one whatever it works on.
        let project_dir = given(PROJECT_VARIABLE);
        let project = project_dir.clone();
        let project =
            project.filter(|it| task_dir.as_ref().is_none_or(|task| task.starts_with(it)));
        let workspace = match project.or_else(|| task_dir.clone()) {
            Some(given) => given,
            None => directory.canonicalize()?,
        };
        // A record from an older build, without `primary`, says only what its profile could do.
        let constrained = boundary.sandbox.is_limited();
        let refuses = boundary.spawn == Some(false) && (boundary.primary.is_some() || constrained);
        let namespace = std::fs::read_link("/proc/self/ns/pid").ok();
        let namespaces = namespace.zip(boundary.pid_namespace);
        if namespaces.is_some_and(|(own, launcher)| own.as_os_str() != OsStr::new(&launcher)) {
            // A daemon started from in here would be confined too, and what it starts elsewhere wouldn't.
            return Err(refused("this command runs inside its session's sandbox"));
        }
        let id = text("MERIDIAN_SPAWN_ID").or_else(|| text("MERIDIAN_CHAT_ID"));
        Ok(Some(Self {
            id: id.ok_or_else(|| unreadable("identity"))?,
            limits: Limits::new(
                !refuses,
                deepest.min(PYTHON_MAX_DEPTH).saturating_sub(depth),
                boundary.sandbox,
                Grants::to_write_in(workspace).map_err(refused)?,
                // The record doesn't say what its sandbox leaves open.
                boundary.sandbox.network(),
            ),
            project_dir,
            task_dir,
        }))
    }
}

/// Who asks, whatever it may do, as its own machine knows it. Machines tell each other this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Who {
    /// A person.
    Owner,
    /// By its handle.
    Thread(String),
    /// A session of Python Meridian's, by its ID there.
    Python(String),
}

impl Who {
    pub fn audience(&self) -> Audience {
        match self {
            Self::Thread(_) => Audience::Agent,
            Self::Owner | Self::Python(_) => Audience::Person,
        }
    }

    /// `owner`, a thread's handle, or `python/<id>`. Request keys and parents go by it.
    pub fn key(&self) -> String {
        match self {
            Self::Owner => "owner".to_owned(),
            Self::Thread(handle) => handle.clone(),
            Self::Python(id) => format!("python/{id}"),
        }
    }

    /// It is shown to agents as a name of Meridian's, so another machine may not put anything else in it.
    pub fn is_plain(&self) -> bool {
        match self {
            Self::Owner => true,
            Self::Thread(handle) => is_handle(handle),
            Self::Python(id) => {
                let is_plain = |it: u8| it.is_ascii_alphanumeric() || it == b'-';
                (1..=64).contains(&id.len()) && id.bytes().all(is_plain)
            }
        }
    }
}

/// `p42` or `c42`.
pub fn is_handle(word: &str) -> bool {
    let number = word.strip_prefix(['p', 'c']).unwrap_or_default();
    (1..=20).contains(&number.len()) && number.bytes().all(|it| it.is_ascii_digit())
}

/// Another machine that this one trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Elsewhere {
    pub machine_id: String,
    /// What it is called here.
    pub name: String,
}

/// What a caller may do, whoever it is.
#[derive(Debug, Clone)]
pub enum Authority {
    /// All that a person may. One at another machine is kept out of what runs in a wider sandbox than this.
    Owner { ceiling: Option<Sandbox> },
    /// What its process was given.
    Agent(Limits),
    /// Somebody on another machine: to look and to send notes, and what that machine itself sees to. An agent there has
    /// limits, which only its own machine knows. `ceiling` is as for an owner there.
    Stranger { ceiling: Option<Sandbox> },
}

/// A checked [`Claim`].
#[derive(Debug, Clone)]
pub struct Caller {
    pub who: Who,
    /// The machine that it is on, if that isn't this one.
    pub machine: Option<Elsewhere>,
    pub authority: Authority,
}

impl Caller {
    pub fn owner() -> Self {
        Self {
            who: Who::Owner,
            machine: None,
            authority: Authority::Owner { ceiling: None },
        }
    }

    /// A thread, held to what its process was given.
    pub fn thread(handle: String, limits: Limits) -> Self {
        Self {
            who: Who::Thread(handle),
            machine: None,
            authority: Authority::Agent(limits),
        }
    }

    pub fn python(caller: PythonCaller) -> Self {
        Self {
            who: Who::Python(caller.id),
            machine: None,
            authority: Authority::Agent(caller.limits),
        }
    }

    /// Still the same caller, held to the session's limits as well.
    pub fn within(self, session: &PythonCaller) -> io::Result<Self> {
        let limits = match self.limits()? {
            Some(own) => session.limits.and(own),
            None => session.limits.clone(),
        };
        Ok(Self {
            authority: Authority::Agent(limits),
            ..self
        })
    }

    /// Request keys and parents go by it. One of another machine has that one's ID in it, as a name can change, and is
    /// never the same as one here.
    pub fn key(&self) -> String {
        let key = self.who.key();
        match &self.machine {
            Some(machine) => format!("{}/{key}", machine.machine_id),
            None => key,
        }
    }

    /// Its handle, if it is a thread of this Meridian's.
    pub fn handle(&self) -> Option<&str> {
        match &self.who {
            Who::Thread(handle) if self.machine.is_none() => Some(handle),
            _ => None,
        }
    }

    /// The owner has none.
    fn limits(&self) -> io::Result<Option<&Limits>> {
        match &self.authority {
            Authority::Owner { .. } => Ok(None),
            Authority::Agent(limits) => Ok(Some(limits)),
            Authority::Stranger { .. } => Err(refused(
                "this was started on its own machine and not from yours, so an agent on yours can only look at it or cancel it",
            )),
        }
    }

    fn ceiling(&self) -> Option<Sandbox> {
        match self.authority {
            Authority::Owner { ceiling } | Authority::Stranger { ceiling } => ceiling,
            Authority::Agent(_) => None,
        }
    }

    /// Whether it may start spawns.
    pub fn may_start(&self) -> io::Result<()> {
        self.limits()?.map_or(Ok(()), Limits::may_start)
    }

    /// See [`Sandbox::is_limited`]. Of one on another machine nothing is known.
    pub fn is_limited(&self) -> bool {
        match &self.authority {
            Authority::Owner { ceiling } => ceiling.is_some_and(Sandbox::is_limited),
            Authority::Agent(limits) => limits.sandbox.is_limited(),
            Authority::Stranger { .. } => true,
        }
    }

    /// What tells an agent that a note isn't from its user.
    pub fn introduction(&self) -> String {
        let name = match &self.machine {
            Some(machine) => format!("{}/{}", machine.name, self.who.key()),
            None => self.key(),
        };
        let mut text =
            format!("[Meridian] Message from {name}. That is another agent, not your user.");
        if let Some(machine) = &self.machine {
            text += &format!(" It is on another machine, {}.", machine.name);
        }
        // One of Python Meridian's can't be reached from here.
        if !matches!(self.who, Who::Python(_)) {
            let program = Audience::Agent.program();
            text += &format!(" To answer it: {program} message {name} <text>");
        }
        text
    }

    /// What this program is called where the caller is.
    pub fn program(&self) -> &'static str {
        self.who.audience().program()
    }

    /// A limited one says what is to be done and never what does it: its own program, or an argument such as Claude's
    /// `--dangerously-skip-permissions`, would do as it likes outside of any sandbox.
    pub fn may_say_how(&self, program: Option<&Path>, args: &[String]) -> io::Result<()> {
        if !self.is_limited() || (program.is_none() && args.is_empty()) {
            return Ok(());
        }
        let why = match self.ceiling() {
            Some(ceiling) if self.is_owner() => format!(
                "what another machine starts here is held to a sandbox (`hub.remote_sandbox_ceiling` is {})",
                serde_json::json!(ceiling)
            ),
            _ => "this session is held to a sandbox".to_owned(),
        };
        Err(refused(format!(
            "{why}, so it names no program and no arguments for what it starts: leave out --program and --arg"
        )))
    }

    pub fn is_owner(&self) -> bool {
        matches!(self.authority, Authority::Owner { .. })
    }

    pub fn parent_name(&self) -> Option<String> {
        (!self.is_owner()).then(|| self.key())
    }

    /// Where a spawn of the caller's works, and what it gets there. `max_depth` is how many spawns deep a
    /// person's own can go.
    pub fn child_limits(&self, place: &Place, max_depth: u32) -> io::Result<(PathBuf, Limits)> {
        let task_dir = place.look()?;
        let limits = self.limits_in(&task_dir, max_depth)?;
        Ok((task_dir, limits))
    }

    /// Where a person's chat works, and what it gets there. Every level of spawns fits below it.
    pub fn chat_limits(&self, place: &Place, max_depth: u32) -> io::Result<(PathBuf, Limits)> {
        self.child_limits(place, max_depth.saturating_add(1))
    }

    fn limits_in(&self, task_dir: &Path, max_depth: u32) -> io::Result<Limits> {
        let own = self.limits()?;
        own.map_or(Ok(()), Limits::may_start)?;
        let held_to = own.and_then(Limits::held_to);
        if let Some(grants) = held_to.filter(|it| it.mode_at(task_dir).is_none()) {
            let task_dir = plain_path(task_dir);
            let task_dir = task_dir.display();
            return Err(refused(format!(
                "{task_dir} is outside of where this session may work: {grants}"
            )));
        }
        let project = grants_around(task_dir)?;
        let levels = own.map_or(max_depth, |it| it.remaining_depth.min(max_depth));
        let none = || refused("`spawn.max_depth` is 0 here, so there are no spawns");
        let sandbox = match own {
            Some(limits) => limits.sandbox,
            None => self.ceiling().unwrap_or(Sandbox::Default),
        };
        Ok(Limits::new(
            true,
            levels.checked_sub(1).ok_or_else(none)?,
            sandbox,
            held_to.map_or_else(|| project.clone(), |it| it.and(&project)),
            own.map_or_else(|| sandbox.network(), |it| it.network.clone()),
        ))
    }

    /// What a dormant thread runs under when the caller wakes it: never more than it was given at birth, nor, when the
    /// caller asks for work, more than the caller could give a new spawn.
    pub fn waking_limits(
        &self,
        granted: &Limits,
        places: &Places,
        note: bool,
        max_depth: u32,
    ) -> io::Result<Limits> {
        places.must_be_there()?;
        let limits = match self.limits()? {
            Some(limits) if note => {
                limits.may_start()?;
                granted.clone()
            }
            Some(_) => granted.and(&self.limits_in(&places.task_dir, max_depth)?),
            None => granted.clone(),
        };
        Ok(match self.ceiling() {
            Some(ceiling) => limits.capped(ceiling),
            None => limits,
        })
    }

    /// Whether a note of the caller's may wake a dormant thread that was given these. That would run with all of them, so for a
    /// limited caller only if it could do as much itself.
    pub fn may_rouse(&self, granted: &Limits) -> bool {
        match &self.authority {
            Authority::Agent(own) => !own.sandbox.is_limited() || own.cover(granted),
            Authority::Owner { .. } | Authority::Stranger { .. } => true,
        }
    }

    /// What this machine's owner lets another one's callers have a hand in.
    pub fn is_under_ceiling(&self, process: &Limits) -> io::Result<()> {
        if let Some(ceiling) = self.ceiling().filter(|it| *it < process.sandbox) {
            let ceiling = serde_json::json!(ceiling);
            return Err(refused(format!(
                "it runs in a wider sandbox than other machines may control here: `hub.remote_sandbox_ceiling` is \
                 {ceiling}"
            )));
        }
        Ok(())
    }

    /// A running process can't be narrowed, so one with wider limits than the caller's is out of its
    /// hands until it closes.
    pub fn may_control(&self, process: &Limits) -> io::Result<()> {
        self.is_under_ceiling(process)?;
        let Some(own) = self.limits()? else {
            return Ok(());
        };
        let narrower = own.cover(process)
            && (own.may_spawn || !process.may_spawn)
            && process.remaining_depth <= own.remaining_depth;
        if narrower {
            return Ok(());
        }
        Err(refused(
            "it runs with wider limits than this session has; try again once it has ended",
        ))
    }
}

/// What an agent gets that works here: the checkout to write in, and of a linked worktree the main one to read. Without that
/// its policy opens nothing of the repository, and it can't commit.
fn grants_around(task_dir: &Path) -> io::Result<Grants> {
    let root = root_around(task_dir).unwrap_or(task_dir);
    let own = |path: &Path, mode| Grant {
        path: path.to_owned(),
        mode,
    };
    let linked = Linked::read(root).filter(|it| it.is_registered_at(root));
    let main = linked.as_ref().map(|it| own(it.main(), RootMode::Ro));
    let all = [own(root, RootMode::Rw)].into_iter().chain(main);
    Grants::new(all).map_err(refused)
}

/// Whether an environment's variable is this one. On Windows it is in any case.
pub fn is_variable(name: &str, wanted: &str) -> bool {
    name == wanted || cfg!(windows) && name.eq_ignore_ascii_case(wanted)
}

/// Either build's own.
pub fn is_meridians(name: &str) -> bool {
    let name = name.trim_start_matches('_').to_ascii_uppercase();
    name.starts_with("MERIDIAN_")
}

#[derive(Serialize, Deserialize)]
struct Before {
    /// The hash of Meridian's value. Whoever has set another since means that one.
    ours: String,
    /// None where it wasn't set.
    theirs: Option<String>,
}

fn position(env: &[(String, String)], wanted: &str) -> Option<usize> {
    env.iter().position(|(name, _)| is_variable(name, wanted))
}

/// For a server that gets `ours` and hands its environment on to all that it runs.
pub fn for_itself(
    mut env: Vec<(String, String)>,
    ours: Vec<(&str, String)>,
) -> io::Result<Vec<(String, String)>> {
    let mut before = BTreeMap::new();
    for (name, value) in ours {
        let theirs = position(&env, name).map(|at| env.swap_remove(at).1);
        let ours = hash(&value);
        before.insert(name, Before { ours, theirs });
        env.push((name.to_owned(), value));
    }
    if !before.is_empty() {
        let before = serde_json::to_string(&before)?;
        env.push((BEFORE_VARIABLE.to_owned(), before));
    }
    Ok(env)
}

/// Undoes [`for_itself`], for what is started from there.
pub fn as_it_was(mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    let Some(at) = position(&env, BEFORE_VARIABLE) else {
        return env;
    };
    let (_, before) = env.swap_remove(at);
    // One that can't be read is from another build.
    let before: BTreeMap<String, Before> = serde_json::from_str(&before).unwrap_or_default();
    for (name, Before { ours, theirs }) in before {
        let Some(at) = position(&env, &name).filter(|at| hash(&env[*at].1) == ours) else {
            continue;
        };
        match theirs {
            Some(theirs) => env[at].1 = theirs,
            None => drop(env.swap_remove(at)),
        }
    }
    env
}

/// The caller's environment with the `[env]` of its configuration, for what the caller hasn't set itself.
pub fn with_configured<'a>(
    env: Vec<(String, String)>,
    configured: impl IntoIterator<Item = (&'a String, &'a String)>,
) -> Vec<(String, String)> {
    let mut env = as_it_was(env);
    for (name, value) in configured {
        if position(&env, name).is_none() {
            env.push((name.clone(), value.clone()));
        }
    }
    env
}

/// The environment a CLI gets: its caller's, without Meridian's secrets and either build's own
/// variables, and with `meridian` meaning this build.
pub fn child_environment(
    mut env: Vec<(String, String)>,
    home: &Path,
    launchers: &Path,
    project_root: Option<&Path>,
    token: String,
) -> io::Result<Vec<(String, String)>> {
    env.retain(|(name, _)| !is_meridians(name));
    let utf8 = |path: OsString| {
        let problem = |_| error(io::ErrorKind::InvalidData, "a path isn't UTF-8");
        path.into_string().map_err(problem)
    };
    let (name, path) = match position(&env, "PATH") {
        Some(at) => env.swap_remove(at),
        None => ("PATH".to_owned(), "/usr/local/bin:/usr/bin:/bin".to_owned()),
    };
    let launchers = meridian_engine::plain_path(launchers);
    let directories = std::iter::once(launchers).chain(std::env::split_paths(&path));
    let path = std::env::join_paths(directories).map_err(io::Error::other)?;
    env.push((name, utf8(path)?));
    env.push((HOME_VARIABLE.to_owned(), utf8(home.into())?));
    env.push((TOKEN_VARIABLE.to_owned(), token));
    if let Some(root) = project_root {
        let root = meridian_engine::plain_path(root);
        env.push((PROJECT_VARIABLE.to_owned(), utf8(root.into())?));
    }
    // As a terminal does. Without it bash 3.2, which macOS has, takes a command of an agent's for one over a network and reads
    // `.bashrc`, but not in a sandbox.
    if cfg!(unix) && !env.iter().any(|(name, _)| name == "SHLVL") {
        env.push(("SHLVL".to_owned(), "1".to_owned()));
    }
    env.extend(platform::pid_namespace());
    Ok(env)
}
