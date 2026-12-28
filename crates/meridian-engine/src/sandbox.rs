//! What a launch may touch, and how much of that a CLI holds. None of it knows a CLI, and none of it does I/O:
//! each CLI's module turns a policy into its settings and an [`EnforcementReport`] at once, so that neither can
//! say what the other doesn't.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Everything can be read but `deny_read`, and nothing can be written but the roots. Of two paths, the longer one
/// counts. A path is what it is after every link in it was followed, or a CLI ignores it without a word.
///
/// It overrides what the user lets the CLI approve by itself.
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
    /// A directory of the host's, by its canonical path and outside of every repository, where the engine writes down what it lays among the
    /// agents' work. It has to be there, and all launches of a host have the same. No CLI may read or write it, which is
    /// the engine's to add.
    pub ledger: PathBuf,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    Off,
    /// Only these hosts, less the denied ones. `*.example.com` stands for every host below it.
    Filtered {
        allow_hosts: Vec<String>,
        deny_hosts: Vec<String>,
    },
    Open,
}

impl SandboxPolicy {
    /// It reads, and asks the host for everything else.
    pub fn read_and_ask(ledger: PathBuf) -> Self {
        Self {
            approvals: Approvals::Confirm,
            extra_roots: Vec::new(),
            allowed_symlink_patterns: Vec::new(),
            deny_read: Vec::new(),
            deny_write: Vec::new(),
            network: NetworkPolicy::Off,
            ledger,
        }
    }

    pub(crate) fn roots(&self, mode: RootMode) -> impl Iterator<Item = &Path> {
        let roots = self.extra_roots.iter();
        roots
            .filter(move |root| root.mode == mode)
            .map(|root| root.real_path.as_path())
    }

    pub(crate) fn is_writable(&self, path: &Path) -> bool {
        let covering = self
            .extra_roots
            .iter()
            .filter(|root| path.starts_with(&root.real_path));
        let nearest = covering.max_by_key(|root| root.real_path.components().count());
        nearest.is_some_and(|root| root.mode == RootMode::Rw)
    }

    /// A directory above a writable root that can be replaced by a link, since it lies in another one and is none itself.
    pub(crate) fn replaceable_above_root(&self) -> Option<&Path> {
        let is_root = |path: &Path| self.extra_roots.iter().any(|it| it.real_path == path);
        let is_replaceable =
            |path: &&Path| !is_root(path) && path.parent().is_some_and(|it| self.is_writable(it));
        let mut above = self
            .roots(RootMode::Rw)
            .flat_map(|root| root.ancestors().skip(1));
        above.find(is_replaceable)
    }

    /// The directories that can only be read inside one that can be written.
    pub(crate) fn read_only_inside(&self) -> impl Iterator<Item = &Path> {
        self.roots(RootMode::Ro)
            .filter(|path| path.parent().is_some_and(|parent| self.is_writable(parent)))
    }

    /// What no CLI could be given safely. A path goes into the rules of a CLI, where some characters are patterns.
    pub(crate) fn check(&self) -> Result<(), String> {
        let roots = self.extra_roots.iter().map(|root| &root.real_path);
        let links = self.allowed_symlink_patterns.iter().map(|it| &it.base);
        let named = roots.chain(links);
        // The longer path would open it again.
        if let Some(path) = named.clone().find(|it| it.starts_with(&self.ledger)) {
            return Err(format!("{} is in Meridian's ledger", path.display()));
        }
        for path in named.chain(&self.deny_read).chain(&self.deny_write) {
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
            if path.parent().is_none() {
                return Err(format!("{shown} is the whole disk"));
            }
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
}

/// How much of an axis holds, from the most to the least, with a reason to show to a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    /// All of it. Only where a live test in this crate shows it, on this system and from that version on.
    Native,
    /// All of it, less what the user's own settings open again.
    Reopened(String),
    Partial(String),
    Unsupported(String),
}

impl Enforcement {
    fn rank(&self) -> u8 {
        match self {
            Self::Native => 0,
            Self::Reopened(_) => 1,
            Self::Partial(_) => 2,
            Self::Unsupported(_) => 3,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Native => None,
            Self::Reopened(why) | Self::Partial(why) | Self::Unsupported(why) => Some(why),
        }
    }
}

/// What a launch with a policy holds, as far as it can be known before the CLI runs. Whether that is enough is
/// the host's to decide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnforcementReport {
    pub axes: BTreeMap<Axis, Enforcement>,
    /// What the adapter still has to ask the running CLI. It does before it opens a conversation, and ends the
    /// attempt if the answer is no.
    pub checked_later: Vec<String>,
}

impl EnforcementReport {
    pub fn all(enforcement: Enforcement) -> Self {
        Self {
            axes: Axis::ALL
                .map(|axis| (axis, enforcement.clone()))
                .into_iter()
                .collect(),
            checked_later: Vec::new(),
        }
    }

    pub(crate) fn unsupported(why: &str) -> Self {
        Self::all(Enforcement::Unsupported(why.into()))
    }

    /// The axis holds no more than this. Of two that are as weak, the first is kept.
    pub(crate) fn limit(&mut self, axis: Axis, enforcement: Enforcement) {
        let now = self.axes.entry(axis).or_insert(Enforcement::Native);
        if enforcement.rank() > now.rank() {
            *now = enforcement;
        }
    }

    pub(crate) fn limit_all(&mut self, enforcement: &Enforcement) {
        for axis in Axis::ALL {
            self.limit(axis, enforcement.clone());
        }
    }

    pub fn get(&self, axis: Axis) -> &Enforcement {
        &self.axes[&axis]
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

/// What the user's own files say of a launch, as [`crate::read_user_setup`] finds it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserSetup {
    /// The user told the CLI that they trust the directory it starts in. Of a CLI that asks no such thing, no.
    pub is_project_trusted: bool,
    /// Where the CLI keeps the user's settings, for one that has to be kept out of there.
    pub account_dir: Option<PathBuf>,
    /// What their settings open again that a policy closes, and by what.
    pub reopened: BTreeMap<Axis, String>,
    /// What approves an action under a policy that asks the host, before the host hears of it.
    pub unasked: Option<String>,
}

/// Paths that a CLI's sandbox needs to be there, and those that it leaves behind.
///
/// On Linux a path that is missing can only be protected by something that lies in its place. The CLIs put an
/// empty file there and take it away after each command. That ends the protection of a command that another vendor's
/// CLI still runs, git takes the file for the agent's work, and one that is killed leaves it. So the engine lays its own
/// before the CLI starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountPoints {
    /// [`SandboxPolicy::ledger`].
    pub ledger: PathBuf,
    pub stand_ins: Vec<StandIn>,
    /// Removed at the end where they are empty: the CLI may have been killed before it could.
    pub litter: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandIn {
    pub path: PathBuf,
    /// Of a file. Without it, it is a directory, which git doesn't see.
    pub text: Option<String>,
    /// Whether the `info/exclude` of its repository has to hide it.
    pub is_excluded: bool,
}

impl MountPoints {
    /// For the policy's protected paths, and with what else the CLI leaves.
    pub(crate) fn new(policy: &SandboxPolicy, litter: impl IntoIterator<Item = PathBuf>) -> Self {
        let protected = policy.deny_write.iter();
        let stand_ins = protected
            .filter(|path| {
                path.parent()
                    .is_some_and(|parent| policy.is_writable(parent))
            })
            .map(|path| StandIn {
                text: match path.file_name().and_then(|name| name.to_str()) {
                    // Git reads it as a file, and an empty one changes nothing.
                    Some("config.worktree") => Some(String::new()),
                    // Git takes it for the way to the directory that all worktrees share, which `.` leaves where it is.
                    Some("commondir") => Some(".\n".into()),
                    _ => None,
                },
                path: path.clone(),
                is_excluded: false,
            })
            .collect();
        Self {
            ledger: policy.ledger.clone(),
            stand_ins,
            litter: litter.into_iter().collect(),
        }
    }
}
