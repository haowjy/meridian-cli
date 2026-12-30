//! `attach --tui` in each real CLI: a spawn's conversation goes on in the CLI's own screen, then as a spawn again, and then in
//! the CLI without Meridian. Each screen is in a tmux of the test's own. The CLIs are real and their model isn't, so it needs
//! no sign-in and costs nothing. After an update of a CLI, run:
//! `cargo test --locked -p meridian --test live_attach_tui -- --ignored --nocapture --test-threads 1`

#![cfg(unix)]

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/real_clis.rs"]
mod real_clis;
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;
#[path = "support/window.rs"]
mod window;

use home::Home;
use meridian::wire::Status;
use real_clis::{AGY, CLAUDE, CODEX, Cli, OPENCODE, PI};
use scripted_model::ScriptedModel;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};
use window::Window;

struct Scene<'a> {
    cli: &'a Cli,
    home: Home,
    work: PathBuf,
    person: PathBuf,
    model: ScriptedModel,
}

impl<'a> Scene<'a> {
    fn new(cli: &'a Cli) -> Self {
        let home = Home::new();
        let work = home.work.path().canonicalize().unwrap();
        let init = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&work)
            .output();
        assert!(init.unwrap().status.success());
        let person = home.root.path().canonicalize().unwrap().join("person");
        let model = ScriptedModel::new(Vec::new());
        let mut files = (cli.settings)(&model.url);
        // What a person has answered long ago.
        match cli.name {
            "claude" => {
                let answered = json!({
                    "hasCompletedOnboarding": true, "theme": "dark",
                    "customApiKeyResponses": { "approved": ["none"] },
                    "projects": { work.to_str().unwrap(): { "hasTrustDialogAccepted": true } },
                });
                files.push((".claude.json", answered.to_string()));
            }
            "codex" => {
                let trusts = format!(
                    "\n[projects.{}]\ntrust_level = \"trusted\"\n\
                    [notice.model_migrations]\n\"gpt-5.6-luna\" = \"gpt-6-luna\"\n",
                    json!(work)
                );
                files[0].1.push_str(&trusts);
            }
            "agy" => {
                let mut settings: Value = serde_json::from_str(&files[0].1).unwrap();
                settings["trustedWorkspaces"] = json!([work]);
                files[0].1 = settings.to_string();
                let answered =
                    json!({ "consumerOnboardingComplete": true, "onboardingComplete": true });
                let file = ".gemini/antigravity-cli/cache/onboarding.json";
                files.push((file, answered.to_string()));
            }
            _ => {}
        }
        for (file, text) in files {
            let file = person.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self {
            cli,
            home,
            work,
            person,
            model,
        }
    }

    /// Nothing of the person who runs this may lead to an account or to their sessions.
    fn alone(&self, mut command: Command) -> Command {
        let path = command.get_envs().find(|it| it.0 == "PATH").unwrap();
        let path = path.1.unwrap().to_owned();
        let nowhere = "http://127.0.0.1:9";
        command
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.person)
            .env("SHELL", "/bin/sh")
            .env("MERIDIAN_NEXT_HOME", self.home.root.path())
            // `agy` finds a sign-in in the system's keyring, whatever its home is.
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nowhere")
            .env("HTTPS_PROXY", nowhere)
            .env("NO_PROXY", "127.0.0.1");
        for (name, value) in self.cli.env {
            let value = value.replace("URL", &self.model.url);
            command.env(name, value.replace("~", self.person.to_str().unwrap()));
        }
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.alone(self.home.command(args)).output().unwrap();
        let problem = home::text(&output.stderr);
        assert!(output.status.success(), "{args:?}: {problem}");
        home::text(&output.stdout)
    }

    fn open(&self, command: Command) -> Window {
        Window::open(self.home.root.path().join("tmux"), &self.alone(command))
    }

    /// Until the model has been asked something with these words in it, which is returned.
    #[track_caller]
    fn asked(&self, words: &str, screen: impl Fn() -> String) -> String {
        let start = Instant::now();
        loop {
            let asked = self.model.asked();
            let asked = asked.iter().rev().map(Value::to_string);
            if let Some(found) = asked.into_iter().find(|it| it.contains(words)) {
                return found;
            }
            let screen = screen();
            assert!(start.elapsed() < home::LIMIT, "no {words:?}:\n{screen}");
            sleep(Duration::from_millis(50));
        }
    }
}

fn a_spawn_opens_in_its_own_screen(cli: &Cli) {
    let scene = Scene::new(cli);
    let Scene { home, model, .. } = &scene;
    let agent = "---\nsubagents: [other]\n---\nYou are Heron-58.";
    home.define_agent(&scene.work, agent);
    let mut begin = vec!["spawn", "--bg", "--agent", "probe", "--harness", cli.name];
    begin.extend(cli.model.iter().flat_map(|it| ["--model", it]));
    begin.extend(["--prompt", "the first question 4711"]);
    scene.run(&begin);
    let spawn = home.end("p1");
    assert_eq!(spawn.status, Status::Ok, "{spawn:?}");
    let id = spawn.native_id.unwrap();
    let before = fs::read(home.journal("p1")).unwrap();

    let start = Instant::now();
    let window = scene.open(home.command(&["attach", "--tui", "p1"]));
    window.sees("4711");
    println!("[LIVE] {} opened in {:?}", cli.name, start.elapsed());
    // Some draw the history before they take a key.
    sleep(Duration::from_secs(3));
    let agent = "meridian spawn --bg --harness fake --prompt hello";
    model.then(vec![(cli.shell)(agent)]);
    window.enter("the second question 4712");
    let asked = scene.asked("4712", || window.screen());
    assert!(asked.contains("4711"), "the TUI began another conversation");
    // `agy` also reads those that the spawn had: a conversation remembers where its instructions are.
    let texts = if cli.name == "agy" { 2 } else { 1 };
    assert_eq!(asked.matches("You are Heron-58.").count(), texts);
    // What its agent starts is the spawn's, and reports to it there.
    let start = Instant::now();
    while !home.journal("p2").exists() {
        assert!(start.elapsed() < home::LIMIT, "{}", window.screen());
        sleep(Duration::from_millis(50));
    }
    assert_eq!(home.end("p2").parent.as_deref(), Some("p1"));
    scene.asked("echo: hello", || window.screen());
    sleep(Duration::from_secs(2));
    scene.run(&["message", "p1", "words from outside 4713"]);
    scene.asked("4713", || window.screen());
    assert_eq!(home.show("p1").report.trim(), "done");
    sleep(Duration::from_secs(2));
    assert!(fs::read(home.journal("p1")).unwrap().starts_with(&before));

    // What the person begins there carries the spawn's work on, and the CLI alone says that they do.
    window.enter(match cli.name {
        "claude" | "agy" => "/clear",
        _ => "/new",
    });
    sleep(Duration::from_secs(3));
    window.enter("a question of its own 4715");
    let asked = scene.asked("4715", || window.screen());
    assert!(!asked.contains("4711"), "it goes on in the spawn's");
    let start = Instant::now();
    while home.show("c1").moved_from.as_deref() != Some("p1") {
        assert!(start.elapsed() < home::LIMIT, "{:?}", home.show("c1"));
        sleep(Duration::from_millis(50));
    }
    println!("[LIVE] {} says that a conversation begins", cli.name);
    window.close();
    let start = Instant::now();
    let record = || fs::read_to_string(home.journal("c1")).unwrap();
    while !record().contains("process.ended") {
        assert!(start.elapsed() < home::LIMIT, "the TUI outlived its window");
        sleep(Duration::from_millis(50));
    }

    model.then(Vec::new());
    let report = scene.run(&["spawn", "--continue", "p1", "--prompt", "the third 4714"]);
    assert!(report.contains("done"), "{report}");
    let asked = scene.asked("4714", String::new);
    for words in ["4711", "4712", "4713"] {
        assert!(
            asked.contains(words),
            "{words} isn't in what the spawn sent"
        );
    }

    let bare: &[&str] = match cli.name {
        "codex" => &["resume"],
        "agy" => &["--conversation"],
        "claude" => &["--resume"],
        // Else it would start the service that all of a person's OpenCode windows share.
        "opencode" => &["--standalone", "--session"],
        _ => &["--session"],
    };
    let window = scene.open(home.command_of(cli.name, &[bare, &[&id]].concat()));
    window.sees("4714");
    println!(
        "[LIVE] {} goes on as a spawn and without Meridian",
        cli.name
    );
}

#[test]
#[ignore = "live: runs a real Claude with a scripted model"]
fn live_attach_tui_of_claude() {
    a_spawn_opens_in_its_own_screen(&CLAUDE);
}

#[test]
#[ignore = "live: runs a real Codex with a scripted model"]
fn live_attach_tui_of_codex() {
    a_spawn_opens_in_its_own_screen(&CODEX);
}

#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_attach_tui_of_opencode() {
    a_spawn_opens_in_its_own_screen(&OPENCODE);
}

#[test]
#[ignore = "live: runs a real Pi with a scripted model"]
fn live_attach_tui_of_pi() {
    a_spawn_opens_in_its_own_screen(&PI);
}

#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_attach_tui_of_agy() {
    a_spawn_opens_in_its_own_screen(&AGY);
}
