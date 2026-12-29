//! The policy that is made of grants, on a real disk, against what it promises.

use meridian::grants::{Grant, Grants};
use meridian::limits::{Limits, Sandbox};
use meridian::sandbox::{Bounds, Confinement};
use meridian::transport::Home;
use meridian_engine::adapter::RootMode::{self, Ro, Rw};
use meridian_engine::adapter::{Axis, HarnessKind, NetworkPolicy, SandboxPolicy};
use proptest::prelude::*;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Directories that can be granted. `all/main` is a repository with the linked worktrees `all/deep/wt` and `alone`.
const PLACES: [&str; 8] = [
    "all",
    "all/main",
    "all/main/crates/foo",
    "all/deep/wt",
    "all/plain",
    "alone",
    "other",
    "all/main/.claude/worktrees/one",
];

struct Disk {
    _scratch: TempDir,
    root: PathBuf,
    home: Home,
    python: PathBuf,
}

impl Disk {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        for directory in ["all/main/crates/foo", "all/deep", "all/plain", "other"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let python = root.join("all/python");
        for file in [
            "smtp.pass",
            "projects/p/history.jsonl",
            "context/p/kb/page.md",
            "git/kb/page.md",
            "config.toml.bak",
        ] {
            put(&python.join(file));
        }
        let home = Home::open(&root.join("all/next/home")).unwrap();
        let disk = Self {
            _scratch: scratch,
            home,
            python,
            root,
        };
        disk.git("all/main", &["init", "-q"]);
        disk.git("all/main", &["commit", "-q", "--allow-empty", "-m", "x"]);
        for (branch, at) in [
            ("wt", "../deep/wt"),
            ("alone", "../../alone"),
            ("one", ".claude/worktrees/one"),
        ] {
            disk.git("all/main", &["worktree", "add", "-q", "-b", branch, at]);
        }
        // What a launch that was killed leaves holds no repository, and isn't taken for one.
        fs::create_dir(disk.at("all/plain/.git")).unwrap();
        // It makes the directories as they have to be.
        disk.confine(&Grants::default(), "all/main", "all/main")
            .unwrap();
        for file in [
            "secrets/daemon.key",
            "hub/device.key",
            "state/projects/p/journal.jsonl",
            "config.toml",
            "config.toml.bak",
            "run/daemon.log",
            "bin/meridian",
            "machine.json",
        ] {
            put(&disk.home.root.join(file));
        }
        disk
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn git(&self, directory: &str, args: &[&str]) {
        let mut git = Command::new("git");
        git.args(["-c", "user.name=x", "-c", "user.email=x@example.invalid"]);
        let output = git
            .args(args)
            .current_dir(self.at(directory))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    fn grants(&self, all: &[(&str, RootMode)]) -> Grants {
        let all = all.iter().map(|(path, mode)| Grant {
            path: self.at(path),
            mode: *mode,
        });
        Grants::new(all).unwrap()
    }

    fn confine(&self, grants: &Grants, root: &str, task: &str) -> io::Result<Confinement> {
        self.confine_to(grants, root, task, &[], &[])
    }

    fn confine_to(
        &self,
        grants: &Grants,
        root: &str,
        task: &str,
        must_hold: &[Axis],
        projects: &[PathBuf],
    ) -> io::Result<Confinement> {
        let (root, task) = (self.at(root), self.at(task));
        let made = Confinement::new(&Bounds {
            limits: &Limits::new(
                true,
                1,
                Sandbox::WorkspaceWrite,
                grants.clone(),
                NetworkPolicy::Off,
            ),
            project_root: Some(&root),
            task_dir: &task,
            cwd: &root,
            home: &self.home,
            other_homes: &[self.python.clone(), self.at("nowhere")],
            password_file: None,
            projects,
            must_hold,
        });
        Ok(made?.expect("it is sandboxed"))
    }

    #[track_caller]
    fn refusal(&self, all: &[(&str, RootMode)], task: &str) -> String {
        let refused = self.confine(&self.grants(all), "all/main", task);
        refused.unwrap_err().to_string()
    }

    fn files(&self) -> BTreeSet<PathBuf> {
        fn add(directory: &Path, found: &mut BTreeSet<PathBuf>) {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() && !path.ends_with("objects") {
                    add(&path, found);
                }
                found.insert(path);
            }
        }
        let mut found = BTreeSet::new();
        add(&self.root, &mut found);
        found
    }
}

fn put(file: &Path) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "secret").unwrap();
}

/// Of what the policy names, the longest path counts, and of two for one the denial.
fn is_writable(policy: &SandboxPolicy, path: &Path) -> bool {
    let around = |it: &Path| path.starts_with(it).then(|| it.components().count());
    let of = |mode| {
        let roots = policy.extra_roots.iter().filter(move |it| it.mode == mode);
        roots.filter_map(|it| around(&it.real_path)).max()
    };
    let denied = policy.deny_read.iter().chain(&policy.deny_write);
    let denied = denied.filter_map(|it| around(it)).max();
    of(Rw) > of(Ro).max(denied)
}

fn is_readable(policy: &SandboxPolicy, path: &Path) -> bool {
    !policy.deny_read.iter().any(|it| path.starts_with(it))
}

/// The worktree's own part of the repository, and what a commit in it writes beside that.
fn of_commits_in(disk: &Disk, grants: &Grants, path: &Path) -> bool {
    let git = disk.at("all/main/.git");
    let worktrees = [
        ("wt", "all/deep/wt"),
        ("alone", "alone"),
        ("one", PLACES[7]),
    ];
    grants.mode_at(&git).is_some()
        && worktrees.iter().any(|(name, at)| {
            let own = git.join("worktrees").join(name);
            let shared = ["objects", "refs", "logs", "reftable"].map(|it| git.join(it));
            grants.mode_at(&disk.at(at)) == Some(Rw)
                && (path.starts_with(own) || shared.iter().any(|it| path.starts_with(it)))
        })
}

fn check(disk: &Disk, all: &[(&str, RootMode)], task: &str) -> Grants {
    let grants = disk.grants(all);
    let made = disk.confine(&grants, "all/main", task).unwrap();
    let policy = made.policy();
    let mut paths = disk.files();
    // What isn't there yet.
    paths.insert(disk.python.join("git/new"));
    paths.insert(disk.python.join("context/new"));
    for place in PLACES {
        paths.insert(disk.at(place).join("new"));
        for name in [
            ".claude",
            ".mcp.json",
            ".git",
            "refs",
            ".git/hooks/pre-commit",
        ] {
            paths.insert(disk.at(place).join(name));
        }
    }
    assert!(!is_writable(policy, &disk.python.join("new")));
    // An empty one is no repository to commit in.
    let is_root = grants.names(&disk.at("all/plain"));
    assert!(!is_root || !is_writable(policy, &disk.at("all/plain/.git/new")));
    for path in &paths {
        if is_writable(policy, path) {
            let is_granted = grants.mode_at(path) == Some(Rw);
            assert!(
                is_granted || of_commits_in(disk, &grants, path),
                "{} with {all:?}",
                path.display()
            );
        }
        let is_open = |home: &Path, open: &[&str]| {
            path == home || open.iter().any(|it| path.starts_with(home.join(it)))
        };
        for (home, open) in [
            (&disk.home.root, &["bin", "machine.json"][..]),
            (&disk.python, &["context", "git"][..]),
        ] {
            if path.starts_with(home) {
                let may_write = home == &disk.python && is_open(home, open) && path != home;
                assert!(
                    may_write || !is_writable(policy, path),
                    "{}",
                    path.display()
                );
                assert_eq!(
                    is_readable(policy, path),
                    is_open(home, open),
                    "{}",
                    path.display()
                );
            }
        }
    }
    // The roots of what is granted, and where a CLI starts.
    let granted = grants.iter().map(|(path, _)| path.to_owned());
    for directory in granted.chain([disk.at("all/main")]) {
        for name in [
            ".claude/settings.json",
            ".mcp.json",
            ".git/config",
            ".git/hooks/x",
            "opencode.json",
            "opencode.jsonc",
            "_agents/hooks.json",
            ".mars/agents/coder.md",
            "mars.local.toml",
            "meridian.local.toml",
            // Without it git doesn't take the directory for a repository.
            "refs/x",
        ] {
            let path = directory.join(name);
            assert!(
                !is_writable(policy, &path),
                "{} with {all:?}",
                path.display()
            );
        }
    }
    grants
}

/// Whatever is between a writable root and what is closed further in has to be named, or an agent on Linux renames it.
#[track_caller]
fn assert_held_in_place(policy: &SandboxPolicy) {
    let roots = policy.extra_roots.iter().map(|it| &it.real_path);
    let named: BTreeSet<_> = roots
        .chain(&policy.deny_read)
        .chain(&policy.deny_write)
        .collect();
    for path in &named {
        for above in path.ancestors().skip(1) {
            let is_movable = above.parent().is_some_and(|it| is_writable(policy, it));
            let is_named = named.contains(&above.to_owned());
            assert!(
                is_named || !is_movable,
                "{} above {}",
                above.display(),
                path.display()
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..ProptestConfig::default() })]

    /// One disk for many grants, since git takes most of the time.
    #[test]
    fn a_policy_opens_no_more_than_the_grants(
        lists in prop::collection::vec(
            (
                prop::collection::vec((prop::sample::select(&PLACES[..]), prop::sample::select(&[Ro, Rw][..])), 0..5),
                prop::collection::vec((prop::sample::select(&PLACES[..]), prop::sample::select(&[Ro, Rw][..])), 0..5),
                prop::sample::select(&PLACES[..]),
            ),
            20,
        ),
    ) {
        let disk = Disk::new();
        for (parents, childs, task) in &lists {
            let parent = check(&disk, parents, task);
            check(&disk, childs, task);
            // A child has no more than its parent, but for a worktree that the repository has, and commits in it.
            let child = parent.and(&disk.grants(childs));
            let of_parent = disk.confine(&parent, "all/main", task).unwrap();
            let of_child = disk.confine(&child, "all/main", task).unwrap();
            assert_held_in_place(of_parent.policy());
            for path in disk.files() {
                let of_worktree = of_commits_in(&disk, &child, &path) || path.starts_with(disk.at(PLACES[7]));
                if is_writable(of_child.policy(), &path) && !of_worktree {
                    assert!(is_writable(of_parent.policy(), &path), "{} with {parents:?}, {childs:?}", path.display());
                }
            }
        }
        // It made nothing in Python Meridian's home.
        let there: BTreeSet<_> = fs::read_dir(&disk.python).unwrap().map(|it| it.unwrap().file_name()).collect();
        assert_eq!(there.len(), 5, "{there:?}");
    }
}

/// What an agent could write to be given another repository's git directory.
#[test]
fn a_git_file_alone_opens_nothing() {
    let disk = Disk::new();
    let git = disk.at("all/main/.git");
    let opened = |task: &str, all: &[(&str, RootMode)]| {
        let made = disk.confine(&disk.grants(all), "all/main", task).unwrap();
        (
            is_writable(made.policy(), &git.join("objects/x")),
            made.notes().to_vec(),
        )
    };
    let given = [("alone", Rw), ("all/main", Ro)];
    assert_eq!(opened("alone", &given), (true, vec![]));
    // The repository wasn't given.
    let (is_open, notes) = opened("alone", &[("alone", Rw)]);
    assert!(!is_open && notes[0].contains("wasn't given"), "{notes:?}");
    // A copy of the file, while the repository has the worktree where it is.
    fs::copy(disk.at("alone/.git"), disk.at("other/.git")).unwrap();
    let (is_open, notes) = opened("other", &[("other", Rw), ("all/main", Ro)]);
    assert!(!is_open && notes[0].contains("another place"), "{notes:?}");
    // The same once that one is gone, and only its registration is left.
    fs::remove_dir_all(disk.at("alone")).unwrap();
    let (is_open, notes) = opened("other", &[("other", Rw), ("all/main", Ro)]);
    assert!(!is_open && notes[0].contains("another place"), "{notes:?}");
    // A submodule.
    fs::create_dir_all(git.join("modules/other")).unwrap();
    let to_module = format!("gitdir: {}", git.join("modules/other").display());
    fs::write(disk.at("other/.git"), to_module).unwrap();
    let refused = disk.refusal(&[("other", Rw), ("all/main", Ro)], "other");
    assert!(refused.contains("submodule"), "{refused}");
}

#[test]
fn a_part_of_a_checkout_says_that_nothing_is_committed_there() {
    let disk = Disk::new();
    let foo = "all/main/crates/foo";
    let notes = |all: &[(&str, RootMode)]| {
        let made = disk.confine(&disk.grants(all), "all/main", foo).unwrap();
        made.notes().to_vec()
    };
    let alone = notes(&[(foo, Rw), ("all/main", Ro)]);
    assert!(alone[0].contains("the whole checkout"), "{alone:?}");
    assert!(notes(&[("all/main", Rw)]).is_empty());
}

/// Whoever can put a link in the place of a Codex's root on Linux decides where that one writes.
#[test]
fn an_agent_that_can_replace_anothers_root_is_known() {
    let disk = Disk::new();
    let trees = disk.at("all/main/trees");
    disk.git(
        "all/main",
        &["worktree", "add", "-q", "-b", "in", "trees/in"],
    );
    let made = |all: &[(&str, RootMode)], task: &str| {
        disk.confine(&disk.grants(all), "all/main", task).unwrap()
    };
    let main = made(&[("all/main", Rw)], "all/main");
    let of = |worktree: &str| made(&[(worktree, Rw), ("all/main", Ro)], worktree);
    let (inside, beside, claudes) = (of("all/main/trees/in"), of("alone"), of(PLACES[7]));
    let leads =
        |one: &Confinement, other: &Confinement| one.can_lead_astray(other, HarnessKind::Codex);
    let is_led = cfg!(target_os = "linux");
    assert_eq!(leads(&main, &inside), is_led.then(|| trees.join("in")));
    assert_eq!(main.can_lead_astray(&inside, HarnessKind::Claude), None);
    // The other way round, in the same checkout, in a worktree elsewhere, and in one that Claude made.
    for (one, other) in [
        (&inside, &main),
        (&main, &main),
        (&main, &beside),
        (&beside, &main),
        (&main, &claudes),
        (&inside, &beside),
    ] {
        assert_eq!(leads(one, other), None);
    }
    // The directory above one can be moved just as well.
    let around = made(&[("all", Rw)], "all/main");
    assert_eq!(leads(&around, &beside), None);
    let deep = made(&[("all/deep/wt", Rw)], "all/deep/wt");
    let above = made(&[("all", Rw)], "all/plain");
    assert_eq!(leads(&above, &deep), is_led.then(|| disk.at("all/deep/wt")));
}

#[test]
fn what_cannot_be_held_is_refused() {
    let disk = Disk::new();
    for (place, why) in [
        ("all/next/home/state", "Meridian's own directory"),
        ("all/python/projects/p", "keeps"),
        ("all/main/.git/hooks", "outside of its sandbox"),
        ("all/main/.claude", "outside of its sandbox"),
    ] {
        let refused = disk.refusal(&[(place, Rw)], "all/main");
        assert!(refused.contains(why), "{place}: {refused}");
    }
    // Python Meridian's contexts are for agents.
    let kb = [
        ("all/python/git/kb", Rw),
        ("all/python/context/p/kb", Rw),
        ("all", Rw),
    ];
    let made = disk
        .confine(&disk.grants(&kb), "all/main", "all/main")
        .unwrap();
    for page in [
        "all/python/git/kb/page.md",
        "all/python/context/p/kb/page.md",
    ] {
        assert!(is_writable(made.policy(), &disk.at(page)), "{page}");
    }
    assert!(!is_writable(
        made.policy(),
        &disk.at("all/python/smtp.pass")
    ));
}

/// Neither CLI has a sandbox there that is known to hold, and an agent has to be refused for it, not started without.
#[test]
#[cfg(windows)]
fn on_windows_nothing_of_a_policy_holds() {
    use meridian_engine::adapter::{Enforcement, LaunchRequest, Sandbox, SessionMode, plan_launch};
    use meridian_engine::setup::read_user_setup;
    let disk = Disk::new();
    let grants = disk.grants(&[("all/main", Rw)]);
    let made = disk.confine(&grants, "all/main", "all/main").unwrap();
    assert!(!made.policy().deny_read.is_empty());
    let environment = [("USERPROFILE".into(), disk.root.clone().into())];
    // Versions that hold it elsewhere.
    for (kind, version) in [
        (HarnessKind::Claude, "2.1.358 (Claude Code)"),
        (HarnessKind::Codex, "codex-cli 0.180.0"),
    ] {
        let mut request = LaunchRequest::new(kind, SessionMode::Fresh, disk.at("all/main"));
        request.sandbox = Some(Sandbox {
            policy: made.policy().clone(),
            ledger: disk.at("ledger"),
            temp_dir: disk.at("temp"),
            server: None,
        });
        request.cli_version = Some(version.into());
        request.account_dir = Some(disk.at("account"));
        request.user = Some(read_user_setup(&request, &environment).unwrap());
        let report = plan_launch(&request).unwrap().enforcement.unwrap();
        for axis in Axis::ALL {
            let held = report.get(axis);
            assert_eq!(held, Enforcement::Unsupported, "{kind:?} {axis:?}");
        }
    }
}

/// What a launcher starts can change while the file stays the same, or go by the directory.
#[test]
#[cfg(unix)]
fn a_plan_asks_the_program_that_will_run_and_refuses_one_that_does_not_hold() {
    use meridian_engine::adapter::{LaunchRequest, SessionMode};
    use std::os::unix::fs::PermissionsExt;
    let disk = Disk::new();
    let grants = disk.grants(&[("all/main", Rw)]);
    let program = disk.at("claude");
    // With something that outlives it and holds its output.
    let script = format!(
        "#!/bin/sh\nsleep 300 &\necho $! > '{}'\ncat .version\n",
        disk.at("left").display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let environment = [
        ("PATH", "/usr/bin:/bin"),
        ("HOME", disk.root.to_str().unwrap()),
    ];
    let environment = environment.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let plan = |must_hold: &[Axis]| {
        let made = disk
            .confine_to(&grants, "all/main", "all/main", must_hold, &[])
            .unwrap();
        // For a directory that nothing is protected in.
        let mut request =
            LaunchRequest::new(HarnessKind::Claude, SessionMode::Fresh, disk.at("other"));
        request.cli_path = Some(program.clone());
        let planned = made.plan(&mut request, "/temp".into(), &environment);
        assert_eq!(request.cwd, disk.at("all/main"));
        planned.map(|it| it.warnings)
    };
    let says = |version: &str| fs::write(disk.at("all/main/.version"), version).unwrap();
    says("2.1.358 (Claude Code)");
    assert_eq!(plan(&Axis::ALL).unwrap(), Vec::<String>::new());
    let left = fs::read_to_string(disk.at("left")).unwrap();
    // SAFETY: a system call that takes no pointer, and sends nothing.
    let is_there = || unsafe { libc::kill(left.trim().parse().unwrap(), 0) } == 0;
    // Until whoever has it now collects it.
    let begun = std::time::Instant::now();
    while is_there() {
        assert!(begun.elapsed().as_secs() < 10);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    says("2.1.350 (Claude Code)");
    let refused = plan(&Axis::ALL).unwrap_err().to_string();
    assert!(
        refused.contains("can't be held to this agent's limits"),
        "{refused}"
    );
    // One cause for all of them is said once, with what to do.
    let warnings = plan(&[]).unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].ends_with("Update Claude."), "{warnings:?}");
}

/// Of the user's home, wherever a variable moves a part of it, and where a link in it leads.
#[test]
fn a_grant_reaches_nothing_that_the_user_runs() {
    use meridian_engine::adapter::{LaunchRequest, SessionMode};
    let disk = Disk::new();
    for directory in [
        "all/user/work",
        "all/user/.config/opencode",
        "other/moved",
        "dotfiles",
    ] {
        fs::create_dir_all(disk.at(directory)).unwrap();
    }
    put(&disk.at("dotfiles/bashrc"));
    let home = disk.at("all/user");
    let set = [
        ("HOME", &home),
        ("USERPROFILE", &home),
        ("CODEX_HOME", &disk.at("other/moved")),
    ];
    let set = set.map(|(name, it)| (name.to_owned(), it.display().to_string()));
    let refusal = |place: &str| {
        let made = disk
            .confine(&disk.grants(&[(place, Rw)]), "all/main", "all/main")
            .unwrap();
        let mut request =
            LaunchRequest::new(HarnessKind::Claude, SessionMode::Fresh, disk.at("all/main"));
        // It isn't there, so what may be written ends at that.
        request.cli_path = Some(disk.at("nothing"));
        made.plan(&mut request, "/temp".into(), &set)
            .unwrap_err()
            .to_string()
    };
    let is_refused = |place: &str| refusal(place).contains("decides what you run yourself");
    for place in [
        "all",
        "all/user",
        "all/user/.config",
        "all/user/.config/opencode",
        "other",
        "other/moved",
    ] {
        assert!(is_refused(place), "{place}: {}", refusal(place));
    }
    for place in ["all/user/work", "all/main", "dotfiles"] {
        assert!(!is_refused(place), "{place}: {}", refusal(place));
    }
    assert!(refusal("all").contains("a directory further in"));
    // One that Codex's app made is a checkout, unless only its own file says so.
    for (name, is_worktree) in [
        ("moved/worktrees/app", true),
        ("moved/worktrees/fake", false),
    ] {
        let at = disk.at("other").join(name);
        let place = format!("other/{name}");
        if is_worktree {
            disk.git(
                "all/main",
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "app",
                    &format!("../../{place}"),
                ],
            );
        } else {
            fs::create_dir(&at).unwrap();
            fs::copy(disk.at("other/moved/worktrees/app/.git"), at.join(".git")).unwrap();
        }
        assert_eq!(is_refused(&place), !is_worktree, "{}", refusal(&place));
    }
    assert!(is_refused("other/moved/worktrees"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        // What it leads to needn't be there yet.
        for target in ["dotfiles/bashrc", "all/plain/missing"] {
            let around = Path::new(target).parent().unwrap().to_str().unwrap();
            assert!(!is_refused(around), "{}", refusal(around));
            symlink(disk.at(target), home.join(".bashrc")).unwrap();
            assert!(is_refused(around), "{}", refusal(around));
            fs::remove_file(home.join(".bashrc")).unwrap();
        }
        // The home is spelled through a link, and has nothing of git's or fish's yet.
        fs::rename(&home, disk.at("other/real")).unwrap();
        symlink(disk.at("other/real"), &home).unwrap();
        fs::remove_dir(disk.at("other/real/.config/opencode")).unwrap();
        assert!(is_refused("other/real/.config"));
    }
}

/// What may be at the root of a checkout, as far as git goes by it.
#[cfg(unix)]
mod root {
    use super::*;
    use std::collections::HashMap;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    enum What {
        Missing,
        Directory,
        /// Nobody can run it, and it says nothing.
        File,
        Program,
        /// Of `HEAD`.
        Ref,
        /// Of a branch that isn't named in UTF-8.
        RefInBytes,
        Commit,
        LinkToRef,
        /// Of `commondir`.
        Here,
        Elsewhere,
        /// Of `config`.
        Owners,
        Agents,
        /// Of `.git`.
        Repository,
        Spoiled,
    }
    use What::*;

    const NAMES: [&str; 6] = [".git", "HEAD", "commondir", "objects", "refs", "config"];
    type State = [What; 6];

    const ALL: [&[What]; 6] = [
        &[Directory, Repository, Spoiled],
        &[Missing, Directory, File, Ref, RefInBytes, Commit, LinkToRef],
        &[Missing, Here, Elsewhere],
        &[Missing, File, Program, Directory],
        &[Missing, File, Program, Directory],
        &[Missing, Owners, Agents],
    ];

    fn all_states() -> Vec<State> {
        let mut all = vec![[Missing; 6]];
        for (at, values) in ALL.iter().enumerate() {
            let with = |state: State| {
                values.iter().map(move |value| {
                    let mut state = state;
                    state[at] = *value;
                    state
                })
            };
            all = all.into_iter().flat_map(with).collect();
        }
        all
    }

    struct Root {
        disk: Disk,
        opened: HashMap<State, Option<[bool; 6]>>,
        obeyed: HashMap<State, String>,
    }

    impl Root {
        const AT: &str = "all/plain";

        fn new() -> Self {
            let disk = Disk::new();
            fs::remove_dir(disk.at("all/plain/.git")).unwrap();
            // Further in, where an agent can make anything.
            disk.git("", &["init", "-q", "--bare", "all/plain/lib"]);
            disk.git("all/plain/lib", &["config", "planted.by", "Agents"]);
            disk.git("", &["init", "-q", "repository"]);
            Self {
                disk,
                opened: HashMap::new(),
                obeyed: HashMap::new(),
            }
        }

        fn make(&self, state: &State) {
            let at = self.disk.at(Self::AT);
            for (name, what) in NAMES.iter().zip(state) {
                let path = at.join(name);
                let there = fs::symlink_metadata(&path);
                match there {
                    Ok(it) if it.is_dir() => fs::remove_dir_all(&path).unwrap(),
                    Ok(_) => fs::remove_file(&path).unwrap(),
                    Err(_) => {}
                }
                let write = |text: &str| fs::write(&path, text).unwrap();
                match what {
                    Missing => {}
                    Directory => fs::create_dir(&path).unwrap(),
                    File => write(""),
                    Program => {
                        write("#!/bin/sh\n");
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                    }
                    Ref => write("ref: refs/heads/main\n"),
                    RefInBytes => fs::write(&path, b"ref: refs/heads/caf\xe9\n").unwrap(),
                    Commit => write(&format!("{}\n", "a".repeat(40))),
                    LinkToRef => symlink("refs/heads/main", &path).unwrap(),
                    Here => write(".\n"),
                    Elsewhere => write("lib\n"),
                    Owners | Agents => write(&format!("[planted]\nby = {what:?}\n")),
                    Repository | Spoiled => {
                        let made = self.disk.at("repository/.git");
                        for directory in ["objects", "refs"] {
                            fs::create_dir_all(path.join(directory)).unwrap();
                        }
                        fs::copy(made.join("config"), path.join("config")).unwrap();
                        if *what == Repository {
                            fs::copy(made.join("HEAD"), path.join("HEAD")).unwrap();
                        }
                    }
                }
            }
        }

        /// What an agent that starts now can change. `None` if none is started.
        fn opened(&mut self, state: &State) -> Option<[bool; 6]> {
            if let Some(known) = self.opened.get(state) {
                return *known;
            }
            self.make(state);
            let grants = self.disk.grants(&[(Self::AT, Rw)]);
            let made = self.disk.confine(&grants, "all/main", Self::AT);
            let opened = made.ok().map(|made| {
                let is_open =
                    |name: &str| is_writable(made.policy(), &self.disk.at(Self::AT).join(name));
                assert!(!is_open(".git/config"), "{state:?}");
                // The rest of what git obeys in a repository goes with its `config`.
                if [Ref, RefInBytes, Commit, LinkToRef].contains(&state[1]) {
                    for name in [
                        "hooks",
                        "config",
                        "config.worktree",
                        "commondir",
                        "modules",
                        "worktrees",
                    ] {
                        assert!(!is_open(name), "{name} is open: {state:?}");
                    }
                }
                NAMES.map(is_open)
            });
            self.opened.insert(*state, opened);
            opened
        }

        /// Whose settings the owner's git goes by at the root, by itself.
        fn obeyed(&mut self, state: &State) -> String {
            if let Some(known) = self.obeyed.get(state) {
                return known.clone();
            }
            self.make(state);
            let at = self.disk.at(Self::AT);
            let git = |args: &[&str]| {
                let mut git = Command::new("git");
                let git = git
                    .args(args)
                    .current_dir(&at)
                    .env("GIT_CEILING_DIRECTORIES", self.disk.at("all"));
                let output = git.output().unwrap();
                String::from_utf8(output.stdout).unwrap().trim().to_owned()
            };
            let is_repository = !git(&["rev-parse", "--git-dir"]).is_empty();
            let kind = meridian::git::Kind::of(&at);
            assert_eq!(
                kind != meridian::git::Kind::Nothing,
                is_repository,
                "{state:?}: {kind:?}"
            );
            let whose = git(&["config", "--get", "planted.by"]);
            self.obeyed.insert(*state, whose.clone());
            whose
        }

        /// All that the root can become, from this on, by any number of agents that run at once. Each starts when it likes, and
        /// what one of them can change can become anything.
        fn reachable(&mut self, begin: &State, all: &[State]) -> Vec<State> {
            // What holds the place of something missing on Linux while an agent runs.
            const STAND_INS: State = [Directory, Directory, Here, File, File, Directory];
            let Some(mut open) = self.opened(begin) else {
                return Vec::new();
            };
            loop {
                let is_reachable = |state: &&State| {
                    (0..NAMES.len()).all(|at| {
                        let (was, is) = (begin[at], state[at]);
                        let is_held = was == is || was == Missing && is == STAND_INS[at];
                        match at {
                            // Its settings are kept, and nothing else of it.
                            0 => is_held || open[0] && was == Repository && is == Spoiled,
                            _ => is_held || open[at],
                        }
                    })
                };
                let reachable: Vec<_> = all.iter().filter(is_reachable).copied().collect();
                let before = open;
                for state in &reachable {
                    if let Some(more) = self.opened(state) {
                        for (open, more) in open.iter_mut().zip(more) {
                            *open |= more;
                        }
                    }
                }
                if open == before {
                    return reachable;
                }
            }
        }
    }

    /// An agent can spoil the `.git` of a checkout. Git then asks whether the root is a repository, and runs what its settings name.
    #[test]
    fn root_is_never_a_repository_of_the_agents() {
        let mut root = Root::new();
        let all = all_states();
        let of_owner = |it: &&State| {
            !it.contains(&Agents) && !it.contains(&Elsewhere) && !it.contains(&Spoiled)
        };
        let mut asked = 0;
        for begin in all.iter().filter(of_owner) {
            for state in root.reachable(begin, &all) {
                asked += 1;
                let whose = root.obeyed(&state);
                assert_ne!(whose, "Agents", "{begin:?} became {state:?}");
            }
        }
        // It would say nothing if no agent could change anything, or git never took a root for a repository.
        assert!(
            asked > 1000 && root.obeyed.values().any(|it| it == "Owners"),
            "{asked}"
        );
        let evil = [Spoiled, Ref, Missing, Directory, Directory, Agents];
        assert_eq!(root.obeyed(&evil), "Agents");
        let evil = [Spoiled, Ref, Elsewhere, Missing, Missing, Missing];
        assert_eq!(root.obeyed(&evil), "Agents");
        let started = root.opened(&evil);
        assert_eq!(started, None);
        println!("{} roots, of which {asked} are reached", root.obeyed.len());
    }
}

/// Git reads paths as bytes. macOS and Windows have no such names.
#[test]
#[cfg(target_os = "linux")]
fn a_repository_whose_name_is_not_unicode_is_seen() {
    use meridian::config::load::resolve_project_root;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let disk = Disk::new();
    let main = disk.root.join(OsStr::from_bytes(b"caf\xe9"));
    fs::rename(disk.at("other"), &main).unwrap();
    fs::create_dir(disk.at("other")).unwrap();
    let name = Path::new(main.file_name().unwrap()).join("in");
    fs::create_dir(main.join("in")).unwrap();
    let git = |args: &[&OsStr]| {
        let mut git = Command::new("git");
        git.args(["-c", "user.name=x", "-c", "user.email=x@example.invalid"]);
        let output = git.args(args).current_dir(&main).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q"].map(OsStr::new));
    git(&["commit", "-q", "--allow-empty", "-m", "x"].map(OsStr::new));
    git(&["worktree", "add", "-q", "../linked"].map(OsStr::new));
    assert_eq!(resolve_project_root(&disk.at("linked")), Some(main.clone()));
    // At the root of something that is given, it leads elsewhere.
    fs::write(
        disk.at("other/commondir"),
        [b"../", name.as_os_str().as_bytes()].concat(),
    )
    .unwrap();
    let refused = disk.refusal(&[("other", Rw)], "all/main");
    assert!(refused.contains("commondir"), "{refused}");
}

/// Between the policy and the start another agent may have put a link in the place of a root.
#[test]
#[cfg(unix)]
fn a_root_that_was_replaced_meanwhile_is_refused() {
    use meridian_engine::adapter::{LaunchRequest, SessionMode};
    let disk = Disk::new();
    let grants = disk.grants(&[("other", Rw)]);
    let made = disk.confine(&grants, "all/main", "all/main").unwrap();
    fs::rename(disk.at("other"), disk.at("away")).unwrap();
    std::os::unix::fs::symlink(disk.at("alone"), disk.at("other")).unwrap();
    let mut request =
        LaunchRequest::new(HarnessKind::Codex, SessionMode::Fresh, disk.at("all/main"));
    let refused = made
        .plan(&mut request, "/temp".into(), &[])
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("isn't what the agent was given"),
        "{refused}"
    );
}

/// What an agent leaves there would be obeyed by the next one that is started in it.
#[test]
fn another_project_further_in_is_protected_too() {
    let disk = Disk::new();
    let grants = disk.grants(&[("all", Rw)]);
    let projects = ["all/main", "all/gone", "other"].map(|it| disk.at(it));
    let policy = |projects: &[PathBuf]| {
        let made = disk.confine_to(&grants, "all/plain", "all/plain", &[], projects);
        made.unwrap().policy().clone()
    };
    let (without, with) = (policy(&[]), policy(&projects));
    for kept in [".mars/agents/x.md", ".claude/settings.json", ".git/hooks/x"] {
        let kept = disk.at("all/main").join(kept);
        assert!(is_writable(&without, &kept) && !is_writable(&with, &kept));
    }
    for open in ["mars.toml", "crates/foo/x", ".git/objects/x"] {
        assert!(
            is_writable(&with, &disk.at("all/main").join(open)),
            "{open}"
        );
    }
    assert_held_in_place(&with);
}

#[test]
#[cfg(unix)]
fn a_link_where_something_is_kept_is_refused() {
    use std::os::unix::fs::symlink;
    let disk = Disk::new();
    // It leads elsewhere than when it was granted.
    fs::rename(disk.at("other"), disk.at("moved")).unwrap();
    symlink(disk.at("all/plain"), disk.at("other")).unwrap();
    let refused = disk.refusal(&[("other", Rw)], "all/main");
    assert!(
        refused.contains("isn't what the agent was given"),
        "{refused}"
    );
    symlink("../plain", disk.at("all/main/.codex")).unwrap();
    let refused = disk.refusal(&[("all/main", Rw)], "all/main");
    assert!(refused.contains(".codex is a link"), "{refused}");
    // Nothing is to be kept there for one that only reads.
    disk.confine(&disk.grants(&[("all/main", Ro)]), "all/main", "all/main")
        .unwrap();
}
