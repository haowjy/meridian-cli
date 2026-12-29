//! The policy that is made of grants, on a real disk, against what it promises.

use meridian::grants::{Grant, Grants};
use meridian::limits::Sandbox;
use meridian::sandbox::{Bounds, Confinement};
use meridian::transport::Home;
use meridian_engine::adapter::RootMode::{self, Ro, Rw};
use meridian_engine::adapter::{NetworkPolicy, SandboxPolicy};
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
            "run/bin/meridian",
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
        let (root, task) = (self.at(root), self.at(task));
        let made = Confinement::new(&Bounds {
            grants,
            sandbox: Sandbox::WorkspaceWrite,
            project_root: Some(&root),
            task_dir: &task,
            cwd: &root,
            network: NetworkPolicy::Off,
            home: &self.home,
            other_homes: &[self.python.clone(), self.at("nowhere")],
            password_file: None,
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
            let shared = ["objects", "refs", "logs"].map(|it| git.join(it));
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
    for place in PLACES {
        paths.insert(disk.at(place).join("new"));
        for name in [
            ".claude",
            ".mcp.json",
            ".git",
            "HEAD",
            ".git/hooks/pre-commit",
        ] {
            paths.insert(disk.at(place).join(name));
        }
    }
    assert!(!is_writable(policy, &disk.python.join("new")));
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
            (&disk.home.root, &["run", "machine.json"][..]),
            (&disk.python, &["git"][..]),
        ] {
            if path.starts_with(home) {
                let may_write = path.starts_with(disk.python.join("git"));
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
        assert_eq!(there.len(), 4, "{there:?}");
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
            made.notes,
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
    let kb = disk.grants(&[("all/python/git/kb", Rw), ("all", Rw)]);
    let made = disk.confine(&kb, "all/main", "all/main").unwrap();
    assert!(is_writable(
        made.policy(),
        &disk.at("all/python/git/kb/page.md")
    ));
    assert!(!is_writable(
        made.policy(),
        &disk.at("all/python/smtp.pass")
    ));
}

/// Neither CLI has a sandbox there that is known to hold, and an agent has to be refused for it, not started without.
#[test]
#[cfg(windows)]
fn on_windows_nothing_of_a_policy_holds() {
    use meridian_engine::adapter::{
        Axis, Enforcement, HarnessKind, LaunchRequest, SessionMode, plan_launch,
    };
    use meridian_engine::setup::read_user_setup;
    let disk = Disk::new();
    let grants = disk.grants(&[("all/main", Rw)]);
    let made = disk.confine(&grants, "all/main", "all/main").unwrap();
    assert!(!made.policy().deny_read.is_empty());
    // Versions that hold it elsewhere.
    for (kind, version) in [
        (HarnessKind::Claude, "2.1.358 (Claude Code)"),
        (HarnessKind::Codex, "codex-cli 0.180.0"),
    ] {
        let mut request = LaunchRequest::new(kind, SessionMode::Fresh, disk.at("all/main"));
        request.sandbox = Some(made.policy().clone());
        request.ledger = disk.at("ledger");
        request.cli_version = Some(version.into());
        request.account_dir = Some(disk.at("account"));
        request.user = Some(read_user_setup(&request, &[]).unwrap());
        let report = plan_launch(&request).unwrap().enforcement.unwrap();
        for axis in Axis::ALL {
            let held = report.get(axis).enforcement;
            assert_eq!(held, Enforcement::Unsupported, "{kind:?} {axis:?}");
        }
    }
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
