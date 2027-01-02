//! Who is asking, and what they may do. A caller is known by the token of the process it runs in, by
//! the limits Python Meridian gave its session, or by presenting neither: then it is the owner, unless the
//! daemon sees that an agent runs it (`Daemon::must_show_token`).
//!
//! This keeps agents inside what they were given. It is no defence against a program that means to get out:
//! one that sheds its environment and detaches itself is taken for the owner.

use crate::places::{Place, Places};
use crate::platform;
use crate::transport::{HOME_VARIABLE, error, hash};
use meridian_engine::adapter::{Approval, HarnessKind, ToolCaller};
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
/// ([`Before`]). What begins with `MERIDIAN_` isn't handed on ([`child_environment`]), and this has to be.
const BEFORE_VARIABLE: &str = "BEFORE_MERIDIAN_NEXT";
const PYTHON_BOUNDARY: &str = "_MERIDIAN_CALLER_BOUNDARY";
/// How many spawns deep a person's own go in Python Meridian, unless its session says otherwise.
const PYTHON_MAX_DEPTH: u32 = 3;

pub fn refused(message: impl Into<String>) -> io::Error {
    error(io::ErrorKind::PermissionDenied, message)
}

/// What one process may start. Its profile says whether it may start spawns, and whoever started it how deep they go and what they
/// may do unasked. Of a thread at its birth: the most that any process of it gets, until the person says otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub may_spawn: bool,
    /// How many more levels of spawns fit below it.
    pub remaining_depth: u32,
    /// Its own, and nothing below it is more open. A CLI that can't be held to it runs open, and then only what is below it is held.
    #[serde(default, skip_serializing_if = "Approval::is_open")]
    pub approval: Approval,
}

impl Limits {
    pub fn may_start(&self) -> io::Result<()> {
        if !self.may_spawn {
            return Err(refused(
                "this session may not spawn. An agent may where its profile or one of its skills names `subagents`, or its profile \
                 has `mode: primary` or `harness-overrides.meridian-cli.capabilities.spawn: true`. `spawn: false` there rules it out",
            ));
        }
        if self.remaining_depth == 0 {
            return Err(refused("this session is at the deepest level of spawns"));
        }
        Ok(())
    }

    /// The narrower of both in each respect.
    pub fn and(self, other: Self) -> Self {
        Self {
            may_spawn: self.may_spawn && other.may_spawn,
            remaining_depth: self.remaining_depth.min(other.remaining_depth),
            approval: self.approval.min(other.approval),
        }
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
    /// It was asked through the `meridian` tool.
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
    /// It is held to a sandbox. Nothing here would hold what it starts to that, so it can only look.
    pub is_sandboxed: bool,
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
    sandbox: String,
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
        // One that this build doesn't know may be narrower than any.
        let is_sandboxed = !matches!(
            &*boundary.sandbox,
            "default" | "danger-full-access" | "full-access"
        );
        // A record from an older build, without `primary`, says only what its profile could do.
        let refuses = boundary.spawn == Some(false) && boundary.primary.is_some();
        let namespace = std::fs::read_link("/proc/self/ns/pid").ok();
        let namespaces = namespace.zip(boundary.pid_namespace);
        if namespaces.is_some_and(|(own, launcher)| own.as_os_str() != OsStr::new(&launcher)) {
            // A daemon started from in here would be confined too, and what it starts elsewhere wouldn't.
            return Err(refused("this command runs inside its session's sandbox"));
        }
        let id = text("MERIDIAN_SPAWN_ID").or_else(|| text("MERIDIAN_CHAT_ID"));
        Ok(Some(Self {
            id: id.ok_or_else(|| unreadable("identity"))?,
            limits: Limits {
                may_spawn: !refuses,
                remaining_depth: deepest.min(PYTHON_MAX_DEPTH).saturating_sub(depth),
                // It says nothing of that.
                approval: Approval::Open,
            },
            is_sandboxed,
            project_dir: given(PROJECT_VARIABLE),
            task_dir: given("MERIDIAN_TASK_DIR"),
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
    /// All that a person may.
    Owner,
    /// What its process was given.
    Agent(Limits),
    /// Somebody on another machine: to look and to send notes, and what that machine itself sees to. An agent there has
    /// limits, which only its own machine knows.
    Stranger,
    /// A session that Python Meridian holds to a sandbox, which can only look.
    Onlooker,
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
            authority: Authority::Owner,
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

    pub fn python(caller: &PythonCaller) -> Self {
        Self {
            who: Who::Python(caller.id.clone()),
            ..Self::owner()
        }
        .within(caller)
    }

    /// Still the same caller, held to the session's limits as well.
    pub fn within(self, session: &PythonCaller) -> Self {
        let authority = match self.authority {
            _ if session.is_sandboxed => Authority::Onlooker,
            Authority::Owner => Authority::Agent(session.limits),
            Authority::Agent(own) => Authority::Agent(own.and(session.limits)),
            other => other,
        };
        Self { authority, ..self }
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
    fn limits(&self) -> io::Result<Option<Limits>> {
        match self.authority {
            Authority::Owner => Ok(None),
            Authority::Agent(limits) => Ok(Some(limits)),
            Authority::Stranger => Err(refused(
                "this was started on its own machine and not from yours, so an agent on yours can only look at it or cancel it",
            )),
            Authority::Onlooker => Err(only_looks()),
        }
    }

    /// Whether it may start spawns.
    pub fn may_start(&self) -> io::Result<()> {
        self.limits()?.map_or(Ok(()), |it| it.may_start())
    }

    /// Whether it may do more than look.
    pub fn may_act(&self) -> io::Result<()> {
        match self.authority {
            Authority::Onlooker => Err(only_looks()),
            _ => Ok(()),
        }
    }

    /// Whether this machine does for it only what it can't turn into more: it is an agent on another machine, or
    /// one that can only look. Every other caller can do here what this user can.
    pub fn is_held(&self) -> bool {
        match self.authority {
            Authority::Owner => false,
            Authority::Agent(_) => self.machine.is_some(),
            Authority::Stranger | Authority::Onlooker => true,
        }
    }

    /// What an agent here calls it.
    pub fn name(&self) -> String {
        match &self.machine {
            Some(machine) => format!("{}/{}", machine.name, self.who.key()),
            None => self.key(),
        }
    }

    /// The command that an agent writes to it with. A person has none, and one of Python Meridian's can't be reached from here.
    pub fn reply(&self) -> Option<String> {
        let program = Audience::Agent.program();
        let is_thread = matches!(self.who, Who::Thread(_));
        is_thread.then(|| format!("{program} message {} <text>", self.name()))
    }

    /// What tells an agent that a note isn't from its user.
    pub fn introduction(&self) -> String {
        let name = self.name();
        let mut text =
            format!("[Meridian] Message from {name}. That is another agent, not your user.");
        if let Some(machine) = &self.machine {
            text += &format!(" It is on another machine, {}.", machine.name);
        }
        if let Some(reply) = self.reply() {
            text += &format!(" To answer it: {reply}");
        }
        text
    }

    /// What this program is called where the caller is.
    pub fn program(&self) -> &'static str {
        self.who.audience().program()
    }

    /// An agent on another machine says what is to be done and never what does it: a program of its own would do as it likes here.
    pub fn may_say_how(&self, program: Option<&Path>, args: &[String]) -> io::Result<()> {
        if !self.is_held() || (program.is_none() && args.is_empty()) {
            return Ok(());
        }
        Err(refused(
            "only a person names a program, or arguments for it, on another machine: leave out --program and --arg",
        ))
    }

    pub fn is_owner(&self) -> bool {
        matches!(self.authority, Authority::Owner)
    }

    pub fn parent_name(&self) -> Option<String> {
        (!self.is_owner()).then(|| self.key())
    }

    /// Where a spawn of the caller's works, and the most that it gets. `max_depth` is how many spawns deep a person's own can go.
    pub fn child(&self, place: &Place, max_depth: u32) -> io::Result<(PathBuf, Limits)> {
        let task_dir = place.look()?;
        let limits = self.below(max_depth)?;
        Ok((task_dir, limits))
    }

    /// The same for a person's chat. Every level of spawns fits below it.
    pub fn chat(&self, place: &Place, max_depth: u32) -> io::Result<(PathBuf, Limits)> {
        self.child(place, max_depth.saturating_add(1))
    }

    fn below(&self, max_depth: u32) -> io::Result<Limits> {
        self.may_start()?;
        let own = self.limits()?.unwrap_or(Limits {
            may_spawn: true,
            remaining_depth: max_depth,
            approval: Approval::Open,
        });
        let levels = own.remaining_depth.min(max_depth);
        let none = || refused("`spawn.max_depth` is 0 here, so there are no spawns");
        Ok(Limits {
            remaining_depth: levels.checked_sub(1).ok_or_else(none)?,
            ..own
        })
    }

    /// The most that a dormant thread gets when the caller wakes it: never more than at its birth, nor, when the caller asks for work,
    /// more than a new spawn of the caller's. A note asks for none, and still has an agent work that may be more open than the caller.
    /// Only the person's own `--approval` (`approval_chosen`) lifts the approval limit for this one start.
    pub fn waking(
        &self,
        at_birth: Limits,
        places: &Places,
        note: bool,
        approval_chosen: bool,
        max_depth: u32,
    ) -> io::Result<Limits> {
        places.must_be_there()?;
        let Some(own) = self.limits()? else {
            let approval = match approval_chosen {
                true => Approval::Open,
                false => at_birth.approval,
            };
            return Ok(Limits {
                approval,
                ..at_birth
            });
        };
        self.may_start()?;
        match note {
            true => Ok(Limits {
                approval: at_birth.approval.min(own.approval),
                ..at_birth
            }),
            false => Ok(at_birth.and(self.below(max_depth)?)),
        }
    }

    /// A running process can't be narrowed, so one with wider limits than the caller's is out of its
    /// hands until it closes.
    pub fn may_control(&self, process: Limits) -> io::Result<()> {
        let Some(own) = self.limits()? else {
            return Ok(());
        };
        if process.and(own) == process {
            return Ok(());
        }
        Err(refused(
            "it runs with wider limits than this session has; try again once it has ended",
        ))
    }
}

fn only_looks() -> io::Error {
    refused(
        "Meridian for Python holds this session to a sandbox, and this Meridian can't hold what it starts or wakes to that. So \
         from here it can only look",
    )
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
/// variables, with `meridian` meaning this build, and with what the agent is given to go by.
pub fn child_environment(
    mut env: Vec<(String, String)>,
    home: &Path,
    launchers: &Path,
    given: Vec<(String, String)>,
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
    env.extend(given);
    // As a terminal does. Without it bash 3.2, which macOS has, takes a command of an agent's for one over a network and reads
    // `.bashrc`, but not in a sandbox.
    if cfg!(unix) && !env.iter().any(|(name, _)| name == "SHLVL") {
        env.push(("SHLVL".to_owned(), "1".to_owned()));
    }
    env.extend(platform::pid_namespace());
    Ok(env)
}
