//! OpenCode's background service, which a bare `opencode` starts, runs on whatever a session was doing when its server
//! ended. Here a real one starts after a spawn of ours was cancelled, and must find nothing to do. OpenCode is real and its
//! model isn't, so it needs no sign-in and costs nothing. After an update of OpenCode, run:
//! `cargo test --locked -p meridian --test live_rerun -- --ignored --nocapture`

#![cfg(unix)]

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;

use home::Home;
use meridian::wire::Status;
use scripted_model::{Call, ScriptedModel};
use serde_json::json;
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// How long the service gets to run something on. It takes less than two seconds.
const SERVICE_LIMIT: Duration = Duration::from_secs(10);

/// Ours alone, by a home and a port of its own.
struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Scene {
    home: Home,
    person: PathBuf,
    model: ScriptedModel,
}

impl Scene {
    /// A spawn whose agent, or its subagent, is in a command.
    fn new(before: Vec<Call>) -> (Self, String) {
        let home = Home::new();
        let person = home.work.path().join("person");
        let began = person.join("began");
        let command = format!("touch '{}'; sleep 30", began.display());
        let busy: Call = ("shell", json!({ "command": command, "description": "try" }));
        // Whoever asks next is busy too.
        let model = ScriptedModel::new([before, vec![busy.clone(), busy]].concat());
        let limit = json!({ "context": 100_000, "output": 4_096 });
        let provider = json!({
            "npm": "@ai-sdk/openai-compatible",
            "models": { "m": { "name": "m", "tool_call": true, "limit": limit } },
            "options": { "baseURL": format!("{}/v1", model.url), "apiKey": "none" },
        });
        let config =
            json!({ "model": "fake/m", "autoupdate": false, "provider": { "fake": provider } });
        let settings = person.join(".config/opencode");
        fs::create_dir_all(&settings).unwrap();
        fs::write(settings.join("opencode.json"), config.to_string()).unwrap();
        let scene = Self {
            home,
            person,
            model,
        };
        let handle = scene.run(&[
            "spawn",
            "--bg",
            "--harness",
            "opencode",
            "--model",
            "fake/m",
            "--prompt",
            "go",
        ]);
        let start = Instant::now();
        while !began.exists() {
            assert!(start.elapsed() < home::LIMIT, "its command never began");
            sleep(Duration::from_millis(50));
        }
        (scene, handle)
    }

    /// Nothing of the person who runs this may lead to an account or to their sessions.
    fn alone(&self, mut command: Command) -> Command {
        let path = command.get_envs().find(|it| it.0 == "PATH").unwrap();
        let path = path.1.unwrap().to_owned();
        command
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.person);
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let mut command = self.alone(self.home.command(args));
        command.env("MERIDIAN_NEXT_HOME", self.home.root.path());
        let output = command.output().unwrap();
        let problem = home::text(&output.stderr);
        assert!(output.status.success(), "{args:?}: {problem}");
        home::text(&output.stdout)
    }

    /// How often the service asks the model by itself.
    fn asked_by_the_service(&self) -> usize {
        self.model.then(Vec::new());
        let free = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = free.local_addr().unwrap().port().to_string();
        drop(free);
        let args = ["serve", "--service", "--port", &port];
        let mut command = self.alone(self.home.command_of("opencode", &args));
        command.stdout(Stdio::null()).stderr(Stdio::null());
        let _service = Service(command.spawn().unwrap());
        let start = Instant::now();
        while self.model.asked().is_empty() && start.elapsed() < SERVICE_LIMIT {
            sleep(Duration::from_millis(100));
        }
        self.model.asked().len()
    }
}

#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_rerun_of_a_cancelled_opencode() {
    let task = json!({ "agent": "general", "description": "a subagent", "prompt": "go on for me" });
    for (who, before) in [("itself", vec![]), ("a subagent", vec![("subagent", task)])] {
        let (scene, handle) = Scene::new(before);
        scene.run(&["spawn", "cancel", &handle]);
        assert_eq!(scene.home.end(&handle).status, Status::Cancelled);
        assert_eq!(scene.asked_by_the_service(), 0, "{who}");
        println!("[LIVE] opencode, {who} at work: nothing runs on after a cancel");
    }

    // Without the interrupt it does, so the above shows something. If this fails, OpenCode has mended it.
    let (scene, handle) = Scene::new(Vec::new());
    let shim = i32::try_from(scene.home.shim(&handle)).unwrap();
    let killed = Command::new("kill")
        .args(["-9", &shim.to_string()])
        .status();
    assert!(killed.unwrap().success());
    scene.home.end(&handle);
    assert!(scene.asked_by_the_service() > 0);
    println!("[LIVE] opencode, killed: its service still runs it on");
}
