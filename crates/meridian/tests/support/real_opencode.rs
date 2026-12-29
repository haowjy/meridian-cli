//! A real OpenCode with a scripted model, in a home of the test's own: it needs no sign-in and costs nothing.

use crate::home::{self, Home};
use crate::scripted_model::{Call, ScriptedModel};
use crate::window::Window;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

#[track_caller]
pub fn wait_for(what: &str, is_so: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < home::LIMIT, "waited for: {what}");
        sleep(Duration::from_millis(50));
    }
}

pub fn shell(command: &str) -> Call {
    ("shell", json!({ "command": command, "description": "try" }))
}

pub struct Scene {
    pub home: Home,
    pub person: PathBuf,
    pub model: ScriptedModel,
}

impl Scene {
    /// `settings`: more of them for its OpenCode.
    pub fn new(settings: Value) -> Self {
        let home = Home::new();
        let person = home.work.path().join("person");
        let model = ScriptedModel::new(Vec::new());
        let limit = json!({ "context": 100_000, "output": 4_096 });
        let provider = json!({
            "npm": "@ai-sdk/openai-compatible",
            "models": { "m": { "name": "m", "tool_call": true, "limit": limit } },
            "options": { "baseURL": format!("{}/v1", model.url), "apiKey": "none" },
        });
        let mut config =
            json!({ "model": "fake/m", "autoupdate": false, "provider": { "fake": provider } });
        for (name, value) in settings.as_object().unwrap() {
            config[name] = value.clone();
        }
        let place = person.join(".config/opencode");
        fs::create_dir_all(&place).unwrap();
        fs::write(place.join("opencode.json"), config.to_string()).unwrap();
        Self {
            home,
            person,
            model,
        }
    }

    /// Nothing of the person who runs this may lead to an account or to their sessions.
    pub fn alone(&self, mut command: Command) -> Command {
        let path = command.get_envs().find(|it| it.0 == "PATH").unwrap();
        let path = path.1.unwrap().to_owned();
        command
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.person);
        command
    }

    pub fn meridian(&self, args: &[&str]) -> Command {
        let mut command = self.alone(self.home.command(args));
        command.env("MERIDIAN_NEXT_HOME", self.home.root.path());
        command
    }

    pub fn run(&self, args: &[&str]) -> String {
        let mut command = self.meridian(args);
        let output = command.output().unwrap();
        let problem = home::text(&output.stderr);
        assert!(output.status.success(), "{args:?}: {problem}");
        home::text(&output.stdout)
    }

    /// A chat with its window. Those of the person's own commands run in the same directory.
    pub fn chat(&self, args: &[&str]) -> Window {
        let args = [&["chat"], args].concat();
        let window = Window::open(self.person.join("tmux"), &self.meridian(&args));
        window.sees("m fake");
        window
    }
}
