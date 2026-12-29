//! What a sandboxed agent may touch, as the policy that its CLI's own sandbox is given, and how much of that it holds.
//!
//! **[`Confinement::new`] makes the policy, and [`Confinement::plan`] the launch under it.** Nothing changes the policy in
//! between, so the plan's report is about the policy that runs. The daemon decides by such a plan and hands the same
//! `Confinement` to the shim, which plans again.
//!
//! **All that is in Meridian's home is closed to reading but what [`OPEN`] names**, so whatever comes there later is closed
//! at the next launch. **A new secret belongs in `secrets/`:** on Linux a sandbox lies over the file that was there when a
//! command began, so one that is replaced or made meanwhile is open to that command. A closed directory stays closed.
//!
//! **What a person's own tools run or obey is closed to writing** at the root of every directory that can be written.
//! A link in such a place is refused: Claude's sandbox on Linux lets an agent put something else there, and in Codex's no
//! command runs then.

mod version;

pub use version::Versions;

use crate::git::Linked;
use crate::grants::Grants;
use crate::limits::{Sandbox, refused};
use crate::platform::{private_directory, socket_directory};
use crate::transport::{Home, error};
use meridian_engine::adapter::{
    Approvals, ExtraRoot, LaunchPlan, LaunchRequest, NetworkPolicy, RootMode, SandboxPolicy,
    plan_launch,
};
use meridian_engine::plain_path;
use meridian_engine::setup::read_user_setup;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// What of Meridian's home an agent can read.
const OPEN: [&str; 2] = [
    // This build's `meridian`, which is on every agent's `PATH`, is in it. The log and the locks beside it hold no secret.
    "run",
    // What this machine is called.
    "machine.json",
];

/// Of its home what has to be there before an agent starts, and what is closed even where it isn't.
const OWN_DIRECTORIES: [&str; 4] = ["hub", "hub-server", "secrets", "state"];
const CONFIGURATION: &str = "config.toml";

/// Where the engine keeps its ledger. It is in a closed directory, and the same for every launch.
const LEDGER: &str = "state/sandbox";

/// What of Python Meridian's home an agent can read: clones of the contexts that agents are given, and of other projects.
const OPEN_IN_PYTHONS: [&str; 2] = ["git", "ref"];

/// What the CLIs run or read as settings, in the directory that they start in.
const OF_CLIS: [&str; 8] = [
    ".claude",
    ".codex",
    ".opencode",
    ".pi",
    ".agy",
    ".agents",
    ".mcp.json",
    "opencode.json",
];

/// Of a repository that an agent may commit in: what git runs, where it leads to, and what belongs to other checkouts.
const OF_A_REPOSITORY: [&str; 6] = [
    "hooks",
    "config",
    "config.worktree",
    "commondir",
    "modules",
    "worktrees",
];
const OF_A_WORKTREE: [&str; 3] = ["gitdir", "commondir", "config.worktree"];
/// What a commit writes that all worktrees share.
const SHARED: [&str; 3] = ["objects", "refs", "logs"];

/// What decides how far an agent's CLI is let. Every path is a real one.
#[derive(Debug, Clone)]
pub struct Bounds<'a> {
    pub grants: &'a Grants,
    pub sandbox: Sandbox,
    /// The main checkout. `None` outside of a project.
    pub project_root: Option<&'a Path>,
    pub task_dir: &'a Path,
    /// Where the CLI starts.
    pub cwd: &'a Path,
    pub network: NetworkPolicy,
    pub home: &'a Home,
    /// [`crate::transport::other_homes`].
    pub other_homes: &'a [PathBuf],
    /// `notify.smtp_password_file`.
    pub password_file: Option<&'a Path>,
}

/// The policy of one launch, with all that it needs to be planned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confinement {
    policy: SandboxPolicy,
    ledger: PathBuf,
    /// For a person: what the agent can't do although its grants look like it.
    pub notes: Vec<String>,
}

impl Confinement {
    /// `None` for an agent that isn't sandboxed. It reads the disk as it is now, so it is made for each launch.
    pub fn new(bounds: &Bounds) -> io::Result<Option<Self>> {
        if bounds.sandbox > Sandbox::WorkspaceWrite {
            return Ok(None);
        }
        let grants = match bounds.sandbox {
            Sandbox::ReadOnly => bounds.grants.read_only(),
            _ => bounds.grants.clone(),
        };
        let is_start = |it: &Path| bounds.project_root == Some(it) || bounds.cwd == it;
        let places = bounds.project_root.into_iter();
        let places = places.chain([bounds.cwd, bounds.task_dir]);
        let used = grants.iter().map(|(path, _)| path).chain(places);
        let mut making = Making {
            used: used.map(Path::to_owned).collect(),
            roots: grants.iter().map(|(it, mode)| (it.into(), mode)).collect(),
            grants,
            ..Making::default()
        };
        making.used.iter().try_for_each(|it| must_be_real(it))?;
        for (path, mode) in making.grants.iter() {
            if mode == RootMode::Rw {
                must_be_open(path)?;
            }
        }
        making.close_homes(bounds)?;
        for path in making.used.clone() {
            // A task in a subdirectory is a part of its checkout, unless it is one itself.
            let is_root = making.grants.names(&path) || is_start(&path);
            let is_root = is_root || fs::symlink_metadata(path.join(".git")).is_ok();
            if is_root && making.is_writable(&path) {
                making.protect(&path)?;
            }
        }
        making.hold_in_place();
        let ledger = bounds.home.root.join(LEDGER);
        private_directory(&ledger, &bounds.home.root)?;
        Ok(Some(making.finish(bounds.network.clone(), ledger)))
    }

    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    /// Give the request this policy and what the engine needs to know for its report, which is the plan's `enforcement`.
    /// `environment` is all that the CLI will get but for what the request and the plan add. It waits for the CLI to say
    /// its version.
    pub fn plan(
        &self,
        request: &mut LaunchRequest,
        environment: &[(String, String)],
        versions: &Versions,
    ) -> io::Result<LaunchPlan> {
        let planned = |request: &LaunchRequest| {
            let refused = |why| error(io::ErrorKind::InvalidInput, format!("{why}"));
            plan_launch(request).map_err(refused)
        };
        request.sandbox = Some(self.policy.clone());
        request.ledger.clone_from(&self.ledger);
        let environment = environment.iter();
        let environment: Vec<(OsString, OsString)> = environment
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        request.user = Some(read_user_setup(request, &environment)?);
        // The plan says which program it is.
        let program = planned(request)?.program;
        request.cli_version = versions.of(&program, &environment)?;
        planned(request)
    }
}

#[derive(Default)]
struct Making {
    grants: Grants,
    /// The grants and the three places.
    used: BTreeSet<PathBuf>,
    roots: BTreeMap<PathBuf, RootMode>,
    /// To reading and to writing.
    closed: BTreeSet<PathBuf>,
    /// To writing.
    kept: BTreeSet<PathBuf>,
    notes: Vec<String>,
}

impl Making {
    fn is_writable(&self, path: &Path) -> bool {
        self.grants.mode_at(path) == Some(RootMode::Rw)
    }

    fn close_homes(&mut self, bounds: &Bounds) -> io::Result<()> {
        let home = &bounds.home.root;
        for name in OWN_DIRECTORIES {
            private_directory(&home.join(name), home)?;
        }
        if let Some(inside) = self.used.iter().find(|it| it.starts_with(home)) {
            let inside = plain_path(inside);
            return Err(refused(format!(
                "a sandboxed agent can't work in Meridian's own directory, and {} is in it",
                inside.display()
            )));
        }
        self.close_all_but(home, &OPEN, &[CONFIGURATION])?;
        self.kept.insert(home.clone());
        // A caller without a token counts as the owner. It may be outside of the home.
        if let Some(sockets) = socket_directory(home, &bounds.home.id)? {
            self.closed.insert(fs::canonicalize(sockets)?);
        }
        for other in bounds.other_homes {
            // Nothing is made in that one: what is there tells Python Meridian how far it has moved to a new layout.
            let other = match fs::canonicalize(other) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            self.close_all_but(&other, &OPEN_IN_PYTHONS, &[])?;
            // Else a `config.toml` could be put there, and that Meridian runs its hooks. Claude can't open something in it
            // again, and says so in its report. Where no grant is around the home, nothing has to be closed.
            if self.is_writable(&other) {
                for path in OPEN_IN_PYTHONS.map(|it| other.join(it)) {
                    if self.is_writable(&path) {
                        self.reopen(&path);
                    }
                }
                self.kept.insert(other);
            }
        }
        if let Some(file) = bounds
            .password_file
            .and_then(|it| fs::canonicalize(it).ok())
        {
            self.closed.insert(file);
        }
        Ok(())
    }

    /// `always` may be missing.
    fn close_all_but(&mut self, home: &Path, open: &[&str], always: &[&str]) -> io::Result<()> {
        let mut names: BTreeSet<OsString> = always.iter().map(OsString::from).collect();
        for entry in fs::read_dir(home)? {
            names.insert(entry?.file_name());
        }
        for name in names {
            if open.iter().any(|it| name == *it) {
                continue;
            }
            let path = home.join(name);
            let path = match fs::canonicalize(&path) {
                Ok(real) => real,
                // A link to nothing.
                Err(_) if fs::symlink_metadata(&path).is_ok() => continue,
                Err(_) => path,
            };
            if let Some(inside) = self.used.iter().find(|it| it.starts_with(&path)) {
                let (inside, path) = (plain_path(inside), plain_path(&path));
                return Err(refused(format!(
                    "a sandboxed agent can't work in {}: Meridian keeps {} closed to it",
                    inside.display(),
                    path.display()
                )));
            }
            self.closed.insert(path);
        }
        Ok(())
    }

    fn keep(&mut self, path: PathBuf) -> io::Result<()> {
        if fs::symlink_metadata(&path).is_ok_and(|it| it.is_symlink()) {
            return Err(refused(format!(
                "{} is a link, and a sandbox can't keep an agent from putting something else there. Put what it leads to \
                 in its place",
                plain_path(&path).display()
            )));
        }
        self.kept.insert(path);
        Ok(())
    }

    fn keep_in(&mut self, directory: &Path, names: &[&str]) -> io::Result<()> {
        let mut paths = names.iter().map(|name| directory.join(name));
        paths.try_for_each(|path| self.keep(path))
    }

    /// The root of something that can be written, and the git directory that a commit in it needs.
    fn protect(&mut self, directory: &Path) -> io::Result<()> {
        self.keep_in(directory, &OF_CLIS)?;
        let git = directory.join(".git");
        match fs::symlink_metadata(&git) {
            Ok(found) if found.is_dir() => {
                if self.is_writable(&git) {
                    self.reopen(&git);
                    self.open_shared(&git);
                    self.keep_in(&git, &OF_A_REPOSITORY)?;
                }
                Ok(())
            }
            Ok(_) => {
                self.keep(git)?;
                self.open_worktree(directory)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.keep(git)?;
                // Git takes a directory with these for a repository, and obeys the `config` in it.
                if directory.join("HEAD").is_file() {
                    self.keep_in(directory, &OF_A_REPOSITORY)
                } else {
                    self.keep(directory.join("HEAD"))
                }
            }
            Err(error) => Err(error),
        }
    }

    /// The agent can write the `.git` file wherever it isn't kept, so the repository has to have this worktree too, and to
    /// be one that the agent was given, if only to read.
    fn open_worktree(&mut self, directory: &Path) -> io::Result<()> {
        let shown = plain_path(directory);
        let shown = shown.display();
        let Some(linked) = Linked::read(directory) else {
            return Err(refused(format!(
                "{shown} is a submodule, or keeps its git directory elsewhere. A sandboxed agent can't commit there: give it \
                 the checkout around it, or a worktree"
            )));
        };
        let common = plain_path(&linked.common);
        let common = common.display();
        if !linked.is_registered_at(directory) {
            self.notes.push(format!(
                "nothing can be committed in {shown}, since {common} has that worktree at another place. To repair it, run: \
                 git worktree repair"
            ));
        } else if self.grants.mode_at(&linked.common).is_none() {
            self.notes.push(format!(
                "nothing can be committed in {shown}, since the agent wasn't given its repository, {common}"
            ));
        } else {
            self.reopen(&linked.git_dir);
            self.open_shared(&linked.common);
            self.keep_in(&linked.git_dir, &OF_A_WORKTREE)?;
        }
        Ok(())
    }

    /// Each by itself also where the whole repository can be written: on Linux an agent could otherwise put a link in the
    /// place of one, and lead another agent's sandbox elsewhere.
    fn open_shared(&mut self, common: &Path) {
        for name in SHARED {
            self.reopen(&common.join(name));
        }
    }

    /// Where a link is, nothing is opened, since it may lead anywhere.
    fn reopen(&mut self, directory: &Path) {
        if fs::symlink_metadata(directory).is_ok_and(|it| it.is_dir()) {
            let mode = self.roots.entry(directory.to_owned());
            mode.or_insert(RootMode::Rw);
        }
    }

    /// On Linux only what a policy names can't be renamed. So it also names each directory between a root and what it says
    /// of something further in: an agent could put another one in its place, without what is closed in there.
    fn hold_in_place(&mut self) {
        let named = |it: &Path| {
            let mode = self.roots.get(it).copied();
            let is_denied = self.closed.contains(it) || self.kept.contains(it);
            (is_denied || mode.is_some()).then_some(!is_denied && mode == Some(RootMode::Rw))
        };
        // As the policy has it, not as the grants do: something kept may be around it.
        let is_open = |it: &Path| it.ancestors().find_map(named) == Some(true);
        let all = self.roots.keys().chain(&self.closed).chain(&self.kept);
        let above = all.flat_map(|it| it.ancestors().skip(1));
        let between = above.filter(|it| named(it).is_none() && is_open(it));
        let between: Vec<_> = between.map(|it| (it.to_owned(), RootMode::Rw)).collect();
        self.roots.extend(between);
    }

    fn finish(self, network: NetworkPolicy, ledger: PathBuf) -> Confinement {
        let roots = self.roots.into_iter();
        let roots = roots.map(|(real_path, mode)| ExtraRoot { real_path, mode });
        let policy = SandboxPolicy {
            approvals: Approvals::Deny,
            extra_roots: roots.collect(),
            allowed_symlink_patterns: Vec::new(),
            deny_read: self.closed.iter().cloned().collect(),
            deny_write: self.kept.union(&self.closed).cloned().collect(),
            network,
        };
        Confinement {
            policy,
            ledger,
            notes: self.notes,
        }
    }
}

/// What is kept in one agent's policy would be open to another that is granted that very place, so a parent could do by a
/// child what it can't do itself. Claude makes its worktrees in `.claude`, and those are checkouts of their own.
fn must_be_open(path: &Path) -> io::Result<()> {
    let is_named = |names: &[&str]| {
        let mut parts = path.components();
        parts.any(|it| {
            let part = it.as_os_str();
            names.iter().any(|name| part.eq_ignore_ascii_case(name))
        })
    };
    let is_worktree = || Linked::read(path).is_some_and(|it| it.is_registered_at(path));
    if is_named(&[".git"]) || is_named(&OF_CLIS) && !is_worktree() {
        return Err(refused(format!(
            "a sandboxed agent can't write in {}: what is there runs, or is obeyed, outside of its sandbox",
            plain_path(path).display()
        )));
    }
    Ok(())
}

/// A grant is of the directory that was there when it was given, not of what a link in its path leads to by now.
fn must_be_real(path: &Path) -> io::Result<()> {
    let shown = plain_path(path);
    let shown = shown.display();
    let real = fs::canonicalize(path)
        .map_err(|problem| error(problem.kind(), format!("{shown}: {problem}")))?;
    if plain_path(&real) != plain_path(path) {
        let real = plain_path(&real);
        let real = real.display();
        return Err(refused(format!(
            "{shown} leads to {real} now, which isn't what the agent was given"
        )));
    }
    if !real.is_dir() {
        return Err(refused(format!("{shown} isn't a directory")));
    }
    Ok(())
}
