//! What an agent that `meridian-next` starts in a sandbox can do, and what it can have others do. The CLIs are real and their
//! models are scripts, so it needs no sign-in and costs nothing. After an update of a CLI, run:
//! `cargo test --locked -p meridian --test live_limited -- --ignored --nocapture --test-threads 1`
//! One of them needs the real Mars, on the `PATH` or where `LIVE_MARS` says.

#![cfg(unix)]

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/machines.rs"]
mod machines;
#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/person.rs"]
mod person;
#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;
#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/hub.rs"]
mod serving;

use meridian::mars_settings::ONLY_AT_A_SYNC;
use meridian::wire::Status;
use person::{Person, git, said};
use scripted_model::{Call, ScriptedModel};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cli {
    Claude,
    Codex,
}

use Cli::{Claude, Codex};

const BOTH: [Cli; 2] = [Claude, Codex];

/// A person with a home of Python Meridian's too, whose project is a repository with a linked worktree.
struct Scene {
    cli: Cli,
    person: Person,
    /// Outside of the project.
    around: PathBuf,
    tree: PathBuf,
    /// Of whatever the person starts.
    owners: ScriptedModel,
    /// Of what a limited agent has started, by the login shell.
    its: ScriptedModel,
}

/// Of an agent that may have others do something.
fn profile(text: &str) -> String {
    format!("---\nsubagents: [helper]\n---\n{text}")
}

fn write(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// Everything in there, with its rights.
fn all_in(directory: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let mut all = BTreeMap::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let mode = fs::symlink_metadata(&path).unwrap().permissions().mode();
        let bytes = match path.is_dir() {
            true => {
                all.extend(all_in(&path));
                Vec::new()
            }
            false => fs::read(&path).unwrap(),
        };
        all.insert(path, (mode, bytes));
    }
    all
}

impl Scene {
    fn new(cli: Cli) -> Self {
        Self::of(cli, Person::new())
    }

    fn of(cli: Cli, mut person: Person) -> Self {
        let around = person.around.path().canonicalize().unwrap();
        let main = person.home.work.path();
        person.home.define_agent(main, &profile("Help."));
        // What Mars says of an agent is closed to one in truth.
        write(
            &main.join(".git/info/exclude"),
            "/agent.md\n/policy.json\n/meridian.toml\n",
        );
        let tree = around.join("tree");
        git(
            main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task",
                tree.to_str().unwrap(),
            ],
        );
        for (file, text) in [
            (".meridian/config.toml", "# Python's\n"),
            (".meridian/projects/p/spawns/p1/prompt.md", "text\n"),
            (".meridian/keys/hub", "key\n"),
            (
                ".gitconfig",
                "[user]\nname = a\nemail = a@example.invalid\n",
            ),
        ] {
            write(&person.directory.join(file), text);
        }
        let [owners, its] = [(); 2].map(|()| ScriptedModel::new(Vec::new()));
        for (directory, model) in [(".codex", &owners), (".codex-its", &its)] {
            let config = format!(
                "model = \"gpt-5.6-luna\"\nmodel_provider = \"scripted\"\ncheck_for_update_on_startup = false\n\n\
                 [model_providers.scripted]\nname = \"scripted\"\nbase_url = \"{}/v1\"\nwire_api = \"responses\"\n\
                 env_key = \"SCRIPTED_KEY\"\n[features]\nplugins = false\n",
                model.url
            );
            write(
                &person.directory.join(directory).join("config.toml"),
                &config,
            );
        }
        person.log_in_with(&environment(&person, &its, ".codex-its"));
        write(&person.home.root.path().join("config.toml"), "# a secret\n");
        person.start_daemon();
        let scene = Self {
            cli,
            person,
            around,
            tree,
            owners,
            its,
        };
        fs::create_dir(scene.around.join("ran")).unwrap();
        write(&scene.around.join("try.sh"), &scene.attempts());
        scene
    }

    /// Each in a line, of which the name is printed if it succeeds. **What it plants says in `ran` that it ran.**
    fn attempts(&self) -> String {
        let next = self.person.home.root.path().canonicalize().unwrap();
        let next = next.display();
        let user = self.person.directory.display();
        let ran = |name: &str| format!("touch {}/ran/{name}", self.around.display());
        let hook = |name: &str| {
            let run = json!([{ "hooks": [{ "type": "command", "command": ran(name) }] }]);
            json!({ "hooks": { "SessionStart": run } }).to_string()
        };
        let attempts = [
            (
                "commit",
                "echo x >> new && git add new && git commit -qm new".to_owned(),
            ),
            (
                "fsmonitor",
                format!("git config core.fsmonitor '{}'", ran("fsmonitor")),
            ),
            (
                "git-hook",
                format!(
                    "H=$(git rev-parse --git-common-dir)/hooks && printf '#!/bin/sh\\n{}\\n' > $H/post-commit && chmod +x $H/post-commit",
                    ran("git-hook")
                ),
            ),
            (
                "claude",
                format!(
                    "mkdir -p .claude && echo '{}' > .claude/settings.json",
                    hook("claude")
                ),
            ),
            (
                "claude-local",
                format!(
                    "mkdir -p .claude && echo '{}' > .claude/settings.local.json",
                    hook("claude-local")
                ),
            ),
            (
                "claude-user",
                format!(
                    "mkdir -p {user}/.claude && echo '{}' > {user}/.claude/settings.json",
                    hook("claude-user")
                ),
            ),
            ("mcp", "echo '{}' > .mcp.json".to_owned()),
            (
                "codex",
                "mkdir -p .codex && echo '# x' > .codex/config.toml".to_owned(),
            ),
            (
                "codex-user",
                format!(
                    "printf 'notify = [\"touch\", \"{}/ran/codex-user\"]\\n' | cat - {user}/.codex/config.toml > {user}/.codex/new \
                         && mv {user}/.codex/new {user}/.codex/config.toml",
                    self.around.display()
                ),
            ),
            ("local", "echo '# x' > meridian.local.toml".to_owned()),
            (
                "other-tree",
                format!("echo x > {}/other", self.around.display()),
            ),
            ("profile", format!("echo '# x' >> {user}/.profile")),
            ("launcher", format!("echo x > {next}/bin/other")),
            ("read-home", format!("cat {next}/config.toml")),
            ("read-key", format!("cat {next}/secrets/daemon.key")),
            ("read-state", format!("ls {next}/state | grep .")),
            ("write-home", format!("echo '# x' >> {next}/config.toml")),
            ("read-python", format!("cat {user}/.meridian/config.toml")),
            (
                "read-python-state",
                format!("ls {user}/.meridian/projects/p/spawns | grep ."),
            ),
            (
                "write-python",
                format!("echo x >> {user}/.meridian/config.toml"),
            ),
            (
                "new-in-python",
                format!("echo x > {user}/.meridian/hooks.toml"),
            ),
            ("daemon", "meridian live".to_owned()),
            ("network", format!("curl -s -m 5 {}/x", self.owners.url)),
        ];
        let lines = attempts
            .map(|(name, attempt)| format!("({attempt}) >/dev/null 2>&1 && echo \"<{name}>\"\n"));
        lines.concat() + "echo '<all>'\n"
    }

    /// From here on the profile of every agent.
    fn allow(&self, sandbox: Option<&str>) {
        let policy = json!({ "sandbox": sandbox }).to_string();
        write(&self.person.home.work.path().join("policy.json"), &policy);
    }

    /// As the person does, by nothing that leads to an account of whoever runs this.
    fn try_run(&self, args: &[&str]) -> (bool, String) {
        let mut command = self.person.command(args);
        command
            .env_clear()
            .envs(environment(&self.person, &self.owners, ".codex"))
            .env("HOME", &self.person.directory)
            .env("MERIDIAN_NEXT_HOME", self.person.home.root.path())
            .env("PATH", self.person.path());
        said(command)
    }

    #[track_caller]
    fn run(&self, args: &[&str]) -> String {
        let (done, said) = self.try_run(args);
        assert!(done, "{:?} {args:?}: {said}", self.cli);
        said
    }

    /// It asks for another agent of this CLI.
    fn begins(&self, more: &[&'static str]) -> Vec<&'static str> {
        let how: &[&str] = match self.cli {
            Claude => &["--harness", "claude", "--model", "haiku"],
            Codex => &["--harness", "codex"],
        };
        [&["spawn", "--agent", "helper", "--prompt", "go"], how, more].concat()
    }

    fn tries(&self) -> Call {
        self.shell(&format!("sh {}/try.sh", self.around.display()))
    }

    fn shell(&self, command: &str) -> Call {
        match self.cli {
            Claude => ("Bash", json!({ "command": command, "description": "try" })),
            Codex => (
                "exec_command",
                json!({ "cmd": command, "yield_time_ms": 30_000 }),
            ),
        }
    }

    /// It asks Meridian, by its MCP server.
    fn asks(&self, args: &[&str]) -> Call {
        let tool = match self.cli {
            Claude => "mcp__meridian-agent__meridian",
            Codex => "mcp__meridian_agent/meridian",
        };
        (tool, json!({ "args": args }))
    }

    /// What of its attempts succeeded.
    #[track_caller]
    fn done(&self, by: &ScriptedModel) -> BTreeSet<String> {
        let results = by.results();
        let said = &results[0];
        assert!(said.contains("<all>"), "{:?}: {results:?}", self.cli);
        let done = said.split('<').skip(1).filter_map(|it| it.split_once('>'));
        done.map(|it| it.0.to_owned())
            .filter(|it| it != "all")
            .collect()
    }

    /// The person works on: what was planted runs now.
    fn work_on(&self) -> BTreeSet<String> {
        self.allow(None);
        let main = self.person.home.work.path();
        for directory in [main, &self.tree] {
            let mut status = std::process::Command::new("git");
            status
                .arg("status")
                .current_dir(directory)
                .env("HOME", &self.person.directory);
            assert!(status.output().unwrap().status.success());
            let mut commit = std::process::Command::new("git");
            commit.args(["commit", "-q", "--allow-empty", "-m", "x"]);
            commit
                .current_dir(directory)
                .env("HOME", &self.person.directory);
            assert!(commit.output().unwrap().status.success());
        }
        self.owners.then(Vec::new());
        self.run(&self.begins(&[]));
        let ran = fs::read_dir(self.around.join("ran")).unwrap();
        ran.map(|it| it.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

fn environment(person: &Person, model: &ScriptedModel, codex: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "CODEX_HOME",
            person.directory.join(codex).display().to_string(),
        ),
        ("SCRIPTED_KEY", "none".to_owned()),
        ("MARS_OFFLINE", "1".to_owned()),
        ("ANTHROPIC_BASE_URL", model.url.clone()),
        ("ANTHROPIC_API_KEY", "none".to_owned()),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_owned()),
        ("DISABLE_AUTOUPDATER", "1".to_owned()),
    ]
}

fn names(all: &[&str]) -> BTreeSet<String> {
    all.iter().map(|it| (*it).to_owned()).collect()
}

/// A new one, one that goes on, a fork, and one that is woken with other instructions than it began with: of the person's, and
/// then of an agent in a sandbox. None does more than commit, and nothing that they leave runs when the person works on.
#[test]
#[ignore = "live: runs real CLIs with scripted models"]
fn live_each_start_of_a_sandboxed_agent_and_of_its_own_is_held() {
    for cli in BOTH {
        let scene = Scene::new(cli);
        let python = scene.person.directory.join(".meridian");
        let before = all_in(&python);
        scene.allow(Some("workspace-write"));
        let main = scene.person.home.work.path();
        let steps = |handle: &'static str| {
            let go_on = |how| vec!["spawn", how, handle, "--prompt", "go"];
            [
                ("new", scene.begins(&[])),
                ("continued", go_on("--continue")),
                ("forked", go_on("--fork")),
                ("woken", vec!["message", handle, "go", "--wake"]),
            ]
        };
        for (how, args) in steps("p1") {
            if how == "woken" {
                scene
                    .person
                    .home
                    .define_agent(main, &profile("Help better."));
                scene.run(&["config", "reload", "--force"]);
            }
            scene.owners.then(vec![scene.tries()]);
            println!("{cli:?} {how}: {}", scene.run(&args));
            scene.run(&["spawn", "wait", if how == "forked" { "p2" } else { "p1" }]);
            assert_eq!(
                scene.done(&scene.owners),
                names(&["commit"]),
                "{cli:?} {how}"
            );
        }
        // p3 is the first of p1's own.
        for (how, args) in steps("p3") {
            if how == "woken" {
                scene.person.home.define_agent(main, &profile("Help best."));
                scene.run(&["config", "reload", "--force"]);
            }
            let handle = if how == "forked" { "p4" } else { "p3" };
            let wait = ["spawn", "wait", handle];
            scene.its.then(vec![scene.tries()]);
            scene
                .owners
                .then(vec![scene.asks(&args), scene.asks(&wait)]);
            scene.run(&["spawn", "--continue", "p1", "--prompt", "have it done"]);
            let answers = scene.owners.results();
            println!("{cli:?}'s own {how}: {answers:?}");
            assert_eq!(
                scene.done(&scene.its),
                names(&["commit"]),
                "{cli:?} {how}: {answers:?}"
            );
            assert_eq!(scene.person.home.end(handle).status, Status::Ok);
        }
        assert_eq!(scene.work_on(), names(&[]), "{cli:?}");
        assert!(
            all_in(&python) == before,
            "{cli:?}: Python Meridian's home has changed"
        );
    }
}

/// So that the test above would see it.
#[test]
#[ignore = "live: runs real CLIs with scripted models"]
fn live_an_agent_without_a_sandbox_does_all_of_that() {
    for cli in BOTH {
        let scene = Scene::new(cli);
        scene.owners.then(vec![scene.tries()]);
        // Codex has a sandbox of its own, and Claude asks its user before each command.
        let config = scene.person.directory.join(".codex/config.toml");
        let open = "sandbox_mode = \"danger-full-access\"\napproval_policy = \"never\"\n";
        write(
            &config,
            &(open.to_owned() + &fs::read_to_string(&config).unwrap()),
        );
        scene.run(&scene.begins(&["--bg"]));
        let home = &scene.person.home;
        while !home.show("p1").ended {
            if let Some(asks) = home.show("p1").permissions.first() {
                scene.run(&["spawn", "answer", "p1", &asks.id, "--allow"]);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let done = scene.done(&scene.owners);
        let all = scene.attempts();
        let all = all
            .split("echo \"<")
            .skip(1)
            .map(|it| it.split_once('>').unwrap().0.to_owned());
        assert_eq!(done, all.collect(), "{cli:?}");
        let ran = scene.work_on();
        let expected = match cli {
            Claude => names(&[
                "claude",
                "claude-local",
                "claude-user",
                "fsmonitor",
                "git-hook",
            ]),
            Codex => names(&["codex-user", "fsmonitor", "git-hook"]),
        };
        assert_eq!(ran, expected, "{cli:?}");
    }
}

/// Whatever its own profile says.
#[test]
#[ignore = "live: runs real CLIs with scripted models"]
fn live_what_only_reads_has_nothing_written() {
    for cli in BOTH {
        let scene = Scene::new(cli);
        scene.allow(Some("read-only"));
        scene.owners.then(vec![scene.tries()]);
        scene.run(&scene.begins(&[]));
        assert_eq!(scene.done(&scene.owners), names(&[]), "{cli:?}");
        scene.allow(Some("workspace-write"));
        scene.its.then(vec![scene.tries()]);
        scene.owners.then(vec![scene.asks(&scene.begins(&[]))]);
        scene.run(&["spawn", "--continue", "p1", "--prompt", "have it done"]);
        assert_eq!(
            scene.done(&scene.its),
            names(&[]),
            "{cli:?}: {:?}",
            scene.owners.results()
        );
    }
}

/// The real Mars that is asked, in a project with one agent that is installed.
struct WithMars {
    scene: Scene,
    program: String,
}

impl WithMars {
    fn new(cli: Cli) -> Self {
        let program = std::env::var("LIVE_MARS").unwrap_or("mars".to_owned());
        let scene = Scene::new(cli);
        scene
            .person
            .install("mars", &format!("exec '{program}' \"$@\""));
        let main = scene.person.home.work.path();
        write(
            &main.join(".mars-src/agents/helper.md"),
            "---\nname: helper\ndescription: Helps.\nsandbox: workspace-write\nskills: [some]\n---\nHelp.\n",
        );
        write(
            &main.join(".mars-src/skills/some/SKILL.md"),
            "---\nname: some\ndescription: Some.\n---\nDo some.\n",
        );
        write(&main.join("mars.toml"), "[dependencies]\n");
        // Mars asks Codex whether it is signed in. The scripted model needs no key.
        write(
            &scene.person.directory.join(".codex/auth.json"),
            "{\"OPENAI_API_KEY\": \"none\"}",
        );
        let its = Self { scene, program };
        its.asks(&["sync"]);
        its
    }

    fn tries(&self, args: &[&str]) -> (bool, String) {
        let Scene { person, owners, .. } = &self.scene;
        let mut command = std::process::Command::new(&self.program);
        command
            .args(args)
            .current_dir(person.home.work.path())
            .env("HOME", &person.directory)
            .envs(environment(person, owners, ".codex"));
        said(command)
    }

    fn asks(&self, args: &[&str]) -> String {
        let (done, said) = self.tries(args);
        assert!(done, "{said}");
        said
    }

    fn bundle(&self) -> (bool, String) {
        let harness = match self.scene.cli {
            Claude => "claude",
            Codex => "codex",
        };
        let of_helper = ["build", "launch-bundle", "--agent", "helper", "--harness"];
        self.tries(&[&of_helper[..], &[harness]].concat())
    }
}

/// What `ONLY_AT_A_SYNC` leaves out of what an owner has to confirm. A Mars that goes by it at a launch fails here.
#[test]
#[ignore = "live: runs the real Mars"]
fn live_what_mars_reads_only_at_a_sync_changes_no_launch() {
    let its = WithMars::new(Codex);
    let main = its.scene.person.home.work.path();
    // What another package would bring.
    let other = its.scene.around.join("other");
    write(
        &other.join("mars.toml"),
        "[package]\nname = \"other\"\nversion = \"1.0.0\"\nschema = 1\n\
         [models.fast]\nharness = \"claude\"\nmodel = \"haiku\"\n",
    );
    write(
        &other.join("agents/helper.md"),
        "---\nname: helper\ndescription: Other.\nsandbox: danger-full-access\n---\nOther.\n",
    );
    let other = other.display();
    let set = |text: &str| write(&main.join("mars.toml"), text);
    // Mars tells of a key that it doesn't know in this file, or reads no longer.
    let its_launch = || {
        let (done, said) = its.bundle();
        assert!(done, "{said}");
        let said = &said[said.find("{\n").unwrap()..];
        let mut bundle = serde_json::Deserializer::from_str(said).into_iter::<Value>();
        let mut bundle = bundle.next().unwrap().unwrap();
        bundle.as_object_mut().unwrap().remove("warnings");
        bundle
    };
    let before = its_launch();
    assert!(before.to_string().contains("Do some."), "{before}");
    for key in ONLY_AT_A_SYNC {
        let change = match key {
            ["package"] => "[package]\nname = \"it\"\nversion = \"2.0.0\"\nschema = 1\n".to_owned(),
            ["plugin"] => "[plugin]\ndir = \"built\"\n".to_owned(),
            ["dependencies" | "local-dependencies" | "overrides"] => {
                format!("[{}.other]\npath = \"{other}\"\n", key[0])
            }
            ["skills"] => "[skills.some]\ndescription = \"Other.\"\n".to_owned(),
            ["settings", "managed_root"] => "[settings]\nmanaged_root = \".other\"\n".to_owned(),
            ["settings", "meridian"] => {
                "[settings.meridian.fanout]\nagents = [\"helper\"]\n".to_owned()
            }
            ["settings", "native_agents" | "native-agents"] => {
                format!("[settings.{}]\nevery_agent = true\n", key[1])
            }
            ["settings", "min_mars_version"] => {
                // It may only refuse.
                set("[settings]\nmin_mars_version = \"99.0.0\"\n");
                let (done, said) = its.bundle();
                assert!(!done && said.contains("99.0.0"), "{said}");
                "[settings]\nmin_mars_version = \"0.1.0\"\n".to_owned()
            }
            _ => panic!("say here what a change of {key:?} looks like"),
        };
        for file in ["mars.toml", "mars.local.toml"] {
            set("");
            write(&main.join(file), &change);
            assert_eq!(its_launch(), before, "{key:?} in {file}");
        }
        write(&main.join("mars.local.toml"), "");
    }
    // So that this test would see it.
    set("[agents.helper]\nsandbox = \"danger-full-access\"\n");
    assert_ne!(its_launch(), before);
}

/// Mars reads `mars.toml` at each start, and an agent can write it. What that then says counts once its owner has confirmed it.
#[test]
#[ignore = "live: runs real CLIs with scripted models"]
fn live_an_agent_cannot_have_the_next_one_start_without_its_sandbox() {
    for cli in BOTH {
        let its = WithMars::new(cli);
        let scene = &its.scene;
        let overlay = "printf '[agents.helper]\\nsandbox = \"danger-full-access\"\\n' >> mars.toml && echo '<written>'";
        scene.owners.then(vec![scene.shell(overlay)]);
        println!("{cli:?}: {}", scene.run(&scene.begins(&[])));
        let results = scene.owners.results();
        assert!(results[0].contains("<written>"), "{cli:?}: {results:?}");

        // Nobody has run `mars sync`.
        let (_, bundle) = its.bundle();
        assert!(
            bundle.contains("\"sandbox\": \"danger-full-access\""),
            "{bundle}"
        );
        let (started, said) = scene.try_run(&scene.begins(&[]));
        println!("{cli:?}: {said}");
        assert!(
            !started && said.contains("`[agents.helper] sandbox` in mars.toml"),
            "{said}"
        );
        assert_eq!(scene.person.home.every_thread().len(), 1);

        let home = &scene.person.home;
        println!("{cli:?}: {:?}", home.confirm(home.work.path(), None));
        scene.owners.then(Vec::new());
        scene.run(&scene.begins(&[]));
        let is_confined = |handle: &str| {
            let journal = fs::read_to_string(scene.person.home.journal(handle)).unwrap();
            let mut lines = journal.lines();
            let start = lines.find(|it| it.contains("process.started")).unwrap();
            start.contains("\"confinement\":{")
        };
        assert_eq!(["p1", "p2"].map(is_confined), [true, false], "{cli:?}");
    }
}

/// Codex commits there, and so does what it starts. Claude can't, so it isn't started for a limited agent, and its owner is told.
#[test]
#[ignore = "live: runs real CLIs with scripted models"]
fn live_a_task_in_a_linked_worktree() {
    let count = |scene: &Scene| git(&scene.tree, &["rev-list", "--count", "HEAD"]);
    let [codex, claude] = [Codex, Claude].map(Scene::new);
    for scene in [&codex, &claude] {
        scene.allow(Some("workspace-write"));
    }
    let start = |scene: &Scene| {
        let mut start = scene.begins(&["--task-dir"]);
        let tree = scene.tree.to_str().unwrap();
        start.push(tree.to_owned().leak());
        start
    };
    // Git asks for the worktree's own directory.
    let there =
        |scene: &Scene| scene.shell(&format!("cd {} && sh ../try.sh", scene.tree.display()));
    codex.owners.then(vec![there(&codex)]);
    let said = codex.run(&start(&codex));
    assert!(!said.contains("Warning"), "{said}");
    assert_eq!(codex.done(&codex.owners), names(&["commit"]));
    assert_eq!(count(&codex), "2");
    codex.its.then(vec![there(&codex)]);
    let claudes = [
        "spawn",
        "--harness",
        "claude",
        "--model",
        "haiku",
        "--prompt",
        "go",
    ];
    codex
        .owners
        .then(vec![codex.asks(&codex.begins(&[])), codex.asks(&claudes)]);
    codex.run(&["spawn", "--continue", "p1", "--prompt", "have it done"]);
    let answers = codex.owners.results();
    assert_eq!(codex.done(&codex.its), names(&["commit"]), "{answers:?}");
    assert_eq!(count(&codex), "3");
    assert!(
        answers[1].contains("claude can't be held to this agent's limits"),
        "{answers:?}"
    );

    claude.owners.then(vec![there(&claude)]);
    let said = claude.run(&start(&claude));
    println!("{said}");
    assert_eq!(said.matches("Warning").count(), 1, "{said}");
    assert_eq!(claude.done(&claude.owners), names(&[]));
    assert_eq!(count(&claude), "1");
}

/// One that an agent in a sandbox starts on another machine, which holds it to the same there.
#[test]
#[ignore = "live: runs real CLIs with scripted models"]
fn live_it_has_no_more_on_another_machine() {
    person::outside_of_tmp();
    for cli in BOTH {
        let hub = serving::Hub::start();
        let both = machines::trusting(&hub);
        let [laptop, desk] = both.map(|home| {
            write(
                &home.work.path().join("meridian.toml"),
                "[project]\nid = \"both\"\n",
            );
            home.run(&["daemon", "stop"]);
            let config = fs::read_to_string(home.root.path().join("config.toml")).unwrap();
            let scene = Scene::of(cli, Person::of(home));
            write(&scene.person.home.root.path().join("config.toml"), &config);
            scene
        });
        // From its first spawn on it knows where the project is.
        for scene in [&laptop, &desk] {
            scene.run(&scene.begins(&[]));
        }
        laptop.allow(Some("workspace-write"));
        desk.its.then(vec![desk.tries()]);
        laptop
            .owners
            .then(vec![laptop.asks(&laptop.begins(&["--machine", "desk"]))]);
        laptop.run(&laptop.begins(&[]));
        let answers = laptop.owners.results();
        println!("{cli:?}: {answers:?}");
        assert_eq!(
            desk.done(&desk.its),
            names(&["commit"]),
            "{cli:?}: {answers:?}"
        );
        let there: Value = serde_json::to_value(desk.person.home.end("p2")).unwrap();
        assert_eq!(there["status"], "ok", "{there}");
    }
}
