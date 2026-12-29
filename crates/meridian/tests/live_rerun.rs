//! OpenCode's background service, which a bare `opencode` starts, runs on whatever a session was doing when its server
//! ended. Here a real one starts after a spawn of ours was cancelled, or a person's chat was closed, and must find nothing to
//! do. The chat's TUI is a real one too, in a tmux of the test's own. OpenCode is real and its
//! model isn't, so it needs no sign-in and costs nothing. After an update of OpenCode, run:
//! `cargo test --locked -p meridian --test live_rerun -- --ignored --nocapture`

#![cfg(unix)]

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "support/real_opencode.rs"]
mod real_opencode;
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;
#[path = "support/window.rs"]
mod window;

use meridian::wire::Status;
use real_opencode::{Scene, shell, wait_for};
use scripted_model::Call;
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

impl Scene {
    /// What is asked of the agent next has it, or its subagent, in a command.
    fn is_busy_next(&self, before: Vec<Call>) {
        let command = format!("touch '{}'; sleep 30", self.began().display());
        let busy = shell(&command);
        // Whoever asks next is busy too.
        let calls = [before, vec![busy.clone(), busy]].concat();
        self.model.then(calls);
    }

    fn began(&self) -> PathBuf {
        self.person.join("began")
    }

    fn wait_until_busy(&self) {
        wait_for("its command never began", || self.began().exists());
    }

    /// A spawn that is busy.
    fn with_spawn(before: Vec<Call>) -> (Self, String) {
        let scene = Self::new(json!({}));
        scene.is_busy_next(before);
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
        scene.wait_until_busy();
        (scene, handle)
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

/// With its window. All that a chat does with a real OpenCode is on the way there.
#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_rerun_of_a_closed_opencode_chat() {
    let scene = Scene::new(json!({}));
    let environment = scene.person.join("environment");
    let agent = env!("CARGO_BIN_EXE_fake_agent");
    let spawn = format!(
        "env > '{}'; meridian spawn --bg --harness fake --program '{agent}' --prompt hello",
        environment.display()
    );
    scene.model.then(vec![shell(&spawn)]);
    let window = scene.chat(&["--harness", "opencode", "--task-dir", "person"]);
    window.enter("the first question");
    wait_for("the end of its turn", || scene.model.asked().len() == 2);
    assert_eq!(scene.model.results(), ["p1\n"]);
    assert_eq!(scene.home.show("p1").parent.as_deref(), Some("c1"));
    let environment = fs::read_to_string(environment).unwrap();
    assert!(environment.contains("OPENCODE_SESSION_ID="));
    assert!(!environment.contains("PASSWORD"), "{environment}");
    let asked = scene.model.asked()[0].to_string();
    assert!(asked.contains("Your task directory is"), "{asked}");

    let task = json!({ "agent": "general", "description": "a subagent", "prompt": "go on for me" });
    scene.is_busy_next(vec![("subagent", task)]);
    window.enter("the second question");
    scene.wait_until_busy();
    window.close();
    scene.home.end("c1");
    assert_eq!(scene.asked_by_the_service(), 0);

    let window = scene.chat(&["--continue", "c1"]);
    window.sees("the second question");
    scene.model.then(Vec::new());
    window.enter("the third question");
    wait_for("an answer", || !scene.model.asked().is_empty());
    let asked = scene.model.asked()[0].to_string();
    assert!(asked.contains("the first question"), "{asked}");
    println!("[LIVE] opencode, a chat closed at work: nothing runs on, and the chat goes on");
}

#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_rerun_of_a_cancelled_opencode() {
    let task = json!({ "agent": "general", "description": "a subagent", "prompt": "go on for me" });
    for (who, before) in [("itself", vec![]), ("a subagent", vec![("subagent", task)])] {
        let (scene, handle) = Scene::with_spawn(before);
        scene.run(&["spawn", "cancel", &handle]);
        assert_eq!(scene.home.end(&handle).status, Status::Cancelled);
        assert_eq!(scene.asked_by_the_service(), 0, "{who}");
        println!("[LIVE] opencode, {who} at work: nothing runs on after a cancel");
    }

    // Without the interrupt it does, so the above shows something. If this fails, OpenCode has mended it.
    let (scene, handle) = Scene::with_spawn(Vec::new());
    let shim = i32::try_from(scene.home.shim(&handle)).unwrap();
    let killed = Command::new("kill")
        .args(["-9", &shim.to_string()])
        .status();
    assert!(killed.unwrap().success());
    scene.home.end(&handle);
    assert!(scene.asked_by_the_service() > 0);
    println!("[LIVE] opencode, killed: its service still runs it on");
}
