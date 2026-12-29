//! What every CLI's module implements, with the types and helpers they share. None of it knows a CLI, and
//! none of it does I/O.

use crate::events::HarnessEvent;
use crate::own_files::OwnFiles;
use crate::sandbox::{
    Enforcement, EnforcementReport, MountPoints, Sandbox, System, UserSetup, check_path,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

/// `adapter.rs` says which module each one is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    Claude,
    Codex,
    Agy,
    Pi,
    /// Any program that speaks the Agent Client Protocol.
    Acp,
    #[serde(rename = "opencode")]
    OpenCode,
    /// A test program that takes `FakeLine`s and prints [`HarnessEvent`]s.
    Fake,
}

/// The user's files, for a CLI that keeps settings there. Errors are for a person, and name the file.
pub struct UserFiles<'a> {
    pub home: &'a Path,
    /// Of the environment that the CLI will have.
    pub variable: &'a dyn Fn(&str) -> Option<PathBuf>,
    /// Of a file that anybody may have laid there, by where it really is: a link that takes its place meanwhile isn't followed.
    /// Empty where there is no such file.
    pub text: &'a dyn Fn(&Path) -> Result<String, String>,
    /// What a directory has, in the order of the names. Nothing where there is none.
    pub names: &'a dyn Fn(&Path) -> Result<Vec<PathBuf>, String>,
    /// Where a path leads, through every link.
    pub real: &'a dyn Fn(&Path) -> PathBuf,
}

impl UserFiles<'_> {
    /// What it says, wherever links lead.
    pub fn read(&self, path: &Path) -> Result<String, String> {
        (self.text)(&(self.real)(path))
    }

    /// The root of the repository or worktree around a directory, or itself outside of one.
    pub fn checkout_of<'b>(&self, directory: &'b Path) -> &'b Path {
        let has_git = |it: &&Path| {
            let git = it.join(".git");
            !(self.names)(&git).unwrap_or_default().is_empty()
                || self.read(&git).is_ok_and(|it| !it.is_empty())
        };
        directory.ancestors().find(has_git).unwrap_or(directory)
    }
}

/// The checkout that a CLI starts in, and the other one that its agent works in, each by its real path. A call may go through in
/// the second only if it does in the first, so whatever closes something in the first has to close the same in the second.
pub struct Checkouts<'a> {
    files: &'a UserFiles<'a>,
    pub first: PathBuf,
    pub second: PathBuf,
    /// The first as the launch was given it, by whatever links.
    given: PathBuf,
}

impl<'a> Checkouts<'a> {
    /// An error where a rule couldn't name one of the two directories.
    pub fn new(files: &'a UserFiles, cwd: &Path, task_dir: &Path) -> Result<Self, String> {
        let root = |path: &Path| {
            let path = (files.real)(path);
            check_path(&path)?;
            Ok::<_, String>(files.checkout_of(&path).to_owned())
        };
        Ok(Self {
            files,
            first: root(cwd)?,
            second: root(task_dir)?,
            given: files.checkout_of(cwd).to_owned(),
        })
    }

    /// Whether a whole path without patterns is in the first or above it, by whatever links.
    pub fn may_be_in_first(&self, path: &Path) -> bool {
        let real = |it: &Path| (self.files.real)(it);
        // Of a path to nothing, only what is above it has a real one.
        let is_in = path.ancestors().any(|it| real(it).starts_with(&self.first));
        is_in || self.first.starts_with(real(path))
    }

    /// Whether a text that isn't a path has the first one's in it, also as `~/` or `$HOME/` would begin it. Not where the name
    /// goes on, as `main.old` does.
    pub fn is_first_in(&self, text: &str) -> bool {
        let spelled = |it: &Path| it.display().to_string().replace('\\', "/");
        let text = text.replace('\\', "/");
        let goes_on = |it: char| it.is_alphanumeric() || "-_.".contains(it);
        let has = |name: &str| {
            let mut rests = text
                .match_indices(name)
                .map(|(at, _)| &text[at + name.len()..]);
            rests.any(|rest| !rest.starts_with(goes_on))
        };
        let home = self.files.home;
        let real_home = (self.files.real)(home);
        [(&self.first, &*real_home), (&self.given, home)]
            .into_iter()
            .any(|(first, home)| match first.strip_prefix(home) {
                Ok(rest) if !rest.as_os_str().is_empty() => has(&format!("/{}", spelled(rest))),
                _ => has(&spelled(first)),
            })
    }
}

/// Its name, and the text of one that sets nothing. Without a text it is a directory.
pub type ProjectFile = (&'static str, Option<&'static str>);

/// Where it is below the user's home, and what moves it: a variable, and where it then is below that.
pub type UsersPlace = (&'static str, Option<(&'static str, &'static str)>);

/// One coding CLI, run without a screen.
pub trait Harness: Sync {
    /// What a person calls it by.
    fn name(&self) -> &'static str;
    /// What it sets in every shell command: the conversation that the command belongs to. Of a subagent's,
    /// the one that started it.
    fn session_variable(&self) -> Option<&'static str>;
    fn capabilities(&self) -> HarnessCapabilities;
    /// Most of it is [`LaunchPlan::new`]'s.
    fn plan_launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError>;
    fn adapter(&self, request: &LaunchRequest) -> Box<dyn CliAdapter>;
    /// Whether this CLI, started with these arguments of its user's, may ask before it does something or refuse to. By
    /// their own settings all of them may.
    fn may_hold_back(&self, _args: &[String]) -> bool {
        true
    }
    /// The fields of a permission's detail that say what is to be done. The model fills others too, and must not be able to
    /// push these out of sight.
    fn asked_fields(&self) -> &'static [&'static str] {
        &[]
    }
    /// How many seconds its provider keeps the prompt cache, where what it is started with says so.
    fn cache_lifetime(&self, _env: &[(OsString, OsString)]) -> Option<u64> {
        None
    }
    /// What the user's files say of the directory of this launch, and what they let the CLI do.
    fn read_setup(&self, _: &LaunchRequest, _: &UserFiles) -> Result<UserSetup, String> {
        Ok(UserSetup::default())
    }
    /// What it runs, or reads as settings, of the directory that it starts in, and of a file one that sets nothing and that
    /// it takes without a complaint. Not what it only gives its model to read, such as `AGENTS.md`.
    fn project_files(&self) -> &'static [ProjectFile] {
        &[]
    }
    /// Where it keeps the user's settings and sign-in. Whoever writes there decides what it does everywhere.
    fn users_places(&self) -> &'static [UsersPlace] {
        &[]
    }
    /// Whether what it writes goes wherever a link leads that took the place of one of its roots, or of a directory above.
    /// Of a CLI that nobody tried, yes.
    fn follows_replaced_roots(&self, _: System) -> bool {
        true
    }
    /// What is launched in this one's place to make a fork, where [`HarnessCapabilities::forks_apart`]. It keeps the policy as
    /// far as that process can be held to it, and the report is of the CLI that goes on with the fork.
    fn fork_launch(&self, _request: &LaunchRequest) -> Option<LaunchRequest> {
        None
    }
    /// Whether a fork on this model is known to begin without its parent's prompt cache.
    fn forks_cold(&self, _model: Option<&str>) -> bool {
        false
    }
    /// Why a spawn's CLI can't be given this message, for whoever sends it. The adapter refuses it too.
    fn refuses_message(&self, _text: &str) -> Option<&'static str> {
        None
    }
}

/// What this adapter can do with its CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessCapabilities {
    /// A launch of a fork only makes it. The host ends that process once the new session is bound, which it does
    /// without a message, and then resumes it in another.
    pub forks_apart: bool,
    pub can_join_mid_execution: bool,
    pub supports_permissions: bool,
    /// Whether it says that work goes on after an execution, as `background.changed`. Of a CLI that doesn't,
    /// silence tells nothing.
    pub reports_background: bool,
    pub takes_skills: bool,
    pub takes_extensions: bool,
    /// [`Sandbox::server`].
    pub takes_server: bool,
    /// Whether it is a protocol that many programs speak, so that a launch has to name one and may describe
    /// it with [`AcpProgram`].
    pub needs_program: bool,
    /// Whether it also takes a name, a path or the beginning of an ID for a session, and may so pick another one.
    pub needs_whole_session_id: bool,
    /// Whether a TUI gives the result of a call to the conversation on the screen by then, and not to
    /// the one that made the call.
    pub late_results_follow_the_screen: bool,
    pub chat_client: ChatClient,
    /// Whether an assignment's report is checked against the request once, before it ends.
    pub closing_check: bool,
    /// An estimate, for when the launch says nothing. Absent where there is none for the CLI.
    pub default_cache_lifetime_secs: Option<u64>,
    /// The oldest version it was recorded with.
    pub min_version: &'static str,
    pub new_instructions: NewInstructions,
}

/// Which program follows a person's chat in this CLI: it tells which conversation is on the screen, and gives it what comes for
/// it. No other program may speak for the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatClient {
    /// What the CLI starts for Meridian's plugin or hook. It is a child of the TUI, and proves itself by that.
    InTheTui,
    /// The shim of a server that Meridian has to run beside the TUI, which is a client of it. The server names each new
    /// conversation itself, and what goes between the two tells where the TUI is.
    ServersShim,
    /// The program that started the TUI, as nothing in there tells Meridian anything. It also makes a directory for the launch
    /// that takes the place of the person's settings.
    Starter,
}

/// How a conversation that goes on gets another system prompt than the one it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewInstructions {
    /// It has that of each launch.
    Taken,
    /// It keeps the one it began with. A launch with [`LaunchRequest::instructions_changed`] goes by its own instead, which
    /// the next one needs again. An older version than this doesn't start with that.
    Replaced { since: &'static str },
    /// A launch with that adds it at the end of the conversation, which then has it for good. All that came before stays
    /// in the provider's cache.
    Added,
}

/// Whether a CLI that calls itself this, if it does, has what came with that version.
pub fn is_version_from(found: Option<&str>, since: &str) -> bool {
    let found = found.and_then(version);
    found.is_some() && found >= version(since)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionMode {
    Fresh,
    /// This native session. If it can't be resumed that is an error, never a fresh one.
    Resume(String),
    /// A new session with the history of this native one, which stays as it is and may be running. What it
    /// was doing then is in the fork as cut off. If it can't be forked that is an error too.
    Fork(String),
}

impl SessionMode {
    /// What it is called when the CLI couldn't open the conversation.
    pub(crate) fn failure(&self) -> &'static str {
        match self {
            Self::Fresh => "handshake_failed",
            Self::Resume(_) => "resume_failed",
            Self::Fork(_) => "fork_failed",
        }
    }

    /// Why the session that the CLI opened isn't the one asked for. To check before it is reported as bound.
    pub(crate) fn rejects(&self, opened: &str) -> Option<&'static str> {
        match self {
            Self::Resume(wanted) if wanted != opened => Some("it opened another session"),
            Self::Fork(parent) if parent == opened => {
                Some("it went on in the session that it should have forked")
            }
            _ => None,
        }
    }
}

/// What a launch says of a program that speaks ACP, beside its path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpProgram {
    /// They make it speak ACP on its standard input and output.
    pub args: Vec<OsString>,
    /// Holds its account directory. Without one, a launch with an account directory is refused.
    pub account_variable: Option<String>,
}

/// How long a call of the host's server may take, where the CLI has to be told. Such a call may wait for other agents, and a CLI's
/// own limit is a few minutes.
pub(crate) const CALL_LIMIT_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone)]
pub struct LaunchRequest {
    pub kind: HarnessKind,
    pub mode: SessionMode,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: PathBuf,
    /// Where the agent works, if not in `cwd`. Without limits, and with [`Self::user`], Claude and Antigravity then get what their
    /// person's settings need to let it work there; `.context/clis.md` says what that opens. A policy says by its roots what may be
    /// done there.
    pub task_dir: Option<PathBuf>,
    /// Added to the CLI's own. With a resume or a fork, a CLI may take no notice of this one
    /// ([`HarnessCapabilities::new_instructions`]).
    pub system_prompt: Option<String>,
    /// The same text on disk, for a CLI that takes it as an argument: one argument holds at most
    /// 128 KiB on Linux, and a whole command line 32 KiB on Windows.
    pub system_prompt_file: Option<PathBuf>,
    /// What the host calls this system prompt, or its having none.
    pub instructions_name: String,
    /// The conversation that goes on may go by another system prompt than this, so the CLI is to be given it anew, or told that
    /// there is none any more.
    pub instructions_changed: bool,
    /// Of this conversation alone, by its canonical path and the same at each of its launches. It needn't be there.
    /// The engine decides all that is in it, and deletes the rest. For a CLI that takes a system prompt only from a
    /// directory.
    pub own_dir: Option<PathBuf>,
    /// Absent, the CLI does what the user's own settings let it. How much of it holds is in
    /// [`LaunchPlan::enforcement`].
    pub sandbox: Option<Sandbox>,
    /// From [`crate::setup::read_user_setup`]. Without it a policy takes the directory for one that the user doesn't trust,
    /// and nothing counts as enforced.
    pub user: Option<UserSetup>,
    pub system: System,
    pub account_dir: Option<PathBuf>,
    pub skills: Vec<PathBuf>,
    pub extensions: Vec<PathBuf>,
    pub extra_env: Vec<(OsString, OsString)>,
    /// Absent for the CLI's usual name, looked up on `PATH`.
    pub cli_path: Option<PathBuf>,
    /// Of the program in `cli_path`, where that is any that speaks ACP.
    pub acp: Option<AcpProgram>,
    /// As the CLI's `--version` prints it.
    pub cli_version: Option<String>,
}

impl LaunchRequest {
    pub fn new(kind: HarnessKind, mode: SessionMode, cwd: PathBuf) -> Self {
        Self {
            kind,
            mode,
            model: None,
            effort: None,
            cwd,
            task_dir: None,
            system_prompt: None,
            system_prompt_file: None,
            instructions_name: String::new(),
            instructions_changed: false,
            own_dir: None,
            sandbox: None,
            user: None,
            system: System::CURRENT,
            account_dir: None,
            skills: Vec::new(),
            extensions: Vec::new(),
            extra_env: Vec::new(),
            cli_path: None,
            acp: None,
            cli_version: None,
        }
    }

    /// A report to begin with: all is native on Linux and macOS from this version of the CLI on, which is the one
    /// that the live tests ran.
    pub(crate) fn report_from(&self, cli: &str, shown: &str) -> EnforcementReport {
        let mut report = EnforcementReport::default();
        let found = self.cli_version.as_deref().and_then(version);
        if self.system == System::Windows {
            let why = format!("{cli} has no sandbox that holds on Windows");
            report.limit_all(
                Enforcement::Unsupported,
                &why,
                Some("They hold on Linux and on macOS."),
            );
        } else if found.is_none() {
            let why = format!("the version of {cli} isn't known");
            let remedy = "See that it prints its version with `--version`.";
            report.limit_all(Enforcement::Partial, &why, Some(remedy));
        } else if found < version(shown) {
            let why = format!("Meridian has confirmed it only for {cli} {shown} and later");
            let remedy = format!("Update {cli}.");
            report.limit_all(Enforcement::Partial, &why, Some(&remedy));
        }
        report
    }

    /// That the CLI which runs, by what it says itself, is the version that its report was made for: a launcher may have
    /// started another one by then. Where the report knew of none, it promised nothing.
    pub(crate) fn check_version(&self, says: Option<&str>) -> Result<(), String> {
        let Some(planned) = self.cli_version.as_deref().and_then(version_word) else {
            return Ok(());
        };
        match says.and_then(version_word) {
            Some(runs) if runs == planned => Ok(()),
            Some(runs) => Err(format!(
                "this launch was planned for version {planned}, and version {runs} started. If it was just updated, start it \
                 again"
            )),
            None => Err(format!(
                "this launch was planned for version {planned}, and the CLI didn't say which one runs"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Set on top of the environment the host gives the CLI.
    pub env: Vec<(OsString, OsString)>,
    pub env_remove: Vec<OsString>,
    pub cache_lifetime_secs: Option<u64>,
    /// What carries the engine's lines.
    pub connection: Connection,
    /// Of a launch with a policy, how much of it holds. Of one that only makes a fork, it is about the CLI that goes on with
    /// that fork, in which every turn and tool runs.
    pub enforcement: Option<EnforcementReport>,
    /// For [`crate::AttemptSpec`].
    pub mount_points: Option<MountPoints>,
    /// For [`crate::AttemptSpec`].
    pub own_files: Option<OwnFiles>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    /// Its own standard input and output.
    Stdio,
    /// A server that it is, over [`crate::http`]. The first line on its standard output tells where, and it
    /// ends when its standard input closes.
    Http(HttpServer),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpServer {
    pub user: &'static str,
    /// Takes a new random password. It must be in nothing that is recorded.
    pub password_variable: &'static str,
    /// The path of its one stream of events.
    pub events: &'static str,
}

/// In place of a line of the CLI's, where its events come over a connection that can be lost: how that stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamLine {
    pub stream: StreamState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What came while the stream was lost is not sent again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamState {
    Open,
    Lost,
}

impl StreamState {
    /// The `StreamLine` that a host gives an engine.
    pub fn line(self, detail: Option<String>) -> String {
        let stream = self;
        json!(StreamLine { stream, detail }).to_string()
    }
}

/// A line to a CLI that is a server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HttpRequest {
    pub id: String,
    pub method: String,
    /// With its query, percent-encoded.
    pub path: String,
    pub body: Option<Value>,
}

/// A line from one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HttpLine {
    /// A body that isn't JSON is a string, one of events is their list, and an empty one is null.
    Reply {
        reply: String,
        status: u16,
        body: Value,
    },
    Failed {
        reply: String,
        failed: HttpFailure,
        detail: String,
    },
    Event {
        event: Value,
    },
    Stream(StreamLine),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpFailure {
    /// The server never had the whole request.
    Unsent,
    /// It may have acted on it.
    Unanswered,
}

/// Set in what a Claude session runs, and Claude won't start inside another. Any CLI may be started from
/// inside Claude and start one itself, so it is removed for all of them.
pub(crate) const NESTED_VARIABLE: &str = "CLAUDECODE";

/// Each names a file that a shell runs when it starts. A CLI starts one around its sandbox, and the file may lie where an
/// agent writes.
pub(crate) const SHELL_FILES: [&str; 3] = ["BASH_ENV", "ENV", "ZDOTDIR"];

impl LaunchPlan {
    /// What the launches of all CLIs have in common, with the refusals that follow from what this one can do.
    /// `program` is the CLI's usual name, and `account_variable` holds its account directory.
    pub(crate) fn new(
        harness: &dyn Harness,
        request: &LaunchRequest,
        program: &str,
        args: Vec<OsString>,
        account_variable: Option<&str>,
    ) -> Result<Self, LaunchError> {
        let cli = harness.name();
        let can = harness.capabilities();
        let oldest = can.min_version;
        // One that can't be read is let through: it is newer than what is known here.
        if let Some(found) = &request.cli_version
            && version(found).is_some_and(|found| Some(found) < version(oldest))
        {
            let found = found.clone();
            return Err(LaunchError::UnsupportedVersion { found, oldest });
        }
        let session = match &request.mode {
            SessionMode::Fresh => None,
            SessionMode::Resume(id) | SessionMode::Fork(id) => Some(id),
        };
        let server = request.sandbox.as_ref().and_then(|it| it.server.as_ref());
        for (setting, refused) in [
            (
                "a session without its whole ID",
                can.needs_whole_session_id && session.is_some_and(|id| !is_uuid(id)),
            ),
            ("skills", !request.skills.is_empty() && !can.takes_skills),
            (
                "extensions",
                !request.extensions.is_empty() && !can.takes_extensions,
            ),
            ("an MCP server", server.is_some() && !can.takes_server),
            ("ACP settings", request.acp.is_some() && !can.needs_program),
            (
                "an account directory",
                request.account_dir.is_some() && account_variable.is_none(),
            ),
        ] {
            if refused {
                return Err(LaunchError::SettingUnsupported { cli, setting });
            }
        }
        if let Some(sandbox) = &request.sandbox {
            sandbox
                .check(request.system)
                .map_err(|reason| LaunchError::SandboxInvalid { reason })?;
        }
        let program = match &request.cli_path {
            Some(given) => given.clone(),
            None if can.needs_program => return Err(LaunchError::ProgramNotGiven { cli }),
            None => program.into(),
        };
        let mut env_remove = vec![NESTED_VARIABLE.into()];
        if request.sandbox.is_some() {
            env_remove.extend(SHELL_FILES.map(OsString::from));
        }
        let account = account_variable.zip(request.account_dir.as_ref());
        let mut env = request.extra_env.clone();
        env.retain(|(name, _)| !env_remove.contains(name));
        env.extend(account.map(|(variable, dir)| (variable.into(), dir.into())));
        Ok(Self {
            program,
            args,
            env,
            env_remove,
            cache_lifetime_secs: can.default_cache_lifetime_secs,
            connection: Connection::Stdio,
            // For a CLI whose module says nothing.
            enforcement: request.sandbox.as_ref().map(|_| {
                EnforcementReport::unsupported(&format!("{cli} has nothing that confines it"))
            }),
            mount_points: None,
            own_files: None,
        })
    }
}

fn is_uuid(id: &str) -> bool {
    let groups = id.split('-').map(|group| {
        let is_hex = group.bytes().all(|it| it.is_ascii_hexdigit());
        is_hex.then_some(group.len())
    });
    groups.eq([8, 4, 4, 4, 12].map(Some))
}

/// Why a CLI can't be launched as asked, for whoever asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    UnsupportedVersion {
        found: String,
        oldest: &'static str,
    },
    ProgramNotGiven {
        cli: &'static str,
    },
    SettingUnsupported {
        cli: &'static str,
        setting: &'static str,
    },
    SandboxInvalid {
        reason: String,
    },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion { found, oldest } => {
                write!(f, "version {found} is too old: {oldest} or later is needed")
            }
            Self::ProgramNotGiven { cli } => {
                write!(
                    f,
                    "{cli} is spoken by many programs, and the launch names none"
                )
            }
            Self::SettingUnsupported { cli, setting } => write!(f, "{cli} can't take {setting}"),
            Self::SandboxInvalid { reason } => write!(f, "the sandbox is invalid: {reason}"),
        }
    }
}

impl std::error::Error for LaunchError {}

fn version(text: &str) -> Option<Vec<u64>> {
    release(version_word(text)?)
}

/// `codex-cli 0.180.0`, `2.1.358 (Claude Code)`, `opencode v2.6.7` and `meridian-engine/0.180.0 (…)` alike.
fn version_word(text: &str) -> Option<&str> {
    let words = text.split(|it: char| it.is_whitespace() || it == '/');
    let mut words = words.map(|it| it.strip_prefix('v').unwrap_or(it));
    words.find(|it| release(it).is_some())
}

/// Without what follows it, such as `-alpha.1`.
fn release(word: &str) -> Option<Vec<u64>> {
    let release = word.split(['-', '+']).next()?;
    release.split('.').map(|part| part.parse().ok()).collect()
}

/// The host records the events before it writes the lines.
#[derive(Debug, Default, PartialEq)]
pub struct AdapterStep {
    /// Without their newline.
    pub lines_to_write: Vec<String>,
    pub events: Vec<HarnessEvent>,
    /// The requests that wait on, since the CLI wouldn't have their answer as it was given. They are to be denied.
    pub refused_answers: Vec<String>,
    /// The CLI took no notice of its own protocol, or has none for this: signal it.
    pub request_signal_interrupt: bool,
}

/// Whether an adapter can write to its CLI, and what.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    /// Its conversation isn't open, or it would lose the message now.
    NotYet,
    /// It missed something and finds out how things stand, so what it told last may be over. Until it is level again, the
    /// core sends nothing: no message, no interrupt and no answer. The adapter gives that a deadline.
    Behind,
    /// The process can't be used any more, and why.
    Never(String),
}

/// After each of these but `capabilities` and `is_shared`, the core asks for the `readiness` again.
pub trait CliAdapter: Send {
    fn capabilities(&self) -> HarnessCapabilities;
    /// Whether a person has this conversation open too, so that an execution which began without a message of ours is
    /// theirs, to interrupt and to answer.
    fn is_shared(&self) -> bool {
        false
    }
    /// `on_send_message` comes only when it is ready, and an interrupt or an answer never while it is behind, so an
    /// adapter holds nothing back.
    fn readiness(&self) -> Readiness {
        Readiness::Ready
    }
    /// This message waits for the adapter to be ready. One that opens its conversation only for a first message
    /// begins to. It is called again after every step, for as long as one waits.
    fn on_message_waiting(&mut self, _id: &str) -> AdapterStep {
        AdapterStep::default()
    }
    fn on_stdout_line(&mut self, line: &str) -> AdapterStep;
    /// `join_active` puts it into the execution that is running.
    fn on_send_message(&mut self, id: &str, text: &str, join_active: bool) -> AdapterStep;
    /// Nothing, when the request is no longer open, or has an answer on its way. Where the CLI says that it took an answer,
    /// the request closes only then.
    fn on_answer_permission(&mut self, id: &str, allow: bool, message: Option<&str>)
    -> AdapterStep;
    /// Interrupt the running execution. It comes again after the adapter was behind, which may have lost it. One that knows
    /// that the CLI took it does nothing then.
    fn on_interrupt(&mut self) -> AdapterStep;
    /// Called every second or so, with a clock that only goes forward.
    fn on_tick(&mut self, now_ms: u64) -> AdapterStep;
    /// The host is about to end the CLI, and no message comes any more. What still has to be said to it goes out now, and its
    /// stdin stays open for as long as the adapter `holds_open`. Never for a CLI that has ended by itself.
    fn on_close(&mut self) -> AdapterStep {
        AdapterStep::default()
    }
    fn holds_open(&self) -> bool {
        false
    }
    /// Only what the CLI's end tells: the core settles the rest.
    fn on_process_exit(&mut self, _code: Option<i32>, _signal: Option<i32>) -> AdapterStep {
        AdapterStep::default()
    }
}

impl AdapterStep {
    /// A line of the CLI's, or nothing and an event that says so.
    pub(crate) fn parse(&mut self, line: &str) -> Option<Value> {
        let parsed = serde_json::from_str(line).ok().filter(Value::is_object);
        if parsed.is_none() && !line.trim().is_empty() {
            // Half a JSON line can't be scrubbed, so only plain text is shown.
            let shown = match line.trim_start().starts_with(['{', '[']) {
                true => format!("{} bytes of broken JSON", line.len()),
                false => line.to_owned(),
            };
            self.report("unreadable", &json!(shown));
        }
        parsed
    }

    pub(crate) fn write(&mut self, line: Value) {
        self.lines_to_write.push(line.to_string());
    }

    pub(crate) fn saved(&mut self, ids: Vec<String>) {
        if !ids.is_empty() {
            self.events.push(HarnessEvent::MessageSaved { ids });
        }
    }

    pub(crate) fn stream(&mut self, piece: Option<&str>, reasoning: bool) {
        if let Some(text) = piece.filter(|piece| !piece.is_empty()) {
            let text = text.into();
            self.events.push(HarnessEvent::Stream { text, reasoning });
        }
    }

    /// A model call finished. One that was cut off before it counted anything didn't.
    pub(crate) fn respond(&mut self, usage: Usage) {
        if usage != Usage::default() {
            self.events.push(HarnessEvent::ResponseCompleted {
                input_tokens: usage.input,
                output_tokens: usage.output,
                cache_read_tokens: usage.cache_read,
                cache_write_tokens: usage.cache_write,
            });
        }
    }

    pub(crate) fn report(&mut self, kind: &str, line: &Value) {
        self.events.push(HarnessEvent::unknown(kind, line));
    }

    /// `known` lists, between spaces, what the CLI writes and the engine has no use for.
    pub(crate) fn report_unless(&mut self, known: &str, kind: &str, line: &Value) {
        if !known.split_whitespace().any(|it| it == kind) {
            self.report(kind, line);
        }
    }
}

/// The system prompt of a CLI that has no setting for one: it goes ahead of a new conversation's first
/// message. A resumed or forked one has it already.
#[derive(Debug)]
pub(crate) struct Preamble(Option<String>);

impl Preamble {
    pub fn new(request: &LaunchRequest) -> Self {
        let prompt = request.system_prompt.clone();
        Self(prompt.filter(|_| request.mode == SessionMode::Fresh))
    }

    /// The text to send for this message.
    pub fn before(&self, message: &str) -> String {
        match &self.0 {
            Some(prompt) => format!("{prompt}\n\n---\n\n{message}"),
            None => message.into(),
        }
    }

    /// An execution carries a message. Until then one may be refused, and the next needs the prompt again.
    pub fn arrived(&mut self) {
        self.0 = None;
    }
}

/// The core fills in the text.
pub(crate) fn failed(reason: &str, detail: Option<String>) -> HarnessEvent {
    HarnessEvent::ExecutionError {
        reason: reason.into(),
        detail: detail.filter(|detail| !detail.is_empty()),
        text: String::new(),
    }
}

/// The core fills in both.
pub(crate) fn cancelled() -> HarnessEvent {
    HarnessEvent::ExecutionCancelled {
        interrupt_id: None,
        text: String::new(),
    }
}

/// This permission request, which nobody has to answer any more.
pub(crate) fn withdrawn(id: &str) -> HarnessEvent {
    HarnessEvent::PermissionClosed {
        id: id.into(),
        decision: "withdrawn".into(),
    }
}

pub(crate) fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer)?.as_str()
}

/// A field that a CLI may leave out. An error where it is there and isn't text: that is a change of the protocol, and
/// not the field's absence.
pub(crate) fn text_if_any<'a>(value: &'a Value, name: &str) -> Result<Option<&'a str>, ()> {
    match &value[name] {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(()),
    }
}

/// A deadline set without a clock at hand: it runs from the first tick after.
#[derive(Debug, Default)]
pub(crate) enum Timer {
    #[default]
    Off,
    Armed(u64),
    Due(u64),
}

impl Timer {
    /// True once, when the time is up.
    pub fn fired(&mut self, now_ms: u64) -> bool {
        match *self {
            Self::Armed(limit_ms) => *self = Self::Due(now_ms + limit_ms),
            Self::Due(at) if now_ms >= at => {
                *self = Self::Off;
                return true;
            }
            _ => {}
        }
        false
    }
}

/// All that a CLI still owes, each by what it is and with a time of its own. An adapter works out from its state what
/// is owed, so only what was waited for ends the wait, and nothing else puts it off.
#[derive(Debug, Default)]
pub(crate) struct Owed(BTreeMap<String, Timer>);

impl Owed {
    /// What is owed now, with how long it may take from when it began to be. To call after every step.
    pub fn update(&mut self, owed: Vec<(String, u64)>) {
        let mut before = std::mem::take(&mut self.0);
        self.0 = owed
            .into_iter()
            .map(|(what, limit_ms)| {
                let timer = before.remove(&what).unwrap_or(Timer::Armed(limit_ms));
                (what, timer)
            })
            .collect();
    }

    /// What didn't come in its time.
    pub fn overdue(&mut self, now_ms: u64) -> Option<String> {
        let mut overdue = None;
        for (what, timer) in &mut self.0 {
            // Every one of them has to hear of the clock.
            if timer.fired(now_ms) {
                overdue.get_or_insert_with(|| what.clone());
            }
        }
        overdue
    }
}

#[derive(Debug, Default)]
pub(crate) struct Phase {
    pub compacting: bool,
    last: Option<&'static str>,
}

impl Phase {
    /// Report the phase if it changed.
    pub fn update(&mut self, execution_running: bool, asking: bool, out: &mut AdapterStep) {
        let phase = match (execution_running, self.compacting, asking) {
            (false, ..) => None,
            (_, true, _) => Some("compacting"),
            (_, _, true) => Some("waiting"),
            _ => Some("generating"),
        };
        if phase != self.last {
            self.last = phase;
            out.events.extend(phase.map(|phase| HarnessEvent::Phase {
                phase: phase.into(),
            }));
        }
        self.compacting &= execution_running;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Usage {
    /// Take over the counts that are there, named in the order of the fields.
    pub fn update(&mut self, counts: &Value, names: [&str; 4]) {
        let fields = [
            &mut self.input,
            &mut self.output,
            &mut self.cache_read,
            &mut self.cache_write,
        ];
        for (field, name) in fields.into_iter().zip(names) {
            *field = counts[name].as_u64().unwrap_or(*field);
        }
    }

    pub fn since(self, before: Self) -> Self {
        Self {
            input: self.input.saturating_sub(before.input),
            output: self.output.saturating_sub(before.output),
            cache_read: self.cache_read.saturating_sub(before.cache_read),
            cache_write: self.cache_write.saturating_sub(before.cache_write),
        }
    }
}
