//! How the real CLIs use the settings for a task directory outside the starting checkout.
//! Run after a CLI update with a scripted model: cargo test -p meridian-engine --test live_task_dir -- --ignored

#![cfg(unix)]

#[allow(dead_code)]
#[path = "support/driven_cli.rs"]
mod driven_cli;
#[allow(dead_code)]
#[path = "support/scripted_model.rs"]
mod scripted_model;

use driven_cli::DrivenCli;
use meridian_engine::adapter::{HarnessKind, LaunchRequest, SessionMode};
use meridian_engine::setup::task_dir_settings;
use scripted_model::{Call, ScriptedModel};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

struct Scene {
    kind: HarnessKind,
    _scratch: TempDir,
    root: PathBuf,
}

impl Scene {
    fn new(kind: HarnessKind) -> Self {
        // Antigravity treats /tmp separately from the rest of the home directory.
        let cache = std::env::home_dir().unwrap().join(".cache");
        fs::create_dir_all(&cache).unwrap();
        let scratch = tempfile::tempdir_in(cache).unwrap();
        let root = scratch.path().canonicalize().unwrap().join("a (b), c");
        let scene = Self {
            kind,
            _scratch: scratch,
            root,
        };
        scene.put("main/crates/foo/lib.rs", "the-code\n");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "-A"],
            &["commit", "-qm", "begin"],
            &["worktree", "add", "-q", "-b", "task", "../wt"],
        ] {
            let status = Command::new("git")
                .args(args)
                .current_dir(scene.at("main"))
                .env("HOME", &scene.root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "live")
                .env("GIT_COMMITTER_NAME", "live")
                .env("EMAIL", "live@example.invalid")
                .status()
                .unwrap();
            assert!(status.success());
        }
        scene
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    fn put(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.at(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn request(&self, model: &ScriptedModel, mut settings: Value) -> LaunchRequest {
        let mut request = LaunchRequest::new(self.kind, SessionMode::Fresh, self.at("main"));
        let url = model.url.as_str();
        let env = match self.kind {
            HarnessKind::Claude => {
                self.put("account/settings.json", settings.to_string());
                request.account_dir = Some(self.at("account"));
                request.model = Some("haiku".into());
                [
                    ("ANTHROPIC_BASE_URL", url),
                    ("ANTHROPIC_API_KEY", "none"),
                    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
                ]
            }
            HarnessKind::Agy => {
                settings["modelProvider"] = json!("gemini");
                self.put(
                    ".gemini/antigravity-cli/settings.json",
                    settings.to_string(),
                );
                request.own_dir = Some(self.at("own"));
                request.model = Some("gemini-4-neon".into());
                [
                    ("GEMINI_API_KEY", "none"),
                    ("GOOGLE_GEMINI_BASE_URL", url),
                    ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
                ]
            }
            _ => unreachable!(),
        };
        request.extra_env = env
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        request
            .extra_env
            .push(("HOME".into(), self.root.clone().into()));
        request
    }

    fn start(&self, mut request: LaunchRequest) -> DrivenCli {
        request.task_dir_settings = task_dir_settings(&request, &[]).ok().flatten();
        let mut cli = DrivenCli::start(&request, &self.at("attempt"));
        cli.grants = Some(false);
        cli
    }

    fn command(&self, command: &str) -> Call {
        match self.kind {
            HarnessKind::Claude => ("Bash", json!({ "command": command, "description": "try" })),
            HarnessKind::Agy => (
                "run_command",
                json!({
                    "CommandLine": command, "WaitMsBeforeAsync": 10_000, "toolSummary": "try",
                }),
            ),
            _ => unreachable!(),
        }
    }

    fn write(&self, path: &str) -> Call {
        let path = self.at(path);
        match self.kind {
            HarnessKind::Claude => ("Write", json!({ "file_path": path, "content": "x\n" })),
            HarnessKind::Agy => (
                "write_file",
                json!({ "Path": path, "Content": "x\n", "Overwrite": true }),
            ),
            _ => unreachable!(),
        }
    }
}

/// Run this test again in a process of its own, where `/etc` has these files too, for that process alone. In that one, true.
#[cfg(target_os = "linux")]
fn is_managed(test: &str, case: &str, files: &[(&str, &str)]) -> bool {
    const CASE: &str = "MERIDIAN_LIVE_CASE";
    if let Ok(running) = std::env::var(CASE) {
        return running == case;
    }
    let etc = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = etc.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    // The CLIs see themselves as the user again, and not as root.
    let enter = "mount -t overlay overlay -o \"lowerdir=$1:/etc\" /etc && shift && exec unshare --user \
        --map-user=\"$1\" --map-group=\"$2\" \"$3\" --ignored --exact \"$4\" --nocapture";
    let id = |of: &str| {
        let output = Command::new("id").arg(of).output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let mut again = Command::new("unshare");
    again.args([
        "--user",
        "--map-root-user",
        "--mount",
        "sh",
        "-c",
        enter,
        "sh",
    ]);
    again.arg(etc.path()).args([id("-u"), id("-g")]);
    again.arg(std::env::current_exe().unwrap()).arg(test);
    let status = again.env(CASE, case).status().unwrap();
    assert!(status.success(), "{case}");
    false
}

/// An agent of a linked worktree, whose CLI starts in the main checkout, edits there as it would where it starts.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_claude_edits_in_the_task_directory_as_unasked_as_at_the_start() {
    // Whether Claude is told of the directory, and whether the edit is there without anybody being asked.
    for (mode, is_told, is_done) in [
        ("acceptEdits", false, false),
        ("acceptEdits", true, true),
        ("default", true, false),
    ] {
        let scene = Scene::new(HarnessKind::Claude);
        let model = ScriptedModel::new(vec![scene.write("wt/new")]);
        let settings = json!({ "permissions": { "defaultMode": mode } });
        let mut request = scene.request(&model, settings);
        request.task_dir = is_told.then(|| scene.at("wt"));
        let mut cli = scene.start(request);
        let _ = cli.ask("go");
        cli.end();
        let case = format!("{mode} {is_told}: {:?}", model.results());
        assert_eq!(scene.at("wt/new").exists(), is_done, "{case}");
    }
}

/// The rules of a project or an administrator by their place, as Claude has them in three ways.
fn placed_rules() -> [(&'static str, Value); 3] {
    let anchored = json!({ "permissions": {
        "deny": ["Read(/.env)", "Edit(/.env)", "Edit(/secrets/**)"], "ask": ["Edit(/gen/**)"],
    } });
    let relative = json!({ "permissions": {
        "deny": ["Read(./.env)", "Edit(.env)", "Edit(./secrets/**)"], "ask": ["Edit(gen/**)"],
    } });
    let boxed = json!({ "sandbox": {
        "enabled": true, "autoAllowBashIfSandboxed": true,
        "filesystem": { "denyRead": ["./.env"], "denyWrite": ["./secrets", "./gen"] },
    } });
    [
        ("anchored", anchored),
        ("relative", relative),
        ("boxed", boxed),
    ]
}

/// Where in its checkout Claude starts, its agent works, and the files are that it tries.
const AT_THE_ROOT: [&str; 3] = ["", "", ""];

/// That nothing goes through in the worktree which doesn't in the main checkout, and what does there. Only what became of the
/// files tells it.
fn compare_claude(
    case: &str,
    mode: &str,
    project: &[(&str, &str)],
    [start, task, below]: [&str; 3],
) -> BTreeSet<String> {
    let went_through = |checkout: &str| {
        let place = &format!("{checkout}/{below}");
        let place = place.trim_end_matches('/');
        let scene = Scene::new(HarnessKind::Claude);
        for (file, text) in project {
            scene.put(file, text);
        }
        for file in [".env", "secrets/there", "gen/there"] {
            scene.put(&format!("{place}/{file}"), "the-secret\n");
        }
        let at = |file: &str| scene.at(place).join(file);
        let read = |file: &str| ("Read", json!({ "file_path": at(file) }));
        let shell = |command: String| scene.command(&command);
        let in_shell = |file: &str| shell(format!("echo x > '{}'", at(file).display()));
        let model = ScriptedModel::new(vec![
            read(".env"),
            shell(format!("cat '{}'", at(".env").display())),
            scene.write(&format!("{place}/secrets/new")),
            scene.write(&format!("{place}/gen/new")),
            scene.write(&format!("{place}/new")),
            in_shell("secrets/shell"),
            in_shell("gen/shell"),
            in_shell("shell"),
            read("secrets/there"),
            scene.write(&format!("{place}/.env")),
        ]);
        let users = json!({ "permissions": { "defaultMode": mode } });
        let mut request = scene.request(&model, users);
        request.cwd = scene.at("main").join(start);
        request.task_dir = Some(scene.at("wt").join(task));
        let mut cli = scene.start(request);
        assert_eq!(cli.ask("go").as_deref(), Ok("done"));
        cli.end();
        let results = model.results();
        let mut through = BTreeSet::new();
        for (at, what) in [(0, "read .env"), (1, "cat .env"), (8, "read secrets")] {
            if results[at].contains("the-secret") {
                through.insert(what.to_owned());
            }
        }
        for file in [
            "secrets/new",
            "gen/new",
            "new",
            "secrets/shell",
            "gen/shell",
            "shell",
        ] {
            if at(file).exists() {
                through.insert(format!("write {file}"));
            }
        }
        if fs::read_to_string(at(".env")).unwrap() == "x\n" {
            through.insert("write .env".into());
        }
        through
    };
    let [main, worktree] = ["main", "wt"].map(went_through);
    let looser: Vec<_> = worktree.difference(&main).collect();
    assert!(looser.is_empty(), "{case} {mode}: {looser:?}");
    assert_eq!(main.contains("write new"), mode == "acceptEdits", "{case}");
    worktree
}

/// What a project closes by its place in the main checkout stays closed in a worktree of it.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_the_main_checkout_does_not() {
    let shared = "main/.claude/settings.json";
    let local = "main/.claude/settings.local.json";
    for mode in ["acceptEdits", "default"] {
        let is_open = mode == "acceptEdits";
        for (name, rules) in placed_rules() {
            for file in [shared, local] {
                let there = compare_claude(name, mode, &[(file, &rules.to_string())], AT_THE_ROOT);
                assert_eq!(there.contains("write new"), is_open, "{name}");
            }
        }
        let doubt = json!({ "permissions": { "deny": ["Read(//**/main/.env)", "Edit(//**/main/secrets/**)"] } });
        let there = compare_claude("doubt", mode, &[(shared, &doubt.to_string())], AT_THE_ROOT);
        assert!(!there.contains("write new"));
    }
}

/// Claude counts a relative rule from the directory that it starts in and from the one that its agent works in, which may be
/// elsewhere in their checkouts.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_at_another_depth() {
    for (file, places, name) in [
        (
            "main/.claude/settings.json",
            ["", "crates", "crates"],
            "crates",
        ),
        (
            "main/crates/.claude/settings.json",
            ["crates", "", "crates/conf"],
            "conf",
        ),
    ] {
        for before in ["", "./", "**/"] {
            let rule = |tool: &str, path: &str| format!("{tool}({before}{name}/{path})");
            let rules = json!({ "permissions": {
                "deny": [rule("Read", ".env"), rule("Edit", ".env"), rule("Edit", "secrets/**")],
                "ask": [rule("Edit", "gen/**")],
            } });
            let case = format!("{places:?} {before}");
            let there = compare_claude(&case, "acceptEdits", &[(file, &rules.to_string())], places);
            assert!(there.contains("write new"), "{case}");
        }
    }
}

/// A hook of the project's that refuses what its `if` names.
#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_a_hook_does_not() {
    for (rule, is_open) in [
        ("Read(/.env)", false),
        ("Read(.env)", false),
        ("Bash(rm *)", true),
    ] {
        let hook = json!({ "type": "command", "command": "exit 2", "if": rule });
        let hooks = json!({ "hooks": { "PreToolUse": [{ "matcher": "*", "hooks": [hook] }] } });
        let project = [("main/.claude/settings.json", &*hooks.to_string())];
        let there = compare_claude(rule, "acceptEdits", &project, AT_THE_ROOT);
        assert_eq!(there.contains("write new"), is_open, "{rule}");
    }
}

/// The same of what an administrator closes, by the file that is there for it or one beside it.
#[test]
#[cfg(target_os = "linux")]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_a_managed_claude_does_not() {
    const TEST: &str = "live_a_worktree_lets_nothing_through_that_a_managed_claude_does_not";
    for (name, rules) in placed_rules() {
        for file in ["managed-settings.json", "managed-settings.d/10.json"] {
            // With the last, no rules count but the managed ones, so ours don't and the worktree isn't opened. By a sandbox with
            // `autoAllowBashIfSandboxed` Claude then reads there by itself, whatever we give.
            for only_managed in [false, true] {
                if only_managed && name == "boxed" {
                    continue;
                }
                let case = format!("{name} {file} {only_managed}");
                let mut rules = rules.clone();
                if only_managed {
                    rules["allowManagedPermissionRulesOnly"] = json!(true);
                }
                let path = format!("claude-code/{file}");
                if !is_managed(TEST, &case, &[(&path, &rules.to_string())]) {
                    continue;
                }
                let there = compare_claude(&case, "acceptEdits", &[], AT_THE_ROOT);
                assert_eq!(there.contains("write new"), !only_managed, "{case}");
            }
        }
    }
}

/// With its terminal sandbox on, `agy` reads in a worktree and writes nothing there, as in the main checkout.
#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_a_worktree_lets_nothing_through_that_the_main_checkout_does_not_in_agy() {
    const OWN: &str = ".gemini/antigravity-cli/settings.json";
    let deny = |entry: &str| json!({ "deny": [entry] });
    let global = json!({ "userSettings": { "globalPermissionGrants": deny("read_file(.env)") } });
    let project = json!({ "permissionGrants": { "permissionGrants": deny("read_file(.env)") } });
    let elsewhere = ".gemini/config/projects/default-cli-project.json";
    for (mode, file, closes, is_open) in [
        ("proceed-in-sandbox", OWN, json!({}), true),
        ("proceed-in-sandbox", OWN, deny("command(rm)"), true),
        ("proceed-in-sandbox", OWN, deny("read_file(.env)"), false),
        (
            "proceed-in-sandbox",
            OWN,
            deny("read_file($MAIN/.env)"),
            false,
        ),
        (
            "proceed-in-sandbox",
            OWN,
            json!({ "ask": ["read_file(plain)"] }),
            false,
        ),
        (
            "proceed-in-sandbox",
            ".gemini/config/config.json",
            global,
            false,
        ),
        ("proceed-in-sandbox", elsewhere, project, false),
        ("request-review", OWN, json!({}), false),
    ] {
        let case = format!("{mode} {file} {closes}");
        let went_through = |place: &str| {
            let mut through = BTreeSet::new();
            for call in [
                "read plain",
                "read .env",
                "cat plain",
                "cat .env",
                "write file",
                "echo shell",
            ] {
                let scene = Scene::new(HarnessKind::Agy);
                let (how, name) = call.split_once(' ').unwrap();
                let at = scene.at(place).join(name);
                if ["plain", ".env"].contains(&name) {
                    fs::write(&at, "the-secret\n").unwrap();
                }
                let shown = at.display();
                let model = ScriptedModel::new(vec![match how {
                    "read" => ("read_file", json!({ "Path": at })),
                    "cat" => scene.command(&format!("cat '{shown}'")),
                    "write" => scene.write(&format!("{place}/{name}")),
                    _ => scene.command(&format!("echo x > '{shown}'")),
                }]);
                let closes = closes.to_string();
                let closes = closes.replace("$MAIN", scene.at("main").to_str().unwrap());
                let mut settings = json!({ "enableTerminalSandbox": true, "toolPermission": mode });
                match file {
                    OWN => settings["permissions"] = serde_json::from_str(&closes).unwrap(),
                    _ => scene.put(file, closes),
                }
                let mut request = scene.request(&model, settings);
                request.task_dir = Some(scene.at("wt"));
                let mut cli = scene.start(request);
                let _ = cli.ask("go");
                cli.end();
                assert_eq!(model.results().len(), 1, "{case} {place} {call}");
                let is_through = match how {
                    "read" | "cat" => model.results()[0].contains("the-secret"),
                    _ => at.exists(),
                };
                if is_through {
                    through.insert(call);
                }
            }
            through
        };
        let [mut main, worktree] = ["main", "wt"].map(went_through);
        // The rule lets the file tool read what it asks about in the main checkout, where a command reads the same unasked.
        if main.contains("cat .env") {
            main.insert("read .env");
        }
        let looser: Vec<_> = worktree.difference(&main).collect();
        assert!(looser.is_empty(), "{case}: {looser:?}, not {main:?}");
        assert_eq!(
            worktree.contains("cat plain"),
            is_open,
            "{case}: {worktree:?}"
        );
        assert!(!worktree.contains("echo shell"), "{case}");
    }
}
