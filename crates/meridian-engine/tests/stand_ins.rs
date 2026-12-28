//! What holds the place of missing protected files while a CLI runs: who may take it away, and when, however the
//! programs end. The CLI is a fake one, so what a real one leaves is made by hand.

#![cfg(target_os = "linux")]

use meridian_engine::adapter::{MountPoints, StandIn};
use meridian_engine::{
    AttemptFile, AttemptSpec, CliStdio, LaunchMode, RunningCli, cleanup_attempt, read_attempt,
    start_cli,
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
        let stand_in = |name: &str, text: Option<&str>, is_excluded| StandIn {
            path: root.join(name),
            text: text.map(Into::into),
            is_excluded,
        };
        let mut all = MountPoints {
            stand_ins: vec![
                stand_in(".claude", None, false),
                stand_in(".codex", None, false),
                stand_in(".mcp.json", Some(NO_SERVERS), true),
            ],
            litter: [".aws", ".bashrc", ".claude/agents"]
                .map(|it| root.join(it))
                .into(),
            exclusions: Vec::new(),
        };
        if root.join(".git").is_dir() {
            all.stand_ins
                .push(stand_in(".git/commondir", Some(".\n"), false));
        }
        all
    }

    fn start(&self, attempt: &str, directory: &str) -> Running {
        let (cli, stdio) = start_cli(AttemptSpec {
            attempt_id: self.id(attempt),
            record_path: self.at(attempt),
            program: FAKE_CLI.into(),
            args: vec!["normal".into()],
            cwd: Some(self.at(directory)),
            env: Vec::new(),
            mode: LaunchMode::Contained,
            mount_points: self.mount_points(directory),
            stdin_piped: true,
            stdout_piped: false,
            stderr_piped: false,
        })
        .unwrap();
        (cli, stdio)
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

    /// Everything but git's own files: the mode, the attributes and the text.
    fn listing(&self) -> BTreeMap<PathBuf, (u32, Vec<String>, Vec<u8>)> {
        fn add(at: &Path, all: &mut BTreeMap<PathBuf, (u32, Vec<String>, Vec<u8>)>) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let found = fs::symlink_metadata(&path).unwrap();
                let is_deep = found.is_dir() && !path.ends_with("objects");
                let text = match found.is_dir() {
                    true => Vec::new(),
                    false => fs::read(&path).unwrap_or_default(),
                };
                let mode = found.permissions().mode();
                all.insert(path.clone(), (mode, attributes(&path), text));
                if is_deep {
                    add(&path, all);
                }
            }
        }
        let mut all = BTreeMap::new();
        for directory in ["repo", "wt"] {
            let path = self.at(directory);
            all.insert(path.clone(), (0, attributes(&path), Vec::new()));
            add(&path, &mut all);
        }
        // `git status` writes it.
        all.retain(|path, _| !path.ends_with("index"));
        all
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

fn attributes(path: &Path) -> Vec<String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut names = vec![0u8; 4096];
    // SAFETY: the kernel writes at most the buffer's length.
    let length = unsafe { libc::llistxattr(path.as_ptr(), names.as_mut_ptr().cast(), 4096) };
    names.truncate(length.max(0) as usize);
    let names = names.split(|it| *it == 0).map(String::from_utf8_lossy);
    let ours = names.filter(|it| it.starts_with("user."));
    ours.map(|it| it.into_owned()).collect()
}

fn end((mut cli, stdio): Running) {
    cli.end(stdio.stdin, LONG).unwrap();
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
        end(scene.start("a", "repo"));
        assert_eq!(scene.listing(), before, "{mode:o}");
    }
}

/// Also what a CLI left that was killed, once nobody needs it.
#[test]
fn stand_ins_last_until_the_last_cli_ends() {
    for is_first_first in [true, false] {
        let scene = Scene::new();
        let before = scene.listing();
        let first = scene.start("a", "repo");
        let second = scene.start("b", "repo");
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
        assert_eq!(scene.listing(), before);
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
    assert_eq!(scene.listing(), before);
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
    assert!(lines.nth(1).unwrap().unwrap().starts_with("READY"));
    shim.kill().unwrap();
    shim.wait().unwrap();

    end(scene.start("b", "repo"));
    scene.is_held("repo");
    // It ends the CLI.
    scene.clean_up("a");
    assert_eq!(scene.listing(), before);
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
            assert_eq!(scene.listing(), before, "killed at step {step}");
            if status.success() {
                break;
            }
            assert_eq!(status.signal(), Some(libc::SIGKILL));
            step += 1;
        }
        println!("{step} steps");
        assert!(step > 20, "{step}");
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
    let all = scene.listing();
    let marked: Vec<_> = all.iter().filter(|(_, it)| !it.1.is_empty()).collect();
    assert!(marked.is_empty(), "{marked:?}");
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
        assert_eq!(scene.listing(), before);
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
    assert_eq!(scene.listing(), before);
}

/// Meridian may write where an agent may not, and an agent may have made the link.
#[test]
fn nothing_is_written_through_a_link() {
    let scene = Scene::new();
    let path = scene.at("repo/.git/info/exclude");
    fs::remove_file(&path).unwrap();
    let outside = scene.at("outside");
    fs::write(&outside, "mine").unwrap();
    symlink(&outside, &path).unwrap();
    symlink(&outside, scene.at("repo/.meridian-stand-in")).unwrap();
    let running = scene.start("a", "repo");
    let warning = running.0.warning().unwrap();
    assert!(warning.contains("info/exclude"), "{warning}");
    assert!(scene.at("repo/.claude").is_dir());
    assert!(!scene.at("repo/.mcp.json").exists(), "git would see it");
    end(running);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "mine");
    assert!(path.is_symlink() && !scene.at("repo/.claude").exists());
}
