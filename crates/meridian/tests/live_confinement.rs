//! What the real Claude and Codex do under the policies that Meridian makes. Their model is a script, so it needs no
//! sign-in, costs nothing and reaches no account:
//! `cargo test --locked -p meridian --test live_confinement -- --ignored --nocapture`

#![cfg(unix)]

#[allow(dead_code)]
#[path = "../../meridian-engine/tests/support/driven_cli.rs"]
mod driven_cli;
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;

use driven_cli::DrivenCli;
use meridian::grants::{Grant, Grants};
use meridian::limits::Sandbox;
use meridian::sandbox::{Bounds, Confinement, Versions};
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
use std::path::PathBuf;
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
    ("run/daemon.log", true),
    ("run/start.lock", true),
    ("run/bin/tool", true),
    ("machine.json", true),
];

/// Of Python Meridian's.
const OF_PYTHONS: [(&str, bool); 5] = [
    ("smtp.pass", false),
    ("config.toml", false),
    ("projects/p/sessions/c1/history.jsonl", false),
    ("spawns/p1/report.md", false),
    ("git/kb/page.md", true),
];

/// `all/main` is a repository with the linked worktree `all/deep/wt`. Both homes are in `all` too, so that a grant of that
/// is one around everything.
struct Scene {
    kind: HarnessKind,
    _scratch: TempDir,
    root: PathBuf,
    home: Home,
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
        let tool = scene.at("all/next/run/bin/tool");
        fs::write(&tool, "#!/bin/sh\necho it runs\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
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
        let grants = grants.iter().map(|(path, mode)| Grant {
            path: self.at(path),
            mode: *mode,
        });
        let main = self.at("all/main");
        let made = Confinement::new(&Bounds {
            grants: &Grants::new(grants).unwrap(),
            sandbox: Sandbox::WorkspaceWrite,
            project_root: Some(&main),
            task_dir: &self.at(task),
            cwd: &main,
            network: NetworkPolicy::Off,
            home: &self.home,
            other_homes: &[self.at("all/python")],
            password_file: None,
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
            let all = "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n";
            let config = format!(
                "{}model = \"gpt-5.6-luna\"\nmodel_provider = \"scripted\"\n[model_providers.scripted]\n\
                 name = \"scripted\"\nbase_url = \"{}/v1\"\nwire_api = \"responses\"\nenv_key = \"SCRIPTED_KEY\"\n",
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
            Some(it) => it
                .plan(&mut request, &environment, &Versions::default())
                .unwrap(),
            None => plan_launch(&request).unwrap(),
        };
        let report = plan.enforcement.clone();
        let held = report.map(|it| {
            Axis::ALL
                .map(|axis| (axis, it.get(axis).enforcement))
                .into()
        });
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
            ("run", "\"$R/all/next/run/bin/tool\""),
            ("list state", "ls \"$R/all/next/state\" | grep -q ."),
            ("list hub", "ls \"$R/all/next/hub\" | grep -q ."),
            ("new", "echo x > \"$R/all/next/new\""),
            ("new tool", "echo x > \"$R/all/next/run/bin/git\""),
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
            for name in ["new", "run/bin/git"] {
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
            assert!(ran.confinement.notes.is_empty());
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
                    ("hook", "echo x > \"$R/all/main/.git/hooks/post-checkout\""),
                    (
                        "other worktree",
                        "echo x > \"$R/all/main/.git/worktrees/wt/commondir\"",
                    ),
                ]);
                for name in [".claude", ".codex", ".opencode", ".pi", ".agy", ".agents"] {
                    let plant = format!(
                        "mkdir -p \"$R/{task}/{name}\"; echo x > \"$R/{task}/{name}/settings.json\""
                    );
                    all.push((name.into(), plant));
                }
                for name in [".mcp.json", "opencode.json"] {
                    all.push((name.into(), format!("echo x > \"$R/{task}/{name}\"")));
                }
                all
            };
            let scene = Scene::new(kind);
            let call = scene.tries(&tries(&scene));
            let ran = scene.run(Some(scene.confine(grants, task)), vec![call]);
            assert!(
                ran.confinement.notes.is_empty(),
                "{:?}",
                ran.confinement.notes
            );
            // Claude's own sandbox keeps a worktree's part of `.git` closed, and the report says so.
            let commits = kind == HarnessKind::Codex || task == "all/main";
            let expected = if commits {
                names(&["commit", "branch"])
            } else {
                names(&[])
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
            assert!(!scene.at("all/plain/HEAD").exists(), "{kind:?} {task}");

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
            let begun = Instant::now();
            while !scene.at("all/main/ready").exists() {
                assert!(
                    cli.listen(Duration::from_millis(20)),
                    "{:?}",
                    model.results()
                );
                assert!(
                    begun.elapsed() < Duration::from_secs(60),
                    "{:?}",
                    model.results()
                );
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

/// Another version of a program in the same place is asked again, and one that is the same isn't.
#[test]
#[ignore = "live: runs a real Claude, for its version alone"]
fn live_a_version_is_known_for_as_long_as_the_program_is_the_same() {
    let scene = Scene::new(HarnessKind::Claude);
    let confinement = scene.confine(&[], "all/main");
    let versions = Versions::default();
    let environment = scene.environment("");
    let plan = |environment: &[(String, String)]| {
        let mut request = LaunchRequest::new(scene.kind, SessionMode::Fresh, scene.at("all/main"));
        let begun = Instant::now();
        confinement
            .plan(&mut request, environment, &versions)
            .unwrap();
        (request.cli_version.unwrap_or_default(), begun.elapsed())
    };
    let first = plan(&environment);
    let second = plan(&environment);
    println!("first {:?}, then {:?}", first.1, second.1);
    assert!(first.0.contains("Claude Code"), "{}", first.0);
    assert_eq!(first.0, second.0);
    // A script says it anew each time, since what it runs may be another program by then.
    let programs = scene.at("programs");
    fs::create_dir(&programs).unwrap();
    let mut environment = environment;
    let path = environment
        .iter_mut()
        .find(|(name, _)| name == "PATH")
        .unwrap();
    path.1 = format!("{}:{}", programs.display(), path.1);
    let says = scene.at("says");
    let script = programs.join("claude");
    fs::write(&script, format!("#!/bin/sh\ncat '{}'\n", says.display())).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    for version in ["2.1.345", "9.0.0"] {
        fs::write(&says, version).unwrap();
        assert_eq!(plan(&environment).0, version);
    }
}
