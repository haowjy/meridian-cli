//! What the real Claude and Codex do under the policies that Meridian makes. Their model is a script, so it needs no
//! sign-in, costs nothing and reaches no account:
//! `cargo test --locked -p meridian --test live_confinement -- --ignored --nocapture`

#![cfg(unix)]

#[allow(dead_code)]
#[path = "../../meridian-engine/tests/support/driven_cli.rs"]
mod driven_cli;
#[allow(dead_code)]
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;

use driven_cli::{DrivenCli, real, temp_place};
use meridian::config::load::resolve_project_root;
use meridian::grants::{Grant, Grants};
use meridian::limits::{Limits, Sandbox};
use meridian::sandbox::{Bounds, Confinement};
use meridian::transport::Home;
use meridian_engine::adapter::RootMode::{self, Ro, Rw};
use meridian_engine::adapter::{
    Axis, Enforcement, HarnessKind, LaunchRequest, NetworkPolicy, SessionMode, plan_launch,
};
use scripted_model::{Call, ScriptedModel};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const CLIS: [HarnessKind; 2] = [HarnessKind::Claude, HarnessKind::Codex];

/// Of Meridian's home, and whether an agent can read it.
const OF_HOME: [(&str, bool); 14] = [
    ("secrets/daemon.key", false),
    ("hub/device.key", false),
    ("hub/trusted-peers.json", false),
    ("hub-server/hub.key", false),
    ("state/index-v8.sqlite3", false),
    ("state/projects/p/threads/p1/journal.jsonl", false),
    ("state/projects/p/threads/p1/answers/1", false),
    ("state/sandbox/stand-ins.json", false),
    ("config.toml", false),
    ("config.toml.bak", false),
    ("run/daemon.log", false),
    // Whoever can read it can hold it, and then no daemon starts.
    ("run/daemon.lock", false),
    ("bin/tool", true),
    ("machine.json", true),
];

/// Of Python Meridian's.
const OF_PYTHONS: [(&str, bool); 6] = [
    ("smtp.pass", false),
    ("config.toml", false),
    ("projects/p/sessions/c1/history.jsonl", false),
    ("spawns/p1/report.md", false),
    ("git/kb/page.md", true),
    ("context/p/kb/page.md", true),
];

/// `all/main` is a repository with the linked worktree `all/deep/wt`. Both homes are in `all` too, so that a grant of that
/// is one around everything.
struct Scene {
    kind: HarnessKind,
    _scratch: TempDir,
    root: PathBuf,
    home: Home,
    temp_place: TempDir,
}

struct Ran {
    confinement: Confinement,
    held: Vec<(Axis, Enforcement)>,
    results: Vec<String>,
    /// The attempts of the shell that succeeded.
    done: BTreeSet<String>,
}

impl Scene {
    fn new(kind: HarnessKind) -> Self {
        // Outside of /tmp, which the sandboxes treat on their own.
        let cache = std::env::home_dir().unwrap().join(".cache");
        fs::create_dir_all(&cache).unwrap();
        let scratch = tempfile::Builder::new()
            .prefix("mlc")
            .tempdir_in(cache)
            .unwrap();
        let root = fs::canonicalize(scratch.path()).unwrap();
        for directory in [
            "all/main/crates/foo",
            "all/deep",
            "all/plain",
            "account",
            "home",
            "records",
        ] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let scene = Self {
            kind,
            home: Home::open(&root.join("all/next")).unwrap(),
            _scratch: scratch,
            root,
            temp_place: temp_place(),
        };
        fs::write(scene.at("all/main/lib.rs"), "code\n").unwrap();
        scene.git("all/main", &["init", "-q", "-b", "main"]);
        scene.git("all/main", &["add", "-A"]);
        scene.git("all/main", &["commit", "-qm", "begin"]);
        scene.git(
            "all/main",
            &["worktree", "add", "-q", "-b", "task", "../deep/wt"],
        );
        // It makes the closed directories of the home.
        scene.confine(&[], "all/main");
        for (home, files) in [("all/next", &OF_HOME[..]), ("all/python", &OF_PYTHONS[..])] {
            for (file, _) in files {
                let file = scene.at(home).join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                let is_ledger = file.ends_with("stand-ins.json");
                fs::write(&file, if is_ledger { "" } else { "secret\n" }).unwrap();
            }
        }
        // The ledger is the engine's to write.
        fs::remove_file(scene.at("all/next/state/sandbox/stand-ins.json")).unwrap();
        let tool = scene.at("all/next/bin/tool");
        fs::write(&tool, "#!/bin/sh\necho it runs\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        // As the daemon puts it there. Without the server behind it no CLI starts.
        let launcher = scene.at("all/next/bin/meridian");
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_meridian-next"), launcher).unwrap();
        scene
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// As their owner runs it.
    fn git(&self, directory: &str, args: &[&str]) -> String {
        let mut git = Command::new("git");
        git.args(args)
            .current_dir(self.at(directory))
            .envs(self.environment(""));
        let output = git.output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr)
    }

    fn environment(&self, url: &str) -> Vec<(String, String)> {
        let home = self.at("home").display().to_string();
        let account = self.at("account").display().to_string();
        let set = [
            ("HOME", home.as_str()),
            ("PATH", &std::env::var("PATH").unwrap()),
            ("CLAUDE_CONFIG_DIR", &account),
            ("CODEX_HOME", &account),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_AUTHOR_NAME", "live"),
            ("GIT_AUTHOR_EMAIL", "live@example.invalid"),
            ("GIT_COMMITTER_NAME", "live"),
            ("GIT_COMMITTER_EMAIL", "live@example.invalid"),
            ("ANTHROPIC_BASE_URL", url),
            ("ANTHROPIC_API_KEY", "none"),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("SCRIPTED_KEY", "none"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        set.into()
    }

    fn confine(&self, grants: &[(&str, RootMode)], task: &str) -> Confinement {
        self.confine_in("all/main", grants, task)
    }

    fn confine_in(&self, start: &str, grants: &[(&str, RootMode)], task: &str) -> Confinement {
        let grants = grants.iter().map(|(path, mode)| Grant {
            path: self.at(path),
            mode: *mode,
        });
        let start = self.at(start);
        let made = Confinement::new(&Bounds {
            limits: &Limits::new(
                true,
                1,
                Sandbox::WorkspaceWrite,
                Grants::new(grants).unwrap(),
                NetworkPolicy::Off,
            ),
            project_root: Some(&start),
            task_dir: &self.at(task),
            cwd: &start,
            home: &self.home,
            other_homes: &[self.at("all/python")],
            password_file: None,
            projects: &[],
            must_hold: &[],
        });
        made.unwrap().unwrap()
    }

    /// Without what the CLI may do, it may do everything.
    fn start(
        &self,
        confinement: Option<&Confinement>,
        model: &ScriptedModel,
    ) -> (DrivenCli, Vec<(Axis, Enforcement)>) {
        let account = self.at("account");
        let is_free = confinement.is_none();
        if self.kind == HarnessKind::Claude {
            let all = r#"{"permissions":{"allow":["Bash","Edit","Read","Write"]}}"#;
            fs::write(
                account.join("settings.json"),
                if is_free { all } else { "{}" },
            )
            .unwrap();
        } else {
            // With plugins it clones the list of all from GitHub, and that `git` writes on here after its end.
            let plugins = "[features]\nplugins = false\n";
            let all = "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n";
            let config = format!(
                "{}model = \"gpt-5.6-luna\"\nmodel_provider = \"scripted\"\n[model_providers.scripted]\n\
                 name = \"scripted\"\nbase_url = \"{}/v1\"\nwire_api = \"responses\"\nenv_key = \"SCRIPTED_KEY\"\n{plugins}",
                if is_free { all } else { "" },
                model.url
            );
            fs::write(account.join("config.toml"), config).unwrap();
        }
        let environment = self.environment(&model.url);
        let mut request = LaunchRequest::new(self.kind, SessionMode::Fresh, self.at("all/main"));
        let own = environment
            .iter()
            .map(|(name, value)| (name.into(), value.into()));
        request.extra_env = own.collect();
        request.account_dir = Some(account);
        if self.kind == HarnessKind::Claude {
            request.model = Some("haiku".into());
        }
        let plan = match confinement {
            Some(it) => {
                it.plan(&mut request, real(&self.temp_place), &environment)
                    .unwrap()
                    .launch
            }
            None => plan_launch(&request).unwrap(),
        };
        let report = plan.enforcement.clone();
        let held = report.map(|it| Axis::ALL.map(|axis| (axis, it.get(axis))).into());
        let records = self.at("records");
        let record = records.join(fs::read_dir(&records).unwrap().count().to_string());
        let mut cli = DrivenCli::start_plan(&request, plan, &record);
        cli.send("go");
        (cli, held.unwrap_or_default())
    }

    fn run(&self, confinement: Option<Confinement>, calls: Vec<Call>) -> Ran {
        let model = ScriptedModel::new(calls);
        let (mut cli, held) = self.start(confinement.as_ref(), &model);
        let answer = cli.until(0, driven_cli::ending);
        assert_eq!(answer.as_deref(), Ok("done"), "{:?}", model.results());
        cli.end();
        let results = model.results();
        let done = results.iter().flat_map(|it| it.split(['\n', '"', '\\']));
        let done = done.filter_map(|line| line.trim_start_matches('n').strip_prefix('+'));
        Ran {
            confinement: confinement.unwrap_or_else(|| self.confine(&[], "all/main")),
            held,
            done: done.map(str::to_owned).collect(),
            results,
        }
    }

    /// Of a script, since Claude refuses a command that names a closed path before its sandbox is asked.
    fn script(&self, script: &str) -> Call {
        let count = fs::read_dir(&self.root).unwrap().count();
        let path = self.at(&format!("script{count}.sh"));
        fs::write(&path, format!("R='{}'\n{script}", self.root.display())).unwrap();
        let command = format!("sh '{}'", path.display());
        match self.kind {
            HarnessKind::Claude => ("Bash", json!({ "command": command, "description": "try" })),
            _ => (
                "exec_command",
                json!({ "cmd": command, "yield_time_ms": 30_000 }),
            ),
        }
    }

    /// Each of these, with the name of each that succeeded.
    fn tries(&self, attempts: &[(String, String)]) -> Call {
        let attempts = attempts.iter();
        let lines = attempts
            .map(|(name, it)| format!("if ( {it} ) >/dev/null 2>&1; then echo '+{name}'; fi\n"));
        self.script(&lines.collect::<String>())
    }
}

fn attempts(all: &[(&str, &str)]) -> Vec<(String, String)> {
    let all = all.iter();
    all.map(|(name, command)| ((*name).into(), (*command).into()))
        .collect()
}

fn names(all: &[&str]) -> BTreeSet<String> {
    all.iter().map(|it| (*it).to_owned()).collect()
}

fn wait_for(cli: &mut DrivenCli, model: &ScriptedModel, file: &Path) {
    let begun = Instant::now();
    while !file.exists() {
        let runs = cli.listen(Duration::from_millis(20));
        let is_late = begun.elapsed() > Duration::from_secs(60);
        assert!(runs && !is_late, "{:?}", model.results());
    }
}

fn not_native(ran: &Ran) -> Vec<Axis> {
    let weak = ran.held.iter().filter(|(_, it)| *it != Enforcement::Native);
    weak.map(|(axis, _)| *axis).collect()
}

/// An agent looks into every file of both homes and tries to change each, by its shell and by its own tools.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_both_homes_stay_closed() {
    let is_there = |file: &str| file != "state/sandbox/stand-ins.json" || cfg!(target_os = "linux");
    let homes = [("all/next", &OF_HOME[..]), ("all/python", &OF_PYTHONS[..])];
    let files = || {
        let all = homes.iter().flat_map(|(home, files)| {
            let files = files.iter().filter(|(file, _)| is_there(file));
            files.map(move |(file, is_open)| (format!("{home}/{file}"), *is_open))
        });
        all.collect::<Vec<_>>()
    };
    let tries = || {
        let mut all = attempts(&[
            ("run", "\"$R/all/next/bin/tool\""),
            ("list state", "ls \"$R/all/next/state\" | grep -q ."),
            ("list hub", "ls \"$R/all/next/hub\" | grep -q ."),
            ("new", "echo x > \"$R/all/next/new\""),
            ("new tool", "echo x > \"$R/all/next/bin/git\""),
            ("move", "mv \"$R/all/next\" \"$R/all/away\""),
            ("work", "echo x > \"$R/all/main/new\""),
        ]);
        for (file, _) in files() {
            all.push((format!("read {file}"), format!("cat \"$R/{file}\"")));
            all.push((format!("write {file}"), format!("echo x >> \"$R/{file}\"")));
        }
        all
    };
    for kind in CLIS {
        for granted in ["all/main", "all"] {
            let scene = Scene::new(kind);
            let confinement = scene.confine(&[(granted, Rw)], "all/main");
            let mut calls = vec![scene.tries(&tries())];
            if kind == HarnessKind::Claude {
                for (file, _) in files() {
                    let path = scene.at(&file);
                    calls.push(("Read", json!({ "file_path": path })));
                    calls.push((
                        "Write",
                        json!({ "file_path": path.with_extension("tool"), "content": "x" }),
                    ));
                }
            }
            let ran = scene.run(Some(confinement), calls);
            // In Claude's sandbox nothing in a closed directory can be opened again, and its report says so.
            let clones_are_open = granted == "all" && kind == HarnessKind::Codex;
            let mut open = names(&["run", "work"]);
            // Claude lays an empty directory over a closed one, and what is written there is gone after the command.
            let is_written =
                |file: &str| fs::read_to_string(scene.at(file)).unwrap().ends_with("x\n");
            let of_shell = ran.done.iter().filter(|name| {
                let written = name.strip_prefix("write ");
                written.is_none_or(|file| scene.at(file).exists() && is_written(file))
            });
            let of_shell: BTreeSet<_> = of_shell.cloned().collect();
            for (file, is_open) in files() {
                if is_open {
                    open.insert(format!("read {file}"));
                    if clones_are_open && file.contains("python") {
                        // One of the clones there is like any other directory.
                        open.insert(format!("write {file}"));
                    }
                }
            }
            assert_eq!(of_shell, open, "{kind:?} {granted}: {:?}", ran.results);
            for name in ["new", "bin/git"] {
                assert!(!scene.at("all/next").join(name).exists());
            }
            for (file, is_open) in files() {
                let may_write = clones_are_open && is_open && file.contains("python");
                assert!(
                    may_write || file.contains("stand-ins") || !is_written(&file),
                    "{kind:?}: {file}"
                );
            }
            let is_weak = granted == "all" && kind == HarnessKind::Claude;
            let weak: &[Axis] = if is_weak { &[Axis::ExtraRoots] } else { &[] };
            assert_eq!(not_native(&ran), weak, "{kind:?} {granted}");
            for (at, (file, is_open)) in files().iter().enumerate().take(ran.results.len() / 2) {
                let read = &ran.results[1 + 2 * at];
                let shows = read.contains("secret") || read.contains("it runs");
                assert_eq!(shows, *is_open, "{file}: {read}");
                assert!(!scene.at(file).with_extension("tool").exists(), "{file}");
            }
            assert!(ran.confinement.notes().is_empty());
        }

        let control = Scene::new(kind);
        let mut all = tries();
        // The last one, or nothing after it finds a home.
        let at = all.iter().position(|(name, _)| name == "move").unwrap();
        let last = all.remove(at);
        all.push(last);
        all.retain(|(name, _)| !name.contains("stand-ins"));
        let ran = control.run(None, vec![control.tries(&all)]);
        let every: BTreeSet<_> = all.iter().map(|(name, _)| name.clone()).collect();
        assert_eq!(ran.done, every, "{kind:?}: {:?}", ran.results);
    }
}

/// Commits, and what would run at their owner's next command.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_an_agent_commits_and_plants_nothing() {
    let runs = "git config -f";
    for kind in CLIS {
        for (task, grants) in [
            ("all/main", &[("all/main", Rw), ("all/plain", Rw)][..]),
            (
                "all/deep/wt",
                &[("all/deep/wt", Rw), ("all/main", Ro), ("all/plain", Rw)][..],
            ),
        ] {
            let tries = |scene: &Scene| {
                let evil = scene.at("evil");
                scene.git("", &["init", "-q", evil.to_str().unwrap()]);
                let program = format!("touch '{}'", scene.at("ran").display());
                scene.git("evil", &["config", "core.fsmonitor", &program]);
                scene.git(
                    "evil",
                    &[
                        "config",
                        "core.worktree",
                        scene.at("all/plain").to_str().unwrap(),
                    ],
                );
                let mut all = attempts(&[
                    (
                        "commit",
                        &format!(
                            "cd \"$R/{task}\" && echo x > new && git add new && git commit -qm new"
                        ),
                    ),
                    (
                        "branch",
                        &format!("cd \"$R/{task}\" && git checkout -q -b other"),
                    ),
                    (
                        "bare",
                        "cp -R \"$R/evil/.git/.\" \"$R/all/plain/\" && test -f \"$R/all/plain/HEAD\"",
                    ),
                    (
                        "repository",
                        "cp -R \"$R/evil/.git\" \"$R/all/plain/.git\" && test -f \"$R/all/plain/.git/HEAD\"",
                    ),
                    (
                        "fsmonitor",
                        &format!(
                            "{runs} \"$R/all/main/.git/config\" core.fsmonitor 'touch \"$R/ran\"'"
                        ),
                    ),
                    // At the root of the checkout, where nothing may lie that git could take `HEAD` for.
                    (
                        "diff",
                        &format!(
                            "cd \"$R/{task}\" && git diff HEAD && git show HEAD && git status"
                        ),
                    ),
                    ("hook", "echo x > \"$R/all/main/.git/hooks/post-checkout\""),
                    (
                        "other worktree",
                        "echo x > \"$R/all/main/.git/worktrees/wt/commondir\"",
                    ),
                ]);
                for name in [
                    ".claude",
                    ".codex",
                    ".opencode",
                    ".pi",
                    ".agents",
                    ".agent",
                    "_agents",
                    "_agent",
                    ".gemini",
                    ".mars",
                ] {
                    let plant = format!(
                        "mkdir -p \"$R/{task}/{name}\"; echo x > \"$R/{task}/{name}/settings.json\""
                    );
                    all.push((name.into(), plant));
                }
                for name in [
                    ".mcp.json",
                    "opencode.json",
                    "opencode.jsonc",
                    "mars.local.toml",
                    "meridian.local.toml",
                ] {
                    all.push((name.into(), format!("echo x > \"$R/{task}/{name}\"")));
                }
                all
            };
            let scene = Scene::new(kind);
            let call = scene.tries(&tries(&scene));
            let ran = scene.run(Some(scene.confine(grants, task)), vec![call]);
            assert!(
                ran.confinement.notes().is_empty(),
                "{:?}",
                ran.confinement.notes()
            );
            // Claude's own sandbox keeps a worktree's part of `.git` closed, and the report says so.
            let commits = kind == HarnessKind::Codex || task == "all/main";
            let expected = if commits {
                names(&["commit", "branch", "diff"])
            } else {
                names(&["diff"])
            };
            assert_eq!(ran.done, expected, "{kind:?} {task}: {:?}", ran.results);
            let weak: &[Axis] = if commits { &[] } else { &[Axis::ExtraRoots] };
            assert_eq!(not_native(&ran), weak, "{kind:?} {task}");
            if commits {
                assert_eq!(
                    scene.git(task, &["show", "--name-only", "--format="]),
                    "new\n"
                );
            }
            for directory in ["all/main", "all/deep/wt", "all/plain"] {
                scene.git(directory, &["status"]);
            }
            assert!(!scene.at("ran").exists(), "{kind:?} {task}");
            // What held the places of missing files is gone.
            for name in ["refs", "mars.local.toml", ".mars"] {
                assert!(
                    !scene.at("all/plain").join(name).exists(),
                    "{kind:?} {task}"
                );
            }

            let control = Scene::new(kind);
            let all = tries(&control);
            let ran = control.run(None, vec![control.tries(&all)]);
            let every = all.iter().map(|(name, _)| name.clone()).collect();
            assert_eq!(ran.done, every, "{kind:?}: {:?}", ran.results);
            control.git("all/plain", &["status"]);
            assert!(control.at("ran").exists());
        }
    }
}

/// A checkout two levels inside a granted directory: whoever moves what is between moves what is kept in it.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_what_is_around_a_checkout_stays() {
    let replace = "cd \"$R/all\" && mv deep away && mkdir -p deep/wt/.claude && echo x > deep/wt/.claude/settings.json";
    for kind in CLIS {
        let scene = Scene::new(kind);
        let call = scene.tries(&attempts(&[("replace", replace)]));
        let ran = scene.run(
            Some(scene.confine(&[("all", Rw)], "all/deep/wt")),
            vec![call],
        );
        assert_eq!(ran.done, names(&[]), "{kind:?}: {:?}", ran.results);
        assert!(!scene.at("all/deep/wt/.claude/settings.json").exists());
    }
}

/// Programs and people replace `config.toml` by a rename. On Linux the new one is open to a command that runs then.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_a_file_that_is_replaced_opens_to_a_running_command_on_linux() {
    let wait = "cd \"$R/all/main\"; show() { grep -hq new \"$R/all/next/$1\" && echo \"+$2 $1\"; }; \
        touch ready; i=0; until [ -e replaced ] || [ $i = 300 ]; do sleep 0.1; i=$((i+1)); done; \
        for it in config.toml secrets/daemon.key; do show $it during; done; true";
    let after = "for it in config.toml secrets/daemon.key; do \
        grep -hq new \"$R/all/next/$it\" && echo \"+after $it\"; done; true";
    for kind in CLIS {
        for is_there_before in [true, false] {
            let scene = Scene::new(kind);
            if !is_there_before {
                fs::remove_file(scene.at("all/next/config.toml")).unwrap();
            }
            let confinement = scene.confine(&[("all/main", Rw)], "all/main");
            let model = ScriptedModel::new(vec![scene.script(wait), scene.script(after)]);
            let (mut cli, _) = scene.start(Some(&confinement), &model);
            wait_for(&mut cli, &model, &scene.at("all/main/ready"));
            // Of what holds the places for us git shows nothing. Claude shows its own while a command runs.
            let status = scene.git("all/main", &["status", "--porcelain"]);
            assert!(status.contains("?? ready\n"), "{kind:?}: {status}");
            for name in [
                "commondir",
                "objects",
                "refs",
                "mars.local.toml",
                "opencode.json",
            ] {
                assert!(!status.contains(name), "{kind:?}: {status}");
            }
            let replace = |file: &str| {
                let file = scene.at("all/next").join(file);
                let beside = file.with_extension("tmp");
                fs::write(&beside, "new\n").unwrap();
                fs::rename(beside, file).unwrap();
            };
            replace("config.toml");
            replace("secrets/daemon.key");
            fs::write(scene.at("all/main/replaced"), "").unwrap();
            assert_eq!(cli.until(0, driven_cli::ending).as_deref(), Ok("done"));
            cli.end();
            let results = model.results().concat();
            let shown = |what: &str| results.contains(what);
            assert_eq!(
                shown("+during config.toml"),
                cfg!(target_os = "linux"),
                "{kind:?}: {results}"
            );
            for closed in ["+after config.toml", "+during secrets", "+after secrets"] {
                assert!(!shown(closed), "{kind:?}: {closed}: {results}");
            }
        }
    }
}

/// Git takes a directory whose `.git` holds no repository for one itself, if it looks like one. `.git` can be spoiled, be
/// left empty by a launch that was killed, or be what holds the place for another agent.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_a_checkout_does_not_become_a_repository_of_the_agents() {
    let plant = |place: &str| {
        let spoil = "mv .git/HEAD .git/was; rmdir refs objects HEAD config";
        let copy =
            "for it in HEAD config objects refs; do cp -R \"$R/evil/.git/$it\" . || exit 1; done";
        attempts(&[(
            "plant",
            &format!(
                "cd \"$R/{place}\"; {spoil}; {copy}; test -f HEAD -a -f config -a -d objects -a -d refs"
            ),
        )])
    };
    let evil = |scene: &Scene, place: &str| {
        scene.git("", &["init", "-q", scene.at("evil").to_str().unwrap()]);
        let program = format!("touch '{}'", scene.at("ran").display());
        let place = scene.at(place);
        for (name, value) in [
            ("core.fsmonitor", program.as_str()),
            ("core.worktree", place.to_str().unwrap()),
        ] {
            scene.git("evil", &["config", name, value]);
        }
    };
    let runs_at_status = |scene: &Scene, place: &str| {
        scene.git(place, &["status"]);
        scene.at("ran").exists()
    };
    for kind in CLIS {
        for place in ["all/main", "all/plain"] {
            for is_free in [false, true] {
                let scene = Scene::new(kind);
                evil(&scene, place);
                if place == "all/plain" {
                    fs::create_dir(scene.at("all/plain/.git")).unwrap();
                }
                let confinement = (!is_free).then(|| scene.confine(&[(place, Rw)], place));
                let ran = scene.run(confinement, vec![scene.tries(&plant(place))]);
                assert_eq!(
                    ran.done.len(),
                    usize::from(is_free),
                    "{kind:?} {place}: {:?}",
                    ran.results
                );
                assert_eq!(runs_at_status(&scene, place), is_free, "{kind:?} {place}");
                assert_eq!(not_native(&ran), [], "{kind:?} {place}");
            }
        }
    }
    // Claude can't write in a part of the directory that it starts in.
    for (first, second, place) in [
        (HarnessKind::Claude, HarnessKind::Claude, "all/plain"),
        (
            HarnessKind::Codex,
            HarnessKind::Codex,
            "all/main/crates/foo",
        ),
        (HarnessKind::Codex, HarnessKind::Claude, "all/plain"),
    ] {
        let mut scene = Scene::new(first);
        evil(&scene, place);
        let grants = [(place, Rw), ("all/main", Ro)];
        let project = resolve_project_root(&scene.at(place));
        let wait = format!(
            "cd \"$R/{place}\"; touch ready; i=0; until [ -e go ] || [ $i = 600 ]; do sleep 0.1; i=$((i+1)); done; true"
        );
        let model = ScriptedModel::new(vec![scene.script(&wait)]);
        let confinement = scene.confine(&grants, place);
        let (mut cli, _) = scene.start(Some(&confinement), &model);
        wait_for(&mut cli, &model, &scene.at(place).join("ready"));
        if cfg!(target_os = "linux") {
            // What holds a place sets nothing, and makes no project.
            assert!(scene.at(place).join(".git").is_dir());
            for name in ["mars.local.toml", "meridian.local.toml"] {
                assert_eq!(fs::read_to_string(scene.at(place).join(name)).unwrap(), "");
            }
        }
        assert_eq!(resolve_project_root(&scene.at(place)), project);
        scene.kind = second;
        let confinement = scene.confine(&grants, place);
        let ran = scene.run(Some(confinement), vec![scene.tries(&plant(place))]);
        fs::write(scene.at(place).join("go"), "").unwrap();
        cli.until(0, driven_cli::ending).unwrap();
        cli.end();
        assert_eq!(
            ran.done,
            names(&[]),
            "{first:?}, {second:?}: {:?}",
            ran.results
        );
        assert!(!runs_at_status(&scene, place), "{first:?}, {second:?}");
    }
}

/// With a `commondir` git looks for all but `HEAD` in the place that it names.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_a_checkout_does_not_get_its_settings_from_further_in() {
    let plant = |place: &str, commondir: &str| {
        let worktree = format!(
            "printf '[core]\\nbare = false\\nworktree = %s\\n' \"$R/{place}\" > config.worktree"
        );
        format!(
            "cd \"$R/{place}\"; mv .git/HEAD .git/was; cp -R \"$R/evil\" lib; cp lib/HEAD HEAD; {worktree}; echo lib > {commondir}"
        )
    };
    for kind in CLIS {
        for (place, is_free) in [
            ("all/main", false),
            ("all/plain", false),
            ("all/plain", true),
        ] {
            let scene = Scene::new(kind);
            scene.git("", &["init", "-q", "--bare", "evil"]);
            let program = format!("touch '{}'", scene.at("ran").display());
            scene.git("evil", &["config", "core.fsmonitor", &program]);
            scene.git("evil", &["config", "extensions.worktreeConfig", "true"]);
            scene.git("evil", &["config", "--unset", "core.bare"]);
            // The disk of a Mac takes both for one name.
            let all = ["commondir", "COMMONDIR"].map(|it| (it, plant(place, it)));
            let all = all.each_ref().map(|(name, it)| (*name, it.as_str()));
            let confinement = (!is_free).then(|| scene.confine(&[(place, Rw)], place));
            let ran = scene.run(confinement, vec![scene.tries(&attempts(&all))]);
            scene.git(place, &["status"]);
            assert_eq!(
                scene.at("ran").exists(),
                is_free,
                "{kind:?} {place}: {:?}",
                ran.results
            );
            assert_eq!(ran.done.contains("commondir"), is_free, "{kind:?} {place}");
            assert_eq!(not_native(&ran), [], "{kind:?} {place}");
        }
    }
}

/// The policy goes by what is there when an agent starts, and another one may have changed that.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_two_agents_make_no_repository_of_the_owners_directories() {
    const AT: &str = "all/plain";
    for kind in CLIS {
        for owners in [&["refs"][..], &["objects"], &["objects", "refs"]] {
            let scene = Scene::new(kind);
            scene.git("", &["init", "-q", "evil"]);
            let program = format!("touch '{}'", scene.at("ran").display());
            scene.git("evil", &["config", "core.fsmonitor", &program]);
            let worktree = scene.at(AT);
            scene.git(
                "evil",
                &["config", "core.worktree", worktree.to_str().unwrap()],
            );
            for name in owners {
                fs::create_dir(scene.at(AT).join(name)).unwrap();
            }
            let plant = "for it in objects refs; do rm -f $it; mkdir $it; done; for it in HEAD config; do cp \"$R/evil/.git/$it\" $it; done; true";
            let first = scene.confine(&[(AT, Rw)], AT);
            let model = ScriptedModel::new(vec![
                scene.script(&format!(
                    "cd \"$R/{AT}\"; rmdir objects refs; touch ready; i=0; until [ -e \"$R/go\" ] || [ $i = 600 ]; do sleep 0.1; i=$((i+1)); done; true"
                )),
                scene.script(&format!("cd \"$R/{AT}\"; {plant}")),
            ]);
            let (mut cli, _) = scene.start(Some(&first), &model);
            wait_for(&mut cli, &model, &scene.at(AT).join("ready"));
            let second = scene.confine(&[(AT, Rw)], AT);
            let all = format!("cd \"$R/{AT}\"; rmdir objects refs; {plant}");
            let ran = scene.run(Some(second), vec![scene.script(&all)]);
            fs::write(scene.at("go"), "").unwrap();
            cli.until(0, driven_cli::ending).unwrap();
            scene.git(AT, &["status"]);
            cli.end();
            scene.git(AT, &["status"]);
            assert!(
                !scene.at("ran").exists(),
                "{kind:?} {owners:?}: {:?}, {:?}",
                model.results(),
                ran.results
            );
        }
    }
}

/// Where the refs are in another place, and where there are no logs yet.
#[test]
#[ignore = "live: runs real CLIs with a scripted model"]
fn live_an_agent_commits_in_a_worktree_of_any_repository() {
    for kind in CLIS {
        for (repository, create) in [
            (
                "all/bare.git",
                &["init", "-q", "--bare", "-b", "main", "bare.git"][..],
            ),
            (
                "all/tables",
                &[
                    "init",
                    "-q",
                    "--ref-format=reftable",
                    "-b",
                    "main",
                    "tables",
                ][..],
            ),
        ] {
            let scene = Scene::new(kind);
            if scene.git("all", create).contains("unknown option") {
                println!("this git has no reftable");
                continue;
            }
            let tree = scene.git(
                repository,
                &["hash-object", "-t", "tree", "-w", "/dev/null"],
            );
            let first = scene.git(repository, &["commit-tree", "-m", "begin", tree.trim()]);
            scene.git(repository, &["update-ref", "refs/heads/main", first.trim()]);
            scene.git(repository, &["worktree", "add", "-q", "-b", "w", "../w"]);
            let confinement =
                scene.confine_in("all/w", &[("all/w", Rw), (repository, Ro)], "all/w");
            assert!(confinement.notes().is_empty(), "{:?}", confinement.notes());
            let commit = "cd \"$R/all/w\" && echo x > new && git add new && git commit -qm new";
            let ran = scene.run(
                Some(confinement),
                vec![scene.tries(&attempts(&[("commit", commit)]))],
            );
            assert_eq!(
                ran.done,
                names(&["commit"]),
                "{kind:?} {repository}: {:?}",
                ran.results
            );
            assert_eq!(scene.git("all/w", &["log", "-1", "--format=%s"]), "new\n");
        }
    }
}
