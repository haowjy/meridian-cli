//! What holds the place of missing protected files while a CLI runs: who may take it away, and when, however the
//! programs end. The CLI is a fake one, so what a real one leaves is made by hand.

#![cfg(target_os = "linux")]

#[path = "support/limit.rs"]
mod limit;

use limit::in_time;
use meridian_engine::adapter::{MountPoints, StandIn};
use meridian_engine::{
    AttemptFile, AttemptSpec, CliStdio, EngineError, LaunchMode, RunningCli, cleanup_attempt,
    read_attempt, start_cli,
};
use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const FAKE_CLI: &str = env!("CARGO_BIN_EXE_fake_cli");
const LONG: Duration = Duration::from_secs(10);

const NO_SERVERS: &str = "{\"mcpServers\":{}}\n";

/// `repo`, and `wt`, a worktree of it.
struct Scene(tempfile::TempDir);

type Running = (RunningCli, CliStdio);

impl Scene {
    fn new() -> Self {
        let scene = Self(tempfile::tempdir().unwrap());
        fs::create_dir(scene.at("repo")).unwrap();
        for directory in ["ledger", "outside"] {
            fs::create_dir(scene.at(directory)).unwrap();
        }
        scene.git("repo", &["init", "-q"]);
        fs::write(scene.at("repo/code"), "x").unwrap();
        scene.git("repo", &["add", "-A"]);
        scene.git("repo", &["commit", "-qm", "begin"]);
        scene.git("repo", &["worktree", "add", "-q", "../wt"]);
        scene
    }

    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }

    fn git(&self, directory: &str, args: &[&str]) -> String {
        let mut git = Command::new("git");
        git.args(["-c", "user.name=a", "-c", "user.email=a@example.invalid"]);
        let output = git.arg("-C").arg(self.at(directory)).args(args).output();
        let output = output.unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// As a launch in `directory` has them.
    fn mount_points(&self, directory: &str) -> MountPoints {
        let root = self.at(directory);
        let stand_in = |name: &str, text: Option<&str>| StandIn {
            path: root.join(name),
            text: text.map(Into::into),
        };
        let mut all = MountPoints {
            ledger: self.at("ledger"),
            stand_ins: vec![
                stand_in(".claude", None),
                stand_in(".codex", None),
                stand_in(".mcp.json", Some(NO_SERVERS)),
                // Git would show this one, but not the one in its own directory.
                stand_in("commondir", Some(".\n")),
            ],
            litter: [".aws", ".bashrc", ".claude/agents"]
                .map(|it| root.join(it))
                .into(),
        };
        if root.join(".git").is_dir() {
            all.stand_ins.push(stand_in(".git/commondir", Some(".\n")));
        }
        all
    }

    fn start(&self, attempt: &str, directory: &str) -> Running {
        let points = self.mount_points(directory);
        self.start_with(attempt, directory, points).unwrap()
    }

    fn start_with(
        &self,
        attempt: &str,
        directory: &str,
        mount_points: MountPoints,
    ) -> Result<Running, EngineError> {
        start_cli(AttemptSpec {
            attempt_id: self.id(attempt),
            record_path: self.at(attempt),
            program: FAKE_CLI.into(),
            args: vec!["normal".into()],
            cwd: Some(self.at(directory)),
            env: Vec::new(),
            mode: LaunchMode::Contained,
            mount_points: Some(mount_points),
            own_files: None,
            stdin_piped: true,
            stdout_piped: false,
            stderr_piped: false,
        })
    }

    fn id(&self, attempt: &str) -> String {
        format!("{attempt}{}", self.0.path().display())
    }

    /// A program that starts a CLI in `repo`.
    fn program(&self, mode: &str, attempt: &str) -> Command {
        let mut program = Command::new(FAKE_CLI);
        let points = serde_json::to_string(&self.mount_points("repo")).unwrap();
        program.env("FAKE_CLI_MOUNT_POINTS", points).arg(mode);
        if mode == "run-shim" {
            program.arg(self.at("lock"));
        }
        program.arg(self.at(attempt)).arg(self.id(attempt));
        program
    }

    fn clean_up(&self, attempt: &str) {
        cleanup_attempt(&self.id(attempt), &self.at(attempt), LONG).unwrap();
    }

    /// Everything but git's own files: the mode and the text.
    fn listing(&self) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
        fn add(at: &Path, all: &mut BTreeMap<PathBuf, (u32, Vec<u8>)>) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let found = fs::symlink_metadata(&path).unwrap();
                let is_deep = found.is_dir() && !path.ends_with("objects");
                let text = match found.is_dir() {
                    true => Vec::new(),
                    false => fs::read(&path).unwrap_or_default(),
                };
                let mode = found.permissions().mode();
                all.insert(path.clone(), (mode, text));
                if is_deep {
                    add(&path, all);
                }
            }
        }
        let mut all = BTreeMap::new();
        for directory in ["repo", "wt", "outside"] {
            add(&self.at(directory), &mut all);
        }
        // `git status` writes it.
        all.retain(|path, _| !path.ends_with("index"));
        all
    }

    /// And the ledger is empty.
    #[track_caller]
    fn is_as(&self, before: &BTreeMap<PathBuf, (u32, Vec<u8>)>) {
        assert_eq!(self.listing(), *before);
        let ledger = fs::read_to_string(self.at("ledger/stand-ins.json"));
        assert!(
            ledger.is_err() || ledger.as_deref().unwrap() == "{}",
            "{ledger:?}"
        );
    }

    #[track_caller]
    fn is_held(&self, directory: &str) {
        let root = self.at(directory);
        assert!(root.join(".claude").is_dir() && root.join(".codex").is_dir());
        assert_eq!(
            fs::read_to_string(root.join(".mcp.json")).unwrap(),
            NO_SERVERS
        );
        assert_eq!(self.git(directory, &["status", "--porcelain"]), "");
    }
}

fn end((mut cli, stdio): Running) {
    cli.end(stdio.stdin, LONG).unwrap();
}

/// Git shows nothing of its own directory, so nothing has to be hidden there, whether a checkout is around it or not.
#[test]
fn in_a_bare_repository_nothing_is_hidden() {
    let scene = Scene::new();
    scene.git("", &["init", "-q", "--bare", "bare"]);
    let exclude = scene.at("bare/info/exclude");
    let before = fs::read_to_string(&exclude).unwrap();
    let running = scene.start("a", "bare");
    for name in ["commondir", ".mcp.json"] {
        assert!(scene.at("bare").join(name).exists(), "{name}");
    }
    assert_eq!(fs::read_to_string(&exclude).unwrap(), before);
    scene.git("bare", &["for-each-ref"]);
    end(running);
    assert!(!scene.at("bare/commondir").exists());
}

#[test]
fn a_persons_own_empty_files_stay() {
    for mode in [0o444, 0o600, 0o644, 0o700, 0o755] {
        let scene = Scene::new();
        for name in [".claude", ".aws"] {
            fs::create_dir(scene.at("repo").join(name)).unwrap();
        }
        for name in [".codex", ".mcp.json", ".bashrc", ".git/commondir"] {
            // An empty `commondir` breaks git.
            let text = if name.ends_with("commondir") {
                ".\n"
            } else {
                ""
            };
            fs::write(scene.at("repo").join(name), text).unwrap();
        }
        for name in [".claude", ".aws", ".codex", ".mcp.json", ".bashrc"] {
            let path = scene.at("repo").join(name);
            // A directory has to be open to be read here.
            let mode = if path.is_dir() { mode | 0o500 } else { mode };
            fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        }
        let before = scene.listing();
        println!("{mode:o}");
        end(scene.start("a", "repo"));
        scene.is_as(&before);
    }
}

/// Also what a CLI left that was killed, once nobody needs it.
#[test]
fn stand_ins_last_until_the_last_cli_ends() {
    for is_first_first in [true, false] {
        let scene = Scene::new();
        let before = scene.listing();
        // To the first the file is only what it may leave itself.
        let mut points = scene.mount_points("repo");
        points.stand_ins.retain(|it| it.text.is_none());
        points.litter.push(scene.at("repo/.mcp.json"));
        let first = scene.start_with("a", "repo", points).unwrap();
        let second = scene.start("b", "repo");
        scene.is_held("repo");
        let left = [scene.at("repo/.bashrc"), scene.at("repo/.claude/agents")];
        for path in &left {
            fs::write(path, "").unwrap();
            fs::set_permissions(path, Permissions::from_mode(0o444)).unwrap();
        }
        fs::create_dir(scene.at("repo/.aws")).unwrap();
        fs::set_permissions(scene.at("repo/.aws"), Permissions::from_mode(0o700)).unwrap();
        let (one, other) = match is_first_first {
            true => (first, second),
            false => (second, first),
        };
        end(one);
        assert!(scene.at("repo/.claude").is_dir() && scene.at("repo/.mcp.json").is_file());
        assert!(left.iter().all(|it| it.exists()), "the other may need it");
        end(other);
        scene.is_as(&before);
    }
}

#[test]
fn worktrees_share_the_lines_that_hide_from_git() {
    let scene = Scene::new();
    let before = scene.listing();
    let in_repo = scene.start("a", "repo");
    let in_worktree = scene.start("b", "wt");
    scene.is_held("repo");
    scene.is_held("wt");
    end(in_repo);
    scene.is_held("wt");
    end(in_worktree);
    scene.is_as(&before);
}

#[test]
fn a_killed_shim_leaves_its_cli_what_it_needs() {
    let scene = Scene::new();
    let before = scene.listing();
    let mut shim = scene.program("run-shim", "a");
    shim.args(["contained", "ignore-stdin"])
        .arg(scene.at("exit"));
    let mut shim = shim.stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(shim.stdout.take().unwrap()).lines();
    assert!(
        in_time("READY", || lines.nth(1))
            .unwrap()
            .unwrap()
            .starts_with("READY")
    );
    shim.kill().unwrap();
    shim.wait().unwrap();

    end(scene.start("b", "repo"));
    scene.is_held("repo");
    // It ends the CLI.
    scene.clean_up("a");
    scene.is_as(&before);
}

/// Of the launch and of the end. The one that comes next is the attempt's own cleanup, or another launch in the
/// directory.
#[test]
fn a_kill_at_any_step_is_put_right() {
    for is_another_launch in [false, true] {
        let mut step = 0;
        loop {
            let scene = Scene::new();
            fs::write(scene.at("repo/.git/info/exclude"), "mine").unwrap();
            let before = scene.listing();
            let mut program = scene.program("run-to-the-end", "a");
            program.env("MERIDIAN_ENGINE_KILL_AT_STEP", step.to_string());
            let program = program.arg("normal").stdout(Stdio::null());
            let status = program.status().unwrap();
            if is_another_launch {
                // Until the held CLI has seen that its program is gone.
                if let Ok(AttemptFile::Started(record)) = read_attempt(&scene.at("a")) {
                    meridian_engine::wait_for_exit(&record).unwrap();
                }
                end(scene.start("b", "repo"));
            } else {
                scene.clean_up("a");
            }
            println!("killed at step {step}");
            scene.is_as(&before);
            if status.success() {
                break;
            }
            assert_eq!(status.signal(), Some(libc::SIGKILL));
            step += 1;
        }
        assert!(step > 15, "{step}");
    }
}

#[test]
fn what_somebody_put_into_a_stand_in_stays() {
    let scene = Scene::new();
    let running = scene.start("a", "repo");
    let servers = "{\"mcpServers\":{\"mine\":{}}}";
    fs::write(scene.at("repo/.mcp.json"), servers).unwrap();
    fs::write(scene.at("repo/.claude/settings.json"), "{}").unwrap();
    end(running);
    assert_eq!(
        fs::read_to_string(scene.at("repo/.mcp.json")).unwrap(),
        servers
    );
    assert!(scene.at("repo/.claude/settings.json").exists());
    assert!(!scene.at("repo/.codex").exists());
    let status = scene.git("repo", &["status", "--porcelain"]);
    assert_eq!(status, "?? .claude/\n?? .mcp.json\n");
    scene.is_as(&scene.listing());
}

#[test]
fn exclusions_are_what_they_were() {
    let texts = [
        Some(""),
        Some("a\n"),
        Some("a\nb"),
        Some("\n\n# x\r\n"),
        None,
    ];
    for text in texts {
        let scene = Scene::new();
        let path = scene.at("repo/.git/info/exclude");
        fs::remove_file(&path).unwrap();
        if let Some(text) = text {
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o640)).unwrap();
        }
        let before = scene.listing();
        let running = scene.start("a", "repo");
        scene.is_held("repo");
        end(running);
        scene.is_as(&before);
    }
    // A line that its owner adds meanwhile.
    let scene = Scene::new();
    let path = scene.at("repo/.git/info/exclude");
    fs::remove_file(&path).unwrap();
    let running = scene.start("a", "repo");
    let with_more = fs::read_to_string(&path).unwrap() + "more";
    fs::write(&path, with_more).unwrap();
    end(running);
    assert_eq!(fs::read_to_string(&path).unwrap(), "more");
}

/// One that is deleted, but not in git yet.
#[test]
fn a_tracked_file_gets_no_stand_in() {
    let scene = Scene::new();
    fs::write(scene.at("repo/.mcp.json"), "{}").unwrap();
    scene.git("repo", &["add", "-A"]);
    fs::remove_file(scene.at("repo/.mcp.json")).unwrap();
    let before = scene.listing();
    let running = scene.start("a", "repo");
    assert!(!scene.at("repo/.mcp.json").exists());
    let exclude = fs::read_to_string(scene.at("repo/.git/info/exclude")).unwrap();
    assert!(!exclude.contains(".mcp.json"), "{exclude}");
    end(running);
    scene.is_as(&before);
}

/// Meridian may write where an agent may not, and an agent can make a link at any time.
#[test]
fn nothing_is_touched_through_a_link() {
    let replace = |scene: &Scene, path: &str| {
        let path = scene.at("repo").join(path);
        let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir_all(&path));
        symlink(scene.at("outside"), path).unwrap();
    };
    for (path, is_before) in [
        (".git/info", true),
        (".git/info", false),
        (".git/info/exclude", true),
        (".git/info/exclude", false),
        (".claude", true),
        (".claude", false),
        ("sub", true),
        ("sub", false),
    ] {
        println!("{path}, before the launch: {is_before}");
        let scene = Scene::new();
        fs::create_dir(scene.at("repo/sub")).unwrap();
        fs::create_dir(scene.at("outside/deep")).unwrap();
        // As a stand-in, as what a CLI leaves, and as Meridian's own new file.
        for name in ["agents", "laid", "exclude.meridian"] {
            fs::write(scene.at("outside").join(name), "").unwrap();
            let mode = Permissions::from_mode(0o600);
            fs::set_permissions(scene.at("outside").join(name), mode).unwrap();
        }
        let mut points = scene.mount_points("repo");
        for path in ["repo/sub/laid", "repo/sub/deep/new"] {
            points.stand_ins.push(StandIn {
                path: scene.at(path),
                text: Some(String::new()),
            });
        }
        let outside = scene.at("outside");
        let of_outside = |scene: &Scene| {
            let mut all = scene.listing();
            all.retain(|path, _| path.starts_with(&outside));
            all
        };
        let before = of_outside(&scene);
        if is_before {
            replace(&scene, path);
        }
        let running = scene.start_with("a", "repo", points).unwrap();
        assert_eq!(of_outside(&scene), before);
        if is_before && path != ".claude" {
            let warning = running.0.warning().unwrap();
            assert!(warning.contains(path), "{warning}");
        }
        let is_hidden = !(is_before && path.starts_with(".git/info"));
        assert_eq!(scene.at("repo/.mcp.json").exists(), is_hidden);
        assert!(scene.at("repo/.codex").is_dir());
        if !is_before {
            replace(&scene, path);
        }
        end(running);
        assert_eq!(of_outside(&scene), before);
        assert!(!scene.at("repo/.codex").exists() && !scene.at("repo/.mcp.json").exists());
        let ledger = fs::read_to_string(scene.at("ledger/stand-ins.json")).unwrap();
        assert_eq!(ledger, "{}");
        let exclude = fs::read_to_string(scene.at("repo/.git/info/exclude")).unwrap_or_default();
        assert!(!exclude.contains("Meridian"), "{exclude}");
    }
}

/// It may lock any directory that it can read.
#[test]
fn an_agents_lock_changes_nothing() {
    let scene = Scene::new();
    let before = scene.listing();
    let first = scene.start("a", "repo");
    let locks = ["repo", "repo/.git", "repo/.git/info"].map(|it| {
        let directory = fs::File::open(scene.at(it)).unwrap();
        directory.lock_shared().unwrap();
        directory
    });
    let second = scene.start("b", "repo");
    let warning = second.0.warning().map(str::to_owned);
    drop(locks);
    end(first);
    scene.is_held("repo");
    assert_eq!(warning, None);
    end(second);
    scene.is_as(&before);
}

#[test]
fn without_a_ledger_no_cli_runs() {
    let scene = Scene::new();
    let before = scene.listing();
    let broken = [
        |ledger: &Path| fs::remove_dir(ledger).unwrap(),
        |ledger: &Path| fs::write(ledger.join("stand-ins.json"), "{").unwrap(),
        |ledger: &Path| fs::create_dir(ledger.join("stand-ins.new")).unwrap(),
    ];
    for (attempt, break_it) in ["a", "b", "c"].into_iter().zip(broken) {
        let ledger = scene.at("ledger");
        break_it(&ledger);
        let points = scene.mount_points("repo");
        let refused = scene.start_with(attempt, "repo", points).map(|_| ());
        println!("{}", refused.unwrap_err());
        assert_eq!(scene.listing(), before);
        let _ = fs::remove_dir_all(&ledger);
        fs::create_dir(&ledger).unwrap();
    }
}

/// One field is all that it knew.
#[test]
fn a_ledger_of_an_older_build_can_be_read() {
    let scene = Scene::new();
    let before = scene.listing();
    let old = format!(r#"{{"{}":{{"text":""}}}}"#, scene.at("repo/.pi").display());
    fs::write(scene.at("ledger/stand-ins.json"), old).unwrap();
    let points = scene.mount_points("repo");
    end(scene.start_with("a", "repo", points).unwrap());
    scene.is_as(&before);
}
