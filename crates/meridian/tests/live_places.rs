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
use std::path::Path;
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

fn a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(cli: &Cli) {
    let home = Home::new();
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

    let run = |args: &[&str]| {
        let mut command = home.command(args);
        // Nothing of the person who runs this may lead to an account.
        let path = command.get_envs().find(|it| it.0 == "PATH").unwrap();
        let path = path.1.unwrap().to_owned();
        command.env_clear().env("PATH", path).env("HOME", &person);
        command.env("MERIDIAN_NEXT_HOME", home.root.path());
        for (name, value) in cli.env {
            let value = value.replace("URL", &model.url);
            command.env(name, value.replace("~", person.to_str().unwrap()));
        }
        let output = command.current_dir(&main).output().unwrap();
        let problem = home::text(&output.stderr);
        assert!(output.status.success(), "{}: {problem}", cli.name);
        home::text(&output.stdout)
    };
    let ends = |handle: &str, how: &str| {
        let state = home.end(handle);
        assert_eq!(state.status, Status::Ok, "{} {how}: {state:?}", cli.name);
        assert_eq!(state.cwd.as_ref(), Some(&main), "{} {how}", cli.name);
        assert_eq!(state.task_dir.as_ref(), Some(&tree), "{} {how}", cli.name);
        let requests: Vec<_> = model.asked().iter().map(Value::to_string).collect();
        let asked = requests.last().expect("a request with tools");
        let told = format!("Your task directory is {}", tree.display());
        assert_eq!(
            asked.matches(&told).count(),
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
    let mut begin = vec![
        "spawn",
        "--bg",
        "--harness",
        cli.name,
        "--task-dir",
        "../tree",
    ];
    begin.extend(cli.model.iter().flat_map(|it| ["--model", it]));
    let first = run(&[&begin[..], &["--prompt", "go"]].concat());
    ends(&first, "new");
    let own = home.end("p2");
    assert_eq!(own.parent, Some(first.clone()), "{:?}", model.results());
    assert_eq!(own.task_dir.as_ref(), Some(&tree));

    for how in ["--continue", "--fork"] {
        model.then(vec![(cli.shell)("pwd")]);
        let handle = run(&["spawn", "--bg", how, &first, "--prompt", "go on"]);
        ends(&handle, how);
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

#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_places_of_claude() {
    a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(&Cli {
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
    });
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
                 base_url = \"{url}/v1\"\nwire_api = \"responses\"\nenv_key = \"SCRIPTED_KEY\"\n"
            );
            vec![(".codex/config.toml", config)]
        },
        env: &[("SCRIPTED_KEY", "none")],
    });
}

#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_places_of_agy() {
    a_cli_starts_in_the_project_and_its_agent_knows_where_it_works(&Cli {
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
            vec![(file, settings.to_string())]
        },
        env: &[
            ("GEMINI_API_KEY", "none"),
            ("GOOGLE_GEMINI_BASE_URL", "URL"),
            ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
        ],
    });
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
