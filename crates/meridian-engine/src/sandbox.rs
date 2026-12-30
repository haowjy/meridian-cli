//! What a launch may touch, and how much of that a CLI holds. None of it knows a CLI, and none of it does I/O:
//! each CLI's module turns a policy into its settings and an [`EnforcementReport`] in one place, so that whoever
//! changes one sees the other.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

/// Everything can be read but `deny_read`, and nothing can be written but the roots, less `deny_write`. What is denied inside a
/// root is closed. A root inside something denied is meant to be open, and not every CLI can do that: the report says so of
/// [`Axis::ExtraRoots`]. A path is what it is after every link in it was followed, or a CLI ignores it without a word.
///
/// It is above what the user lets the CLI approve by itself. A CLI that would join their settings with ours loads none of theirs, or
/// the report says what they open ([`Enforcement::Reopened`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub approvals: Approvals,
    /// The directory that the CLI starts in is one like any other: without an entry it can only be read. A git
    /// directory that is to be written needs its own entry.
    pub extra_roots: Vec<ExtraRoot>,
    /// For a CLI that checks a link by the path it is at too, and not only by where it leads.
    pub allowed_symlink_patterns: Vec<SymlinkPattern>,
    pub deny_read: Vec<PathBuf>,
    /// They needn't exist. Then they can't be created either.
    pub deny_write: Vec<PathBuf>,
    pub network: NetworkPolicy,
}

/// A policy, and what the host gives for a launch to run under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    pub policy: SandboxPolicy,
    /// A directory of the host's, by its canonical path and outside of every repository, where the engine writes down what it
    /// lays among the agents' work. It has to be there, and all launches of a host have the same. No CLI with a policy may read or
    /// write it, which is the engine's to see to.
    pub ledger: PathBuf,
    /// For temporary files: a policy closes the usual place, or shares it with every other agent. By its canonical path, empty, and
    /// of this launch alone: the host makes it, outside of everything that the policy names, and deletes it afterwards. At most
    /// [`TEMP_DIR_BYTES`] long. It isn't among the policy's roots, which are what the agent was granted.
    pub temp_dir: PathBuf,
    /// How the agent reaches the host, since its shell can't.
    pub server: Option<McpServer>,
}

/// An MCP server of the host's, which the CLI starts outside of its sandbox. It is approved without asking: the host decides in
/// it what a call may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    /// Of letters, digits and `-`, since it goes into rules. One that no person has for a server or a plugin of their own, or Codex
    /// and Antigravity refuse the launch: `meridian` is taken, since Python Meridian tells people to call theirs so.
    pub name: String,
    /// By its whole path. A name would be looked up on `PATH`, where an agent may have put another one.
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The names of all that it needs of the CLI's environment: not every CLI hands that on.
    pub variables: Vec<String>,
}

impl McpServer {
    /// Why a CLI that would join another of this name with ours, or take that one, can't be launched.
    pub(crate) fn is_taken(&self, path: &Path) -> String {
        format!(
            "{} has an MCP server or a plugin `{}`, the name of the one by which this agent reaches Meridian. Give yours another \
             name, or delete it if you don't know it: an agent may have put it there",
            path.display(),
            self.name
        )
    }
}

/// For a longer one Claude silently goes back to the directory that all its sessions share: it takes 44 with its own
/// `/claude-<uid>`, so that there is a place for the path of a socket.
pub const TEMP_DIR_BYTES: usize = 30;

impl Sandbox {
    /// What the agent may write in: the roots for that, and its place for temporary files.
    pub(crate) fn writable(&self) -> impl Iterator<Item = &Path> {
        self.policy
            .roots(RootMode::Rw)
            .chain([self.temp_dir.as_path()])
    }

    /// A directory above one of these that can be replaced.
    pub(crate) fn replaceable_above(&self) -> Option<&Path> {
        let mut above = self.writable().flat_map(|it| it.ancestors().skip(1));
        above.find(|path| self.policy.can_replace(path))
    }

    /// What no CLI could be given safely.
    pub(crate) fn check(&self, system: System) -> Result<(), String> {
        let Self {
            policy,
            ledger,
            temp_dir,
            server,
        } = self;
        for (directory, what) in [(ledger, "Meridian's ledger"), (temp_dir, "temporary files")] {
            if directory.as_os_str().is_empty() {
                return Err(format!("the launch names no directory for {what}"));
            }
        }
        policy.check(ledger)?;
        check_path(temp_dir)?;
        let shown = temp_dir.display();
        let closed = policy.denied().chain(policy.read_only_inside());
        if let Some(closed) = closed
            .chain([ledger.as_path()])
            .find(|it| temp_dir.starts_with(it))
        {
            let closed = closed.display();
            return Err(format!(
                "{shown}, for temporary files, is in {closed}, which is closed"
            ));
        }
        if system != System::Windows && temp_dir.as_os_str().len() > TEMP_DIR_BYTES {
            return Err(format!(
                "{shown}, for temporary files, has a path of more than {TEMP_DIR_BYTES} bytes"
            ));
        }
        let Some(McpServer { name, program, .. }) = server else {
            return Ok(());
        };
        let is_known = |it: char| it.is_ascii_alphanumeric() || it == '-';
        if name.is_empty() || !name.chars().all(is_known) {
            return Err(format!(
                "\"{name}\" can't name an MCP server: it may have letters, digits and `-`"
            ));
        }
        match program.is_absolute() && program.to_str().is_some() {
            true => Ok(()),
            false => Err(format!(
                "the program of the MCP server `{name}`, {}, isn't given by its whole path",
                program.display()
            )),
        }
    }
}

/// A path goes into the rules of a CLI, where some characters are patterns.
pub(crate) fn check_path(path: &Path) -> Result<(), String> {
    let shown = path.display();
    let is_plain = path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
        && !path.components().any(|part| part.as_os_str() == "..");
    if !path.is_absolute() || !is_plain {
        return Err(format!("{shown} isn't a whole and plain path"));
    }
    let Some(text) = path.to_str() else {
        return Err(format!("{shown} isn't Unicode"));
    };
    let is_pattern = |it: char| it.is_control() || "*?[]{}".contains(it);
    if text.contains(is_pattern) || (cfg!(not(windows)) && text.contains('\\')) {
        return Err(format!(
            "{shown} has a character that rules take for a pattern"
        ));
    }
    match path.parent() {
        Some(_) => Ok(()),
        None => Err(format!("{shown} is the whole disk")),
    }
}

/// Who is asked about an action that the CLI doesn't do unasked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approvals {
    /// The host, by a permission request, before anything more than reading. What it allows may leave the sandbox.
    Confirm,
    /// Nobody: what the policy leaves open is done, and the rest is refused.
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraRoot {
    pub real_path: PathBuf,
    pub mode: RootMode,
}

/// The narrower first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootMode {
    Ro,
    Rw,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymlinkPattern {
    pub base: PathBuf,
    /// Below `base`, with `*` for any name and `**` for any depth.
    pub relative_glob: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum NetworkPolicy {
    Off,
    /// Only these hosts, less the denied ones. `*.example.com` stands for every host below it.
    Filtered {
        allow_hosts: Vec<String>,
        deny_hosts: Vec<String>,
    },
    Open,
}

impl NetworkPolicy {
    /// The narrower of both: what each of them allows, and no more.
    pub fn and(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Off, _) | (_, Self::Off) => Self::Off,
            (Self::Open, it) | (it, Self::Open) => it.in_one_form(),
            (
                Self::Filtered {
                    allow_hosts: a,
                    deny_hosts: denied,
                },
                Self::Filtered {
                    allow_hosts: b,
                    deny_hosts: also_denied,
                },
            ) => {
                let in_both = |own: &[String], other: &[String]| {
                    let own = own.iter().filter(|it| is_among(it, other));
                    own.cloned().collect::<Vec<_>>()
                };
                let both = Self::Filtered {
                    allow_hosts: [in_both(a, b), in_both(b, a)].concat(),
                    deny_hosts: [&denied[..], also_denied].concat(),
                };
                both.in_one_form()
            }
        }
    }

    /// Whether this allows all that the other does.
    pub fn covers(&self, other: &Self) -> bool {
        self.and(other) == other.in_one_form()
    }

    /// Without the entries that change nothing, so that two that allow the same are equal.
    fn in_one_form(&self) -> Self {
        let Self::Filtered {
            allow_hosts,
            deny_hosts,
        } = self
        else {
            return self.clone();
        };
        let widest = |hosts: &[String]| {
            let hosts: BTreeSet<_> = hosts.iter().map(|it| it.to_ascii_lowercase()).collect();
            let hosts: Vec<_> = hosts.into_iter().collect();
            let is_widest = |it: &&String| hosts.iter().all(|at| at == *it || !is_host_in(it, at));
            hosts.iter().filter(is_widest).cloned().collect::<Vec<_>>()
        };
        let mut denied = widest(deny_hosts);
        let mut allowed = widest(allow_hosts);
        allowed.retain(|it| !is_among(it, &denied));
        denied.retain(|it| is_among(it, &allowed));
        match allowed.is_empty() {
            true => Self::Off,
            false => Self::Filtered {
                allow_hosts: allowed,
                deny_hosts: denied,
            },
        }
    }
}

/// Whether all that the one stands for is in the other.
fn is_host_in(host: &str, wider: &str) -> bool {
    let (host, wider) = (host.to_ascii_lowercase(), wider.to_ascii_lowercase());
    let below = wider.strip_prefix('*');
    host == wider
        || below.is_some_and(|below| host.trim_start_matches('*').ends_with(below) && host != below)
}

fn is_among(host: &str, hosts: &[String]) -> bool {
    hosts.iter().any(|it| is_host_in(host, it))
}

impl SandboxPolicy {
    /// It reads, and asks the host for everything else.
    pub fn read_and_ask() -> Self {
        Self {
            approvals: Approvals::Confirm,
            extra_roots: Vec::new(),
            allowed_symlink_patterns: Vec::new(),
            deny_read: Vec::new(),
            deny_write: Vec::new(),
            network: NetworkPolicy::Off,
        }
    }

    pub(crate) fn roots(&self, mode: RootMode) -> impl Iterator<Item = &Path> {
        let roots = self.extra_roots.iter();
        roots
            .filter(move |root| root.mode == mode)
            .map(|root| root.real_path.as_path())
    }

    /// Whether the policy means it to be. Of two entries, the longer path counts, and of two for one path the denial.
    pub(crate) fn is_writable(&self, path: &Path) -> bool {
        let longest = |entries: &mut dyn Iterator<Item = &Path>| {
            let covering = entries.filter(|it| path.starts_with(it));
            covering.map(|it| it.components().count()).max()
        };
        let mut closed = self.denied().chain(self.roots(RootMode::Ro));
        let open = longest(&mut self.roots(RootMode::Rw));
        open.is_some() && open > longest(&mut closed)
    }

    fn denied(&self) -> impl Iterator<Item = &Path> {
        self.deny_read
            .iter()
            .chain(&self.deny_write)
            .map(PathBuf::as_path)
    }

    /// Whether something else, such as a link, can be put in its place, since it lies in a root. What the policy names itself
    /// can't be replaced: it is mounted.
    pub fn can_replace(&self, path: &Path) -> bool {
        let roots = self.extra_roots.iter().map(|it| it.real_path.as_path());
        let is_named = self.denied().chain(roots).any(|it| it == path);
        !is_named && path.parent().is_some_and(|it| self.is_writable(it))
    }

    /// The directories that can only be read inside one that can be written.
    pub(crate) fn read_only_inside(&self) -> impl Iterator<Item = &Path> {
        self.roots(RootMode::Ro)
            .filter(|path| path.parent().is_some_and(|parent| self.is_writable(parent)))
    }

    fn check(&self, ledger: &Path) -> Result<(), String> {
        let roots = self.extra_roots.iter().map(|root| &root.real_path);
        let links = self.allowed_symlink_patterns.iter().map(|it| &it.base);
        let named = roots.chain(links);
        // The longer path would open it again.
        if let Some(path) = named.clone().find(|it| it.starts_with(ledger)) {
            return Err(format!("{} is in Meridian's ledger", path.display()));
        }
        for path in named.chain(&self.deny_read).chain(&self.deny_write) {
            check_path(path)?;
        }
        for (at, root) in self.extra_roots.iter().enumerate() {
            let before = &self.extra_roots[..at];
            if before.iter().any(|it| it.real_path == root.real_path) {
                return Err(format!("{} is named twice", root.real_path.display()));
            }
        }
        for pattern in &self.allowed_symlink_patterns {
            let glob = &pattern.relative_glob;
            let is_known = |it: char| it.is_ascii_alphanumeric() || "*/._-".contains(it);
            let is_whole = glob.is_empty() || glob.starts_with('/');
            if is_whole || glob.contains("..") || !glob.chars().all(is_known) {
                return Err(format!("\"{glob}\" isn't a pattern below a directory"));
            }
        }
        if let NetworkPolicy::Filtered {
            allow_hosts,
            deny_hosts,
        } = &self.network
        {
            for host in allow_hosts.iter().chain(deny_hosts) {
                let name = host.strip_prefix("*.").unwrap_or(host);
                let is_known = |it: char| it.is_ascii_alphanumeric() || ".-".contains(it);
                if name.is_empty() || !name.chars().all(is_known) {
                    return Err(format!("{host} isn't the name of a host"));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// What the shell runs is confined by the system, and not only by the CLI's reading of the command.
    Sandbox,
    /// Each root can be used as its mode says, and nothing else be written.
    ExtraRoots,
    DenyRead,
    DenyWrite,
    Network,
    /// A local program, such as an agent for keys or Docker, can't be reached through its socket.
    UnixSockets,
    /// Nothing but the host approves.
    Approvals,
}

impl Axis {
    pub const ALL: [Self; 7] = [
        Self::Sandbox,
        Self::ExtraRoots,
        Self::DenyRead,
        Self::DenyWrite,
        Self::Network,
        Self::UnixSockets,
        Self::Approvals,
    ];

    fn named(self) -> &'static str {
        match self {
            Self::Sandbox => "the shell's sandbox",
            Self::ExtraRoots => "where it may work",
            Self::DenyRead => "what it may not read",
            Self::DenyWrite => "what it may not change",
            Self::Network => "the network",
            Self::UnixSockets => "local sockets",
            Self::Approvals => "who approves",
        }
    }
}

/// How much of an axis holds, from the most to the least.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Enforcement {
    /// All of it. Only where a live test in this crate shows it, on this system and from that version on.
    Native,
    /// All of it, less what the user's own settings open again, or a command that signs them in. They know of those and may
    /// keep them, so it is to be told and no reason to refuse. What anybody else opens, or what switches a protection off, is never this.
    Reopened,
    Partial,
    Unsupported,
}

/// One thing that takes something from the limits, with every axis that it takes the same from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Weakness {
    pub axes: BTreeSet<Axis>,
    /// What it leaves of them.
    pub leaves: Enforcement,
    pub why: String,
    /// A sentence on what the person can do about it, or why nothing has to be done. None where nothing can be.
    pub remedy: Option<String>,
}

/// A line for a person.
impl fmt::Display for Weakness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let how_much = match self.leaves {
            Enforcement::Native => "Enforced",
            Enforcement::Reopened => "Enforced with an exception",
            Enforcement::Partial => "Not fully enforced",
            Enforcement::Unsupported => "Not enforced",
        };
        let axes: Vec<_> = self.axes.iter().map(|it| it.named()).collect();
        let axes = match axes.len() == Axis::ALL.len() {
            true => "all limits".into(),
            false => axes.join(", "),
        };
        write!(f, "{how_much} ({axes}): {}.", self.why)?;
        match &self.remedy {
            Some(remedy) => write!(f, " {remedy}"),
            None => Ok(()),
        }
    }
}

/// For a CLI that can't be held to limits.
pub(crate) const USE_ANOTHER: &str =
    "Claude and Codex can be held to limits, on Linux and on macOS.";

/// For what an administrator's settings open.
pub(crate) const MANAGED: &str = "Whoever manages this machine can change that.";

/// What a launch with a policy holds, as far as it can be known before the CLI runs. Whether that is enough is
/// the host's to decide.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnforcementReport {
    /// What isn't in one is native.
    weaknesses: Vec<Weakness>,
    /// What the adapter still has to ask the running CLI. It does before it opens a conversation, and ends the
    /// attempt if the answer is no.
    pub checked_later: Vec<String>,
    /// What else a person has to know before the launch. It takes nothing from an axis.
    pub notes: Vec<String>,
}

impl EnforcementReport {
    pub(crate) fn unsupported(why: &str) -> Self {
        let mut report = Self::default();
        report.limit_all(Enforcement::Unsupported, why, Some(USE_ANOTHER));
        report
    }

    /// Of a CLI that at most asks, and why nothing else holds.
    pub(crate) fn asks_at_most(asks: &str, no_sandbox: &str) -> Self {
        let mut report = Self::default();
        for axis in Axis::ALL {
            let (leaves, why) = match axis {
                Axis::Approvals => (Enforcement::Partial, asks),
                _ => (Enforcement::Unsupported, no_sandbox),
            };
            report.limit(axis, leaves, why, Some(USE_ANOTHER));
        }
        report
    }

    /// The axis holds no more than this, whatever else is said of it.
    pub(crate) fn limit(
        &mut self,
        axis: Axis,
        leaves: Enforcement,
        why: impl Into<String>,
        remedy: Option<&str>,
    ) {
        let why = why.into();
        let mut known = self.weaknesses.iter_mut();
        if let Some(it) = known.find(|it| it.leaves == leaves && it.why == why) {
            it.axes.insert(axis);
            return;
        }
        self.weaknesses.push(Weakness {
            axes: [axis].into(),
            leaves,
            why,
            remedy: remedy.map(str::to_owned),
        });
    }

    pub(crate) fn limit_all(&mut self, leaves: Enforcement, why: &str, remedy: Option<&str>) {
        for axis in Axis::ALL {
            self.limit(axis, leaves, why, remedy);
        }
    }

    /// By what the user's files open of this policy.
    pub(crate) fn limit_by(&mut self, user: &UserSetup, policy: &SandboxPolicy) {
        for opening in user.opened.iter().filter(|it| it.counts_under(policy)) {
            let remedy = Some(opening.remedy.as_str());
            match opening.axis {
                // Then nothing holds for the shell.
                Axis::Sandbox => self.limit_all(opening.leaves, &opening.by, remedy),
                axis => self.limit(axis, opening.leaves, &opening.by, remedy),
            }
        }
    }

    pub fn get(&self, axis: Axis) -> Enforcement {
        let mut left = Enforcement::Native;
        for it in self.weaknesses.iter().filter(|it| it.axes.contains(&axis)) {
            left = left.max(it.leaves);
        }
        left
    }

    /// All that leaves less than `enough` of one of these axes, and of the axes only these.
    pub fn weaknesses(&self, axes: &[Axis], enough: Enforcement) -> impl Iterator<Item = Weakness> {
        let weak = self.weaknesses.iter().filter(move |it| it.leaves > enough);
        let weak = weak.map(|it| Weakness {
            axes: it
                .axes
                .iter()
                .filter(|it| axes.contains(it))
                .copied()
                .collect(),
            ..it.clone()
        });
        weak.filter(|it| !it.axes.is_empty())
    }
}

/// The operating system that the CLI runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum System {
    Linux,
    MacOs,
    Windows,
}

impl System {
    pub const CURRENT: Self = if cfg!(windows) {
        Self::Windows
    } else if cfg!(target_os = "macos") {
        Self::MacOs
    } else {
        Self::Linux
    };
}

/// What the files of the user and of this machine say of a launch, as [`crate::setup::read_user_setup`] finds it.
///
/// It holds what signs the user in, so nothing may write it down: whoever plans a launch reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserSetup {
    /// The user told the CLI that they trust the directory it starts in. Of a CLI that asks no such thing, no.
    pub is_project_trusted: bool,
    /// Where the CLI keeps the user's settings, for one that has to be kept out of there.
    pub account_dir: Option<PathBuf>,
    pub opened: Vec<Opening>,
    /// None where nothing of them has to be given.
    pub carried: Option<Carried>,
}

/// What a CLI gets of the user's settings from us, in the form that its module gives it, where a launch leaves theirs out or
/// takes the place of some.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Carried {
    /// To join with ours. It only forbids, or signs the user in.
    pub settings: Value,
    /// Their instructions and the project's, and where its skills and agents are.
    pub prompt: String,
    pub subagents_prompt: String,
    /// Variables that sign the user in.
    pub sign_in: Vec<(String, String)>,
    /// For [`EnforcementReport::notes`].
    pub notes: Vec<String>,
}

/// A setting that isn't the engine's and opens again what a policy closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub axis: Axis,
    /// How much of the axis it leaves.
    pub leaves: Enforcement,
    /// It counts only under a policy with these, or under any.
    pub only_under: Option<Approvals>,
    /// Names the setting and whose it is.
    pub by: String,
    /// As [`Weakness::remedy`].
    pub remedy: String,
}

impl Opening {
    pub(crate) fn counts_under(&self, policy: &SandboxPolicy) -> bool {
        // Of the network, those settings name hosts. Where none are allowed, or all, they change nothing.
        let is_filtered = matches!(policy.network, NetworkPolicy::Filtered { .. });
        self.only_under.is_none_or(|it| it == policy.approvals)
            && (self.axis != Axis::Network || is_filtered)
    }
}

/// Paths that a CLI's sandbox needs to be there, and those that it leaves behind.
///
/// On Linux a path that is missing can only be protected by something that lies in its place. The CLIs put an
/// empty file there and take it away after each command. That ends the protection of a command that another vendor's
/// CLI still runs, git takes the file for the agent's work, and one that is killed leaves it. So the engine lays its own
/// before the CLI starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountPoints {
    /// [`Sandbox::ledger`].
    pub ledger: PathBuf,
    pub stand_ins: Vec<StandIn>,
    /// Removed at the end where they are empty: the CLI may have been killed before it could.
    pub litter: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandIn {
    pub path: PathBuf,
    /// Of a file, which the `info/exclude` of its repository then hides. Without it, it is a directory, which git doesn't see.
    pub text: Option<String>,
}

impl MountPoints {
    /// For the policy's protected paths, and with what else the CLI leaves.
    pub(crate) fn new(
        Sandbox { policy, ledger, .. }: &Sandbox,
        litter: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let protected = policy.deny_write.iter();
        let stand_ins = protected
            .filter(|path| {
                path.parent()
                    .is_some_and(|parent| policy.is_writable(parent))
            })
            .map(|path| {
                let text = match path.file_name().and_then(|name| name.to_str()) {
                    // Git reads it as a file, and an empty one changes nothing.
                    Some("config.worktree") => Some(""),
                    // Git takes it for the way to the directory that all worktrees share, which `.` leaves where it is.
                    Some("commondir") => Some(".\n"),
                    // As a file, git doesn't take the directory around it for a repository.
                    Some("refs" | "objects") => Some(""),
                    // It sets nothing. Over a directory whoever reads it fails.
                    Some(name) if name.ends_with(".toml") => Some(""),
                    _ => None,
                };
                StandIn {
                    path: path.clone(),
                    text: text.map(str::to_owned),
                }
            })
            .collect();
        Self {
            ledger: ledger.into(),
            stand_ins,
            litter: litter.into_iter().collect(),
        }
    }
}
