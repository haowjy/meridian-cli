//! What a sandboxed agent may touch, as the policy that its CLI's own sandbox is given, and how much of that it holds.
//!
//! **[`Confinement::new`] makes the policy, and [`Confinement::plan`] the launch under it.** Nothing changes the policy in
//! between, so the plan's report is about the policy that runs. The daemon decides by such a plan and hands the same
//! `Confinement` to the shim, which plans again.
//!
//! **All that is in Meridian's home is closed to reading but what [`OPEN`] names**, so whatever comes there later is closed
//! at the next launch. **A new secret belongs in `secrets/`:** on Linux a sandbox lies over the file that was there when a
//! command began, so one that is replaced or made meanwhile is open to that command. A closed directory stays closed.
//! Python Meridian's home is closed in the same way, by what is there at the launch.
//!
//! **What a person's own tools run or obey is closed to writing** at the root of every directory that can be written.
//! A link in such a place is refused: Claude's sandbox on Linux lets an agent put something else there, and in Codex's no
//! command runs then.

pub mod temporary;

use crate::config::load::{UNTRACKED, load};
use crate::files;
use crate::git::{Kind, Linked, Signs};
use crate::grants::Grants;
use crate::limits::{Limits, is_meridians, refused};
use crate::platform::{private_directory, socket_directory};
use crate::transport::{Home, error, other_homes};
use crate::version;
use meridian_engine::adapter::{
    Approvals, Axis, Enforcement, ExtraRoot, HarnessKind, LaunchPlan, LaunchRequest, McpServer,
    RootMode, Sandbox, SandboxPolicy, System, capabilities, follows_replaced_roots, plan_launch,
    project_files,
};
use meridian_engine::plain_path;
use meridian_engine::setup::{read_user_setup, users_places};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// What of Meridian's home an agent can read.
const OPEN: [&str; 2] = [
    // This build's `meridian`, which is on every agent's `PATH`.
    "bin",
    // What this machine is called.
    "machine.json",
];

/// Of its home what has to be there before an agent starts, and what is closed even where it isn't.
const OWN_DIRECTORIES: [&str; 5] = [
    "hub",
    "hub-server",
    // Whoever can read a lock can hold it, and then no daemon starts.
    "run",
    "secrets",
    "state",
];
const CONFIGURATION: &str = "config.toml";

/// Where the engine keeps its ledger. It is in a closed directory, and the same for every launch.
const LEDGER: &str = "state/sandbox";

pub fn ledger(home: &Home) -> PathBuf {
    home.root.join(LEDGER)
}

/// The MCP server by which an agent reaches Meridian. Python Meridian tells people to call theirs `meridian`, and one of this name
/// that a person has makes Codex and Antigravity refuse the launch.
const SERVER: &str = "meridian-agent";

/// What of Python Meridian's home an agent can read: clones of the contexts that agents are given, and of other projects.
const OPEN_IN_PYTHONS: [&str; 3] = [
    // Where the contexts are that nobody moved to a repository.
    "context", "git", "ref",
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
const SHARED: [&str; 4] = [
    "objects", "refs", "logs",
    // In place of the refs, in a repository of that format.
    "reftable",
];

/// What decides how far an agent's CLI is let. Every path is a real one.
#[derive(Debug, Clone)]
pub struct Bounds<'a> {
    pub limits: &'a Limits,
    /// The main checkout. `None` outside of a project.
    pub project_root: Option<&'a Path>,
    pub task_dir: &'a Path,
    /// Where the CLI starts.
    pub cwd: &'a Path,
    pub home: &'a Home,
    /// [`crate::transport::other_homes`].
    pub other_homes: &'a [PathBuf],
    /// `notify.smtp_password_file`.
    pub password_file: Option<&'a Path>,
    /// Where agents were started before. One may be further in than the agent may write.
    pub projects: &'a [PathBuf],
    /// Without these the agent isn't started. All of them for one that was given limits, and none where they are its
    /// owner's wish.
    pub must_hold: &'a [Axis],
}

/// A launch that may be started.
#[derive(Debug, Clone)]
pub struct Planned {
    pub launch: LaunchPlan,
    /// As the CLI said it.
    pub version: Option<String>,
    /// For a person: what the agent can't do although its grants look like it, and what its sandbox doesn't hold.
    pub warnings: Vec<String>,
}

/// The policy of one launch, with all that it needs to be planned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Confinement {
    policy: SandboxPolicy,
    ledger: PathBuf,
    /// Where the CLI starts: what is protected goes by that.
    cwd: PathBuf,
    /// This build's `meridian`, which the CLI starts outside of its sandbox.
    meridian: PathBuf,
    must_hold: Vec<Axis>,
    notes: Vec<String>,
}

impl Confinement {
    /// `None` for an agent that isn't sandboxed. It reads the disk as it is now, so it is made for each launch.
    pub fn new(bounds: &Bounds) -> io::Result<Option<Self>> {
        let Some(grants) = bounds.limits.held_to().cloned() else {
            return Ok(None);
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
            let is_root = is_root || Kind::of(&path).is_checkout();
            if is_root && making.is_writable(&path) {
                making.protect(&path)?;
            }
        }
        for path in bounds.projects {
            // By now it may be gone, or something else.
            let is_there = fs::canonicalize(path).is_ok_and(|it| it == *path) && path.is_dir();
            if is_there && making.is_writable(path) && !making.kept.contains(&path.join(".mars")) {
                making.protect_within(path)?;
            }
        }
        making.hold_in_place();
        let ledger = ledger(bounds.home);
        private_directory(&ledger, &bounds.home.root)?;
        Ok(Some(making.finish(bounds, ledger)))
    }

    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    /// Whether an agent is started only if it holds: its limits aren't its owner's wish.
    pub fn must_hold(&self) -> bool {
        !self.must_hold.is_empty()
    }

    /// Of the grants alone. A plan's warnings have them too.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// Give the request this policy, its directory and what the engine needs to know for its report, and refuse where that
    /// doesn't hold what it must. `temp_dir` is [`Sandbox::temp_dir`], and `environment` all that the CLI will get but for what the
    /// request and the plan add. The server gets those of its variables that are Meridian's. It waits for the CLI to say its version.
    pub fn plan(
        &self,
        request: &mut LaunchRequest,
        temp_dir: PathBuf,
        environment: &[(String, String)],
    ) -> io::Result<Planned> {
        // Another agent may have led one elsewhere since the policy was made.
        let roots = self.policy.extra_roots.iter().map(|it| &it.real_path);
        roots
            .chain([&self.cwd])
            .try_for_each(|it| must_be_real(it))?;
        let planned = |request: &LaunchRequest| {
            let refused = |why| error(io::ErrorKind::InvalidInput, format!("{why}"));
            plan_launch(request).map_err(refused)
        };
        request.sandbox = Some(Sandbox {
            policy: self.policy.clone(),
            ledger: self.ledger.clone(),
            temp_dir,
            server: capabilities(request.kind)
                .takes_server
                .then(|| self.server(environment)),
        });
        request.cwd.clone_from(&self.cwd);
        let environment = environment.iter();
        let environment: Vec<(OsString, OsString)> = environment
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        let places = users_places(request, &environment)?;
        let places: Vec<_> = places.iter().map(|it| plain_path(it)).collect();
        let roots = self.policy.extra_roots.iter();
        for root in roots.filter(|it| it.mode == RootMode::Rw) {
            let root = plain_path(&root.real_path);
            let around = places.iter().find(|it| it.starts_with(&root));
            let what_to_do = match around {
                Some(_) => "a directory further in, without that",
                None => "a directory elsewhere",
            };
            let is_place = |it: &Path| places.iter().any(|place| place == it);
            let inside = is_inside(&root, is_place).then_some(&root);
            if let Some(place) = around.or(inside) {
                return Err(refused(format!(
                    "a sandboxed agent can't write in {}: what is in {} decides what you run yourself, outside of its \
                     sandbox. Give it {what_to_do}",
                    root.display(),
                    place.display()
                )));
            }
        }
        request.user = Some(read_user_setup(request, &environment)?);
        // The plan says which program it is.
        let program = planned(request)?.program;
        request.cli_version = version::ask(&program, &self.cwd, environment, &self.ledger)?;
        let launch = planned(request)?;
        let Some(report) = &launch.enforcement else {
            return Err(refused(format!(
                "{} doesn't say what it holds of an agent's limits",
                request.kind.name()
            )));
        };
        let missing = report.weaknesses(&self.must_hold, Enforcement::Reopened);
        let missing: Vec<_> = missing.map(|it| it.to_string()).collect();
        if !missing.is_empty() {
            return Err(refused(format!(
                "{} can't be held to this agent's limits. {}",
                request.kind.name(),
                missing.join(" ")
            )));
        }
        let mut warnings = self.notes.clone();
        warnings.extend(report.notes.clone());
        let weak = report.weaknesses(&Axis::ALL, Enforcement::Native);
        warnings.extend(weak.map(|it| it.to_string()));
        Ok(Planned {
            launch,
            version: request.cli_version.clone(),
            warnings,
        })
    }

    fn server(&self, environment: &[(String, String)]) -> McpServer {
        let own = environment.iter().filter(|(name, _)| is_meridians(name));
        McpServer {
            name: SERVER.to_owned(),
            program: self.meridian.clone(),
            args: vec!["mcp".to_owned()],
            variables: own.map(|(name, _)| name.clone()).collect(),
        }
    }

    /// A place that this agent could put a link in, and through which another one would then write wherever that leads,
    /// with all that its own report says still true. The two may not run at the same time.
    pub fn can_lead_astray(&self, other: &Self, its_cli: HarnessKind) -> Option<PathBuf> {
        if !follows_replaced_roots(its_cli, System::CURRENT) {
            return None;
        }
        let roots = other.policy.extra_roots.iter();
        let written = roots.filter(|it| it.mode == RootMode::Rw);
        let mut on_the_way = written.flat_map(|it| it.real_path.ancestors());
        let place = on_the_way.find(|it| self.policy.can_replace(it));
        place.map(Path::to_owned)
    }
}

/// What is kept at the root of everything that can be written.
fn kept_everywhere() -> impl Iterator<Item = &'static str> {
    project_files().into_iter().chain(UNTRACKED)
}

/// What no sandboxed agent can read, by what is there now: of Meridian's home and Python's, and the owner's password.
fn closed_to_agents(
    home: &Home,
    others: &[PathBuf],
    password_file: Option<&Path>,
) -> io::Result<BTreeSet<PathBuf>> {
    let mut closed = all_but(&home.root, &OPEN, &[CONFIGURATION])?;
    // A caller without a token counts as the owner. It may be outside of the home.
    if let Some(sockets) = socket_directory(&home.root, &home.id)? {
        closed.insert(fs::canonicalize(sockets)?);
    }
    for other in others {
        match all_but(other, &OPEN_IN_PYTHONS, &[]) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            found => closed.extend(found?),
        }
    }
    closed.extend(password_file.and_then(|it| fs::canonicalize(it).ok()));
    Ok(closed)
}

/// `always` may be missing.
fn all_but(home: &Path, open: &[&str], always: &[&str]) -> io::Result<BTreeSet<PathBuf>> {
    let home = fs::canonicalize(home)?;
    let mut names: BTreeSet<OsString> = always.iter().map(OsString::from).collect();
    for entry in fs::read_dir(&home)? {
        names.insert(entry?.file_name());
    }
    let closed = names
        .into_iter()
        .filter(|name| !open.iter().any(|it| name == *it));
    let closed = closed.filter_map(|name| {
        let path = home.join(name);
        match fs::canonicalize(&path) {
            Ok(real) => Some(real),
            // A link to nothing.
            Err(_) if fs::symlink_metadata(&path).is_ok() => None,
            Err(_) => Some(path),
        }
    });
    Ok(closed.collect())
}

/// The text of a file that an agent has named to a program outside of its sandbox. Such a program can't tell which agents are
/// limited, so it reads for none what is closed to one that is.
pub fn read_for_agent(path: &Path) -> io::Result<String> {
    let home = Home::from_environment()?;
    let config = load(&home.root, None, None).map_err(|why| {
        let problem = format!("nothing says which files are closed to agents: {why}");
        error(io::ErrorKind::InvalidData, problem)
    })?;
    let password_file = config.user_config.notify.smtp_password_file.as_deref();
    let closed = closed_to_agents(&home, &other_homes(), password_file)?;
    files::read_where(path, |real| {
        match closed.iter().any(|it| real.starts_with(it)) {
            false => Ok(()),
            true => Err(refused(
                "Meridian keeps this closed to agents. Give the text itself, or run the command in a shell that can read it",
            )),
        }
    })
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
        for path in closed_to_agents(bounds.home, bounds.other_homes, bounds.password_file)? {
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
        self.kept.insert(home.clone());
        for other in bounds.other_homes {
            // Nothing is made in that one: what is there tells Python Meridian how far it has moved to a new layout.
            let other = match fs::canonicalize(other) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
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
        Ok(())
    }

    fn keep(&mut self, path: PathBuf) -> io::Result<()> {
        must_be_no_link(&path)?;
        self.kept.insert(path);
        Ok(())
    }

    fn keep_in(&mut self, directory: &Path, names: &[&str]) -> io::Result<()> {
        let mut paths = names.iter().map(|name| directory.join(name));
        paths.try_for_each(|path| self.keep(path))
    }

    /// The root of something that can be written, and the git directory that a commit in it needs.
    fn protect(&mut self, directory: &Path) -> io::Result<()> {
        for name in kept_everywhere() {
            self.keep(directory.join(name))?;
        }
        let git = directory.join(".git");
        let kind = Kind::of(directory);
        match kind {
            Kind::Main if self.is_writable(&git) => {
                must_be_no_link(&git)?;
                self.reopen(&git);
                self.open_shared(&git);
                self.keep_in(&git, &OF_A_REPOSITORY)?;
            }
            kind => {
                self.keep(git)?;
                match kind {
                    Kind::Linked(linked) => self.open_worktree(directory, &linked)?,
                    Kind::Elsewhere => {
                        return Err(refused(format!(
                            "{} is a submodule, or keeps its git directory elsewhere. A sandboxed agent can't commit there: \
                             give it the checkout around it, or a worktree",
                            plain_path(directory).display()
                        )));
                    }
                    Kind::Bare => {}
                    _ => self.note_a_part(directory),
                }
            }
        }
        self.keep_from_becoming_a_repository(directory)
    }

    /// Another project in what can be written. Nothing is asked of its repository, which may be a submodule.
    fn protect_within(&mut self, directory: &Path) -> io::Result<()> {
        for name in kept_everywhere() {
            self.keep(directory.join(name))?;
        }
        match Kind::of(directory) {
            Kind::Main => self.keep_in(&directory.join(".git"), &OF_A_REPOSITORY),
            _ => Ok(()),
        }
    }

    /// An agent can spoil the `.git` of a checkout, and git then asks whether the root is a repository itself, and obeys its
    /// `config` if so ([`Signs`]). So one of the signs has to stay missing whatever the agents do that run here together, though
    /// each launch goes by what it finds and may find what another agent made of it. This holds, since no agent can change
    /// what the choice of the next one goes by:
    ///
    /// | At the root | Kept |
    /// |---|---|
    /// | always | `commondir`, and of `objects` and `refs` what isn't there. So what was missing stays so for all |
    /// | `objects` and `refs` are there | both of them and `HEAD`, so that all three stay as they are |
    /// | `HEAD` is there | that and the settings, as in every repository. Another agent may have made it, or it is a bare one |
    ///
    /// `HEAD` is kept only where it has to be: on Linux something then lies there, and `git diff HEAD` fails for everybody, as it
    /// could mean that. `root_is_never_a_repository_of_the_agents` asks git about every combination.
    fn keep_from_becoming_a_repository(&mut self, directory: &Path) -> io::Result<()> {
        let signs = Signs::of(directory);
        if let Some(common) = &signs.common {
            return Err(refused(format!(
                "git takes {} for a part of the repository in {}, by the file commondir in it, so a sandboxed agent can't \
                 write there",
                plain_path(directory).display(),
                plain_path(common).display()
            )));
        }
        self.keep(directory.join("commondir"))?;
        let has_both = signs.has_objects && signs.has_refs;
        for (name, is_there) in [("objects", signs.has_objects), ("refs", signs.has_refs)] {
            if !is_there || has_both && !signs.has_head {
                self.keep(directory.join(name))?;
            }
        }
        if signs.has_head || has_both {
            self.keep(directory.join("HEAD"))?;
        }
        if signs.has_head {
            self.keep_in(directory, &OF_A_REPOSITORY)?;
        }
        Ok(())
    }

    fn note_a_part(&mut self, directory: &Path) {
        let mut around = directory.ancestors().skip(1);
        let around = around.find(|it| Kind::of(it).is_checkout());
        if let Some(checkout) = around.filter(|it| !self.is_writable(it)) {
            self.notes.push(format!(
                "nothing can be committed in {}, since the agent may not write in the whole checkout, {}",
                plain_path(directory).display(),
                plain_path(checkout).display()
            ));
        }
    }

    /// The agent can write the `.git` file wherever it isn't kept, so the repository has to have this worktree too, and to
    /// be one that the agent was given, if only to read.
    fn open_worktree(&mut self, directory: &Path, linked: &Linked) -> io::Result<()> {
        let shown = plain_path(directory);
        let shown = shown.display();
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
        // A bare repository has none before the first commit in a worktree, which makes it. Where it can't be made, that
        // commit would fail anyway.
        let _ = fs::create_dir(common.join("logs"));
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

    fn finish(self, bounds: &Bounds, ledger: PathBuf) -> Confinement {
        let roots = self.roots.into_iter();
        let roots = roots.map(|(real_path, mode)| ExtraRoot { real_path, mode });
        let policy = SandboxPolicy {
            approvals: Approvals::Deny,
            extra_roots: roots.collect(),
            allowed_symlink_patterns: Vec::new(),
            deny_read: self.closed.iter().cloned().collect(),
            deny_write: self.kept.union(&self.closed).cloned().collect(),
            network: bounds.limits.network.clone(),
        };
        Confinement {
            policy,
            ledger,
            cwd: bounds.cwd.to_owned(),
            meridian: bounds
                .home
                .launchers()
                .join(format!("meridian{}", std::env::consts::EXE_SUFFIX)),
            must_hold: bounds.must_hold.to_vec(),
            notes: self.notes,
        }
    }
}

fn must_be_no_link(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|it| it.is_symlink()) {
        return Err(refused(format!(
            "{} is a link, and a sandbox can't keep an agent from putting something else there. Put what it leads to in \
             its place",
            plain_path(path).display()
        )));
    }
    Ok(())
}

/// What is kept in one agent's policy would be open to another that is granted that very place, so a parent could do by a
/// child what it can't do itself.
fn must_be_open(path: &Path) -> io::Result<()> {
    let is_named = |it: &Path, name: &str| {
        let own = it.file_name();
        own.is_some_and(|it| it.eq_ignore_ascii_case(name))
    };
    let is_kept = |it: &Path| kept_everywhere().any(|name| is_named(it, name));
    if path.ancestors().any(|it| is_named(it, ".git")) || is_inside(path, is_kept) {
        return Err(refused(format!(
            "a sandboxed agent can't write in {}: what is there runs, or is obeyed, outside of its sandbox. Give it a \
             directory elsewhere",
            plain_path(path).display()
        )));
    }
    Ok(())
}

/// Whether it is one of these places or in one. A worktree there is a checkout like any other, if its repository has it at that
/// place: Claude makes its own in `.claude`, and Codex's app in the user's `.codex`.
fn is_inside(path: &Path, is_place: impl Fn(&Path) -> bool) -> bool {
    let is_worktree =
        |it: &Path| Linked::read(it).is_some_and(|linked| linked.is_registered_at(it));
    let nearest = path.ancestors().find(|it| is_place(it) || is_worktree(it));
    nearest.is_some_and(is_place)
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
