//! OpenCode's background service, which a bare `opencode` starts, runs on whatever a session was doing when its server
//! ended. Here a real one starts after a spawn of ours was cancelled, or a person's chat was closed, and must find nothing to
//! do. The chat's TUI is a real one too, in a tmux of the test's own. OpenCode is real and its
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
use std::ffi::OsStr;
use std::fs;
use std::net::TcpListener;
use std::os::unix::ffi::OsStrExt;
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

/// A person's window, in a tmux server that ends with it.
struct Window(PathBuf);

impl Window {
    fn open(socket: PathBuf, command: &Command) -> Self {
        let window = Self(socket);
        let mut tmux = window.tmux(&["-f", "/dev/null", "new-session", "-d"]);
        tmux.args(["-x", "140", "-y", "45", "-c"])
            .arg(command.get_current_dir().unwrap())
            .args(["env", "-i", "TERM=xterm-256color"]);
        for (name, value) in command.get_envs() {
            if let Some(value) = value {
                let both = [name.as_encoded_bytes(), b"=", value.as_encoded_bytes()].concat();
                tmux.arg(OsStr::from_bytes(&both));
            }
        }
        tmux.arg(command.get_program()).args(command.get_args());
        assert!(tmux.status().unwrap().success());
        window
    }

    fn tmux(&self, args: &[&str]) -> Command {
        let mut command = Command::new("tmux");
        command
            .env_remove("TMUX")
            .args(["-S".as_ref(), self.0.as_os_str()])
            .args(args);
        command.stderr(Stdio::null());
        command
    }

    fn screen(&self) -> String {
        let shown = self.tmux(&["capture-pane", "-p"]).output().unwrap();
        home::text(&shown.stdout)
    }

    #[track_caller]
    fn sees(&self, text: &str) {
        let start = Instant::now();
        while !self.screen().contains(text) {
            let screen = self.screen();
            assert!(start.elapsed() < home::LIMIT, "no {text:?} on:\n{screen}");
            sleep(Duration::from_millis(50));
        }
    }

    fn enter(&self, text: &str) {
        self.tmux(&["send-keys", "-l", text]).status().unwrap();
        self.sees(text);
        // Right behind the text it would be taken for a part of a paste.
        sleep(Duration::from_millis(500));
        self.tmux(&["send-keys", "Enter"]).status().unwrap();
    }

    fn close(&self) {
        self.tmux(&["kill-server"]).status().unwrap();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]).status();
    }
}

#[track_caller]
fn wait_for(what: &str, is_so: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < home::LIMIT, "waited for: {what}");
        sleep(Duration::from_millis(50));
    }
}

fn shell(command: &str) -> Call {
    ("shell", json!({ "command": command, "description": "try" }))
}

struct Scene {
    home: Home,
    person: PathBuf,
    model: ScriptedModel,
}

impl Scene {
    fn new() -> Self {
        let home = Home::new();
        let person = home.work.path().join("person");
        let model = ScriptedModel::new(Vec::new());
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
        Self {
            home,
            person,
            model,
        }
    }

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
        let scene = Self::new();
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

    fn meridian(&self, args: &[&str]) -> Command {
        let mut command = self.alone(self.home.command(args));
        command.env("MERIDIAN_NEXT_HOME", self.home.root.path());
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let mut command = self.meridian(args);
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

/// With its window. All that a chat does with a real OpenCode is on the way there.
#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_rerun_of_a_closed_opencode_chat() {
    let scene = Scene::new();
    let open = |args: &[&str]| {
        let window = Window::open(scene.person.join("tmux"), &scene.meridian(args));
        // A server that has just started has no models at first, and a prompt then opens a dialog to sign in.
        window.sees("m fake");
        window
    };
    let environment = scene.person.join("environment");
    let agent = env!("CARGO_BIN_EXE_fake_agent");
    let spawn = format!(
        "env > '{}'; meridian spawn --bg --harness fake --program '{agent}' --prompt hello",
        environment.display()
    );
    scene.model.then(vec![shell(&spawn)]);
    let window = open(&["chat", "--harness", "opencode", "--task-dir", "person"]);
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

    let window = open(&["chat", "--continue", "c1"]);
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
