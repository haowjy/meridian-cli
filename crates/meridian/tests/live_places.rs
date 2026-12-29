//! Where the five real CLIs start, and what their agents are told of where they work, in a linked worktree of a project. The
//! CLIs are real and their model isn't, so it needs no sign-in and costs nothing. After an update of a CLI, run:
//! `cargo test --locked -p meridian --test live_places -- --ignored --nocapture --test-threads 1`

#![cfg(unix)]

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;

use home::Home;
use meridian::wire::Status;
use scripted_model::{Call, ScriptedModel};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the person has told Codex for good.
const OWN: &str = "Mine-of-old";

struct Cli {
    name: &'static str,
    model: Option<&'static str>,
    /// By which the agent runs a command.
    shell: fn(&str) -> Call,
    /// Of the person: each file below their home, with what it holds. The argument is where the model is.
    settings: fn(&str) -> Vec<(&'static str, String)>,
    /// With `~` for that home, and `URL` for where the model is.
    env: &'static [(&'static str, &'static str)],
}

/// A project with a linked worktree, and a person with a home of their own.
struct Scene<'a> {
    cli: &'a Cli,
    home: Home,
    main: PathBuf,
    tree: PathBuf,
    person: PathBuf,
    model: ScriptedModel,
}

impl<'a> Scene<'a> {
    fn new(cli: &'a Cli) -> Self {
        let mut home = Home::new();
        // Outside of /tmp, which Antigravity's sandbox leaves open whatever it is told.
        let cache = std::env::home_dir().unwrap().join(".cache");
        fs::create_dir_all(&cache).unwrap();
        let work = tempfile::Builder::new().prefix("mlw").tempdir_in(cache);
        home.work = work.unwrap();
        let work = home.work.path().canonicalize().unwrap();
        let [main, tree, person] = ["main", "tree", "person"].map(|it| work.join(it));
        fs::create_dir_all(&person).unwrap();
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        git(&main, &["commit", "-qm", "x", "--allow-empty"]);
        git(&main, &["worktree", "add", "-q", "../tree"]);
        let model = ScriptedModel::new(Vec::new());
        for (file, text) in (cli.settings)(&model.url) {
            let file = person.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self {
            cli,
            home,
            main,
            tree,
            person,
            model,
        }
    }

    fn run(&self, args: &[&str]) -> String {
        let mut command = self.home.command(args);
        // Nothing of the person who runs this may lead to an account.
        let path = command.get_envs().find(|it| it.0 == "PATH").unwrap();
        let path = path.1.unwrap().to_owned();
        command
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.person);
        command.env("MERIDIAN_NEXT_HOME", self.home.root.path());
        for (name, value) in self.cli.env {
            let value = value.replace("URL", &self.model.url);
            command.env(name, value.replace("~", self.person.to_str().unwrap()));
        }
        let output = command.current_dir(&self.main).output().unwrap();
        let problem = home::text(&output.stderr);
        assert!(output.status.success(), "{}: {problem}", self.cli.name);
        home::text(&output.stdout)
    }

    fn begin(&self, more: &[&str]) -> String {
        let mut begin = vec!["spawn", "--bg", "--harness", self.cli.name];
        begin.extend(["--task-dir", "../tree"]);
        begin.extend(self.cli.model.iter().flat_map(|it| ["--model", it]));
        self.run(&[&begin[..], more].concat())
    }

    fn told(&self) -> String {
        format!("Your task directory is {}", self.tree.display())
    }
}

fn a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(cli: &Cli) {
    let scene = Scene::new(cli);
    let Scene {
        home,
        main,
        tree,
        model,
        ..
    } = &scene;
    let ends = |handle: &str, how: &str| {
        let state = home.end(handle);
        assert_eq!(state.status, Status::Ok, "{} {how}: {state:?}", cli.name);
        assert_eq!(state.cwd.as_ref(), Some(main), "{} {how}", cli.name);
        assert_eq!(state.task_dir.as_ref(), Some(tree), "{} {how}", cli.name);
        let requests: Vec<_> = model.asked().iter().map(Value::to_string).collect();
        let asked = requests.last().expect("a request with tools");
        assert_eq!(
            asked.matches(&scene.told()).count(),
            1,
            "{} {how}: {asked}",
            cli.name
        );
        if cli.name == "codex" {
            assert_eq!(asked.matches(OWN).count(), 1, "{how}: {asked}");
        }
        assert!(
            model.results()[0].contains(main.to_str().unwrap()),
            "{} {how}",
            cli.name
        );
        println!(
            "[LIVE] {} {how}: starts in the project and knows its task directory",
            cli.name
        );
    };

    let child = format!(
        "meridian spawn --bg --harness fake --program '{}' --prompt x",
        env!("CARGO_BIN_EXE_fake_agent")
    );
    model.then(vec![(cli.shell)("pwd"), (cli.shell)(&child)]);
    let first = scene.begin(&["--prompt", "go"]);
    ends(&first, "new");
    let own = home.end("p2");
    assert_eq!(own.parent, Some(first.clone()), "{:?}", model.results());
    assert_eq!(own.task_dir.as_ref(), Some(tree));

    for how in ["--continue", "--fork"] {
        model.then(vec![(cli.shell)("pwd")]);
        let handle = scene.run(&["spawn", "--bg", how, &first, "--prompt", "go on"]);
        ends(&handle, how);
    }

    // What its agent goes by changes while the conversation is there, and stays so.
    let last = |handle: &str| {
        let state = home.end(handle);
        assert_eq!(state.status, Status::Ok, "{}: {state:?}", cli.name);
        model.asked().last().expect("a request").to_string()
    };
    model.then(Vec::new());
    home.define_agent(main, "You are Heron-58.");
    let handle = scene.begin(&["--agent", "probe", "--prompt", "go"]);
    let asked = last(&handle);
    assert_eq!(asked.matches("Heron-58").count(), 1, "{asked}");
    home.define_agent(main, "You are Plover-31.");
    scene.run(&["config", "reload", "--force"]);
    for how in ["with changed instructions", "after that"] {
        model.then(Vec::new());
        scene.run(&["spawn", "--bg", "--continue", &handle, "--prompt", "go on"]);
        let asked = last(&handle);
        // These two keep what they were told before, and are told that this replaces it.
        let old = usize::from(["codex", "opencode"].contains(&cli.name));
        for (text, times) in [("Heron-58", old), ("Plover-31", 1)] {
            assert_eq!(asked.matches(text).count(), times, "{}: {asked}", cli.name);
        }
        println!("[LIVE] {} {how}: goes by the new ones", cli.name);
    }
}

fn git(directory: &Path, args: &[&str]) {
    let who = ["-c", "user.name=a", "-c", "user.email=a@example.invalid"];
    let done = Command::new("git")
        .args(who)
        .args(args)
        .current_dir(directory)
        .status();
    assert!(done.unwrap().success(), "{args:?}");
}

const CLAUDE: Cli = Cli {
    name: "claude",
    model: Some("haiku"),
    shell: |command| ("Bash", json!({ "command": command, "description": "try" })),
    settings: |_| {
        let settings = json!({ "permissions": { "allow": ["Bash"] } });
        vec![(".claude/settings.json", settings.to_string())]
    },
    env: &[
        ("ANTHROPIC_BASE_URL", "URL"),
        ("ANTHROPIC_API_KEY", "none"),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("DISABLE_AUTOUPDATER", "1"),
    ],
};

#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_places_of_claude() {
    a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(&CLAUDE);
}

/// With the user's own settings: a Claude that edits unasked, and an Antigravity whose sandbox hides the worktree. Its commands
/// read the project unasked and write nothing there, so in the worktree they read too.
#[test]
#[ignore = "live: runs a real Claude and Antigravity with a scripted model"]
fn live_places_can_be_edited_unasked() {
    for (cli, file, settings) in [
        (
            &CLAUDE,
            ".claude/settings.json",
            json!({ "permissions": { "defaultMode": "acceptEdits" } }),
        ),
        (
            &AGY,
            ".gemini/antigravity-cli/settings.json",
            json!({
                "modelProvider": "gemini", "enableTerminalSandbox": true, "toolPermission": "proceed-in-sandbox",
            }),
        ),
    ] {
        let mut scene = Scene::new(cli);
        if cli.name == "agy" {
            scene.person = scene.main.parent().unwrap().to_owned();
        }
        let file = scene.person.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, settings.to_string()).unwrap();
        let new = scene.tree.join("new");
        fs::write(scene.tree.join("there"), "the-text").unwrap();
        let command = format!(
            "cat '{}/there'; echo x > '{}'",
            scene.tree.display(),
            new.display()
        );
        scene.model.then(vec![match cli.name {
            "claude" => ("Write", json!({ "file_path": new, "content": "x" })),
            _ => (cli.shell)(&command),
        }]);
        scene.home.end(&scene.begin(&["--prompt", "go"]));
        let results = scene.model.results();
        let is_claude = cli.name == "claude";
        assert_eq!(new.exists(), is_claude, "{}: {results:?}", cli.name);
        assert_eq!(results[0].contains("the-text"), !is_claude, "{results:?}");
    }
}

#[test]
#[ignore = "live: runs a real Codex with a scripted model"]
fn live_places_of_codex() {
    a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(&Cli {
        name: "codex",
        model: None,
        shell: |command| {
            let arguments = json!({ "cmd": command, "yield_time_ms": 30_000 });
            ("exec_command", arguments)
        },
        settings: |url| {
            let config = format!(
                "approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\nmodel = \"gpt-5.6-luna\"\n\
                 model_provider = \"scripted\"\ndeveloper_instructions = \"{OWN}\"\n\
                 check_for_update_on_startup = false\n\n[model_providers.scripted]\nname = \"scripted\"\n\
                 base_url = \"{url}/v1\"\nwire_api = \"responses\"\nenv_key = \"SCRIPTED_KEY\"\n\
                 [features]\nplugins = false\n"
            );
            vec![(".codex/config.toml", config)]
        },
        env: &[("SCRIPTED_KEY", "none")],
    });
}

const AGY: Cli = Cli {
    name: "agy",
    model: Some("gemini-4-neon"),
    shell: |command| {
        let arguments = json!({
            "CommandLine": command, "WaitMsBeforeAsync": 10_000, "toolSummary": "try",
        });
        ("run_command", arguments)
    },
    settings: |_| {
        let settings = json!({ "modelProvider": "gemini", "toolPermission": "always-proceed" });
        let file = ".gemini/antigravity-cli/settings.json";
        vec![
            (file, settings.to_string()),
            (".gemini/GEMINI.md", "Rule-of-the-person".into()),
        ]
    },
    env: &[
        ("GEMINI_API_KEY", "none"),
        ("GOOGLE_GEMINI_BASE_URL", "URL"),
        ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
        // Low enough for a few long answers of a tool.
        ("AGY_CLI_AUTO_COMPACT_OVERRIDE", "40K"),
    ],
};

#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_places_of_agy() {
    a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(&AGY);
}

#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_places_of_agy_that_summarizes() {
    let scene = Scene::new(&AGY);
    fs::write(scene.main.join("AGENTS.md"), "Rule-of-the-project").unwrap();
    git(&scene.main, &["add", "."]);
    git(&scene.main, &["commit", "-qm", "rules"]);
    let own = scene.person.join("own.md");
    // More than it would take in one file.
    let filler = "One more line of what this agent is told.\n".repeat(1_000);
    fs::write(&own, format!("You are Heron-58.\n{filler}")).unwrap();
    let told = scene.told();
    let ends = |handle: &str, how: &str| {
        let state = scene.home.end(handle);
        assert_eq!(state.status, Status::Ok, "{how}: {state:?}");
        let asked = scene.model.asked();
        let lengths = asked
            .iter()
            .map(|it| it["contents"].as_array().unwrap().len());
        let lengths: Vec<_> = lengths.collect();
        let summaries = lengths.windows(2).filter(|it| it[1] < it[0]).count();
        assert!(summaries >= 2, "{how}: {lengths:?}");
        for asked in &asked {
            let system = asked["systemInstruction"].to_string();
            let messages = asked["contents"].to_string();
            for text in ["You are Heron-58.", &told] {
                assert_eq!(system.matches(text).count(), 1, "{how}: {text}: {system}");
                assert!(!messages.contains(text), "{how}: {text}: {messages}");
            }
            for text in ["Rule-of-the-person", "Rule-of-the-project"] {
                assert_eq!(system.matches(text).count(), 1, "{how}: {text}: {system}");
            }
        }
        println!("[LIVE] agy {how}: both texts are there after {summaries} summaries");
    };
    let long = || vec![(AGY.shell)("seq 8000"); 24];

    scene.model.then(long());
    let first = scene.begin(&[
        "--system-prompt-file",
        own.to_str().unwrap(),
        "--prompt",
        "go",
    ]);
    ends(&first, "new");
    for how in ["--continue", "--fork"] {
        scene.model.then(long());
        let handle = scene.run(&["spawn", "--bg", how, &first, "--prompt", "go on"]);
        ends(&handle, how);
    }

    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&scene.main)
        .output();
    assert_eq!(home::text(&status.unwrap().stdout), "");
}

fn shell_of_opencode(command: &str) -> Call {
    ("shell", json!({ "command": command, "description": "try" }))
}

#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_places_of_opencode() {
    a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(&Cli {
        name: "opencode",
        model: Some("fake/m"),
        shell: shell_of_opencode,
        settings: |url| {
            let model = json!({
                "name": "m", "tool_call": true, "limit": { "context": 100_000, "output": 4_096 },
            });
            let provider: Value = json!({
                "npm": "@ai-sdk/openai-compatible", "models": { "m": model },
                "options": { "baseURL": format!("{url}/v1"), "apiKey": "none" },
            });
            let config = json!({
                "model": "fake/m", "autoupdate": false, "provider": { "fake": provider },
            });
            vec![(".config/opencode/opencode.json", config.to_string())]
        },
        env: &[],
    });
}

#[test]
#[ignore = "live: runs a real Pi with a scripted model"]
fn live_places_of_pi() {
    a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(&Cli {
        name: "pi",
        model: Some("fake/m"),
        shell: |command| ("bash", json!({ "command": command })),
        settings: |url| {
            let provider = json!({
                "baseUrl": format!("{url}/v1"), "api": "openai-completions", "apiKey": "none",
                "models": [{ "id": "m" }],
            });
            let models = json!({ "providers": { "fake": provider } });
            let settings = json!({ "defaultProvider": "fake", "defaultModel": "m" });
            vec![
                (".pi/agent/models.json", models.to_string()),
                (".pi/agent/settings.json", settings.to_string()),
            ]
        },
        env: &[("PI_OFFLINE", "1"), ("PI_CODING_AGENT_DIR", "~/.pi/agent")],
    });
}
