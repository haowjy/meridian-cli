//! What a chat rests on that `agy` documents nowhere: `--gemini_dir`, a plugin's rules and server at the first turn, a rule for
//! that server in `--settings`, the lock of the conversation on the screen, and what it says of a call. `agy` is real, in a tmux
//! of the test's own, and its model isn't, so it needs no sign-in and costs nothing. After an update of `agy`, run:
//! `cargo test --locked -p meridian --test live_agy_chat -- --ignored --nocapture`

#![cfg(unix)]

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;
#[path = "support/window.rs"]
mod window;

use home::Home;
use meridian::wire::ThreadState;
use scripted_model::{Call, ScriptedModel};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};
use window::Window;

const PLUGIN: &str = "meridian-next";
const SPAWN: [&str; 6] = ["spawn", "--bg", "--harness", "fake", "--prompt", "hello"];

struct Scene {
    home: Home,
    person: PathBuf,
    model: ScriptedModel,
}

impl Scene {
    fn new() -> Self {
        let home = Home::new();
        let git = |args: &[&str]| {
            let command = Command::new("git")
                .args(args)
                .current_dir(home.work.path())
                .output();
            assert!(command.unwrap().status.success());
        };
        git(&["init", "-q"]);
        let person = home.work.path().join("person");
        let own = person.join(".gemini/antigravity-cli");
        fs::create_dir_all(own.join("cache")).unwrap();
        let settings = json!({
            "modelProvider": "gemini",
            "trustedWorkspaces": [home.work.path().canonicalize().unwrap()],
            "permissions": { "allow": ["command(echo)"] },
        });
        fs::write(own.join("settings.json"), settings.to_string()).unwrap();
        let seen = json!({ "consumerOnboardingComplete": true, "onboardingComplete": true });
        fs::write(own.join("cache/onboarding.json"), seen.to_string()).unwrap();
        fs::create_dir(home.work.path().join("sub")).unwrap();
        Self {
            home,
            person,
            model: ScriptedModel::new(Vec::new()),
        }
    }

    /// Nothing of the person who runs this may lead to an account or to their sessions: `agy` finds a sign-in in the system's
    /// keyring, whatever its home is.
    fn alone(&self, mut command: Command) -> Command {
        let path = command.get_envs().find(|it| it.0 == "PATH").unwrap();
        let path = path.1.unwrap().to_owned();
        let nowhere = "http://127.0.0.1:9";
        command
            .env_clear()
            .env("PATH", path)
            .env("HOME", &self.person)
            .env("MERIDIAN_NEXT_HOME", self.home.root.path())
            .env("GEMINI_API_KEY", "none")
            .env("GOOGLE_GEMINI_BASE_URL", &self.model.url)
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nowhere")
            .env("HTTPS_PROXY", nowhere)
            .env("https_proxy", nowhere)
            .env("NO_PROXY", "127.0.0.1");
        command
    }

    fn open(&self, command: Command) -> Window {
        let window = Window::open(self.person.join("tmux"), &self.alone(command));
        window.sees("? for shortcuts");
        window
    }

    fn chat(&self, args: &[&str]) -> Window {
        self.open(self.home.command(args))
    }

    /// Without Meridian.
    fn bare(&self, conversation: &str) -> Window {
        self.open(
            self.home
                .command_of("agy", &["--conversation", conversation]),
        )
    }

    /// What the tools answered that the agent called upon this.
    fn turn(&self, window: &Window, prompt: &str, calls: Vec<Call>) -> Vec<String> {
        let count = calls.len();
        self.model.then(calls);
        window.enter(prompt);
        let start = Instant::now();
        while self.model.asked().is_empty()
            || self.model.results().iter().any(|it| it == "never ran")
        {
            let screen = window.screen();
            assert!(start.elapsed() < home::LIMIT, "{prompt} hangs:\n{screen}");
            sleep(Duration::from_millis(50));
        }
        // The last answer is on its way to the screen, and it takes no prompt as one before that.
        sleep(Duration::from_secs(2));
        let results = self.model.results();
        assert_eq!(results.len(), count);
        results
    }

    fn system(&self) -> String {
        self.model.asked()[0]["systemInstruction"].to_string()
    }

    fn parent(&self, spawn: &str) -> Option<String> {
        self.home.show(spawn).parent
    }
}

fn meridian(args: &[&str]) -> Call {
    let input = json!({
        "ServerName": format!("{PLUGIN}_meridian"), "ToolName": "meridian", "Arguments": { "args": args },
    });
    ("call_mcp_tool", input)
}

fn native_id(state: &ThreadState) -> String {
    state.native_id.clone().unwrap()
}

/// All that a chat does with a real one is on the way there.
#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_agy_chat_is_known_and_leaves_nothing_of_itself() {
    let scene = Scene::new();
    let home = &scene.home;
    let own = scene.person.join(".gemini");
    let settings = own.join("antigravity-cli/settings.json");
    let saved = fs::read_to_string(&settings).unwrap();
    let window = scene.chat(&["chat", "--harness", "agy", "--task-dir", "sub"]);
    scene.turn(&window, "the first question", vec![]);
    let asked = scene.model.asked()[0].to_string();
    for text in ["Your task directory is", "meridian-next_meridian"] {
        assert!(asked.contains(text), "{text}: {asked}");
    }
    let first = native_id(&home.wait_until("c1", |it| it.native_id.is_some()));
    let said = scene.turn(&window, "the second question", vec![meridian(&SPAWN)]);
    assert!(said[0].contains("p1"), "it isn't asked for leave: {said:?}");
    assert_eq!(scene.parent("p1").as_deref(), Some("c1"));

    // Both the agent and its subagent call it, one of them first.
    let kind = json!({
        "Name": "helper", "Description": "helps", "SystemPrompt": "Help.", "EnableMCPTools": true,
    });
    let task = json!({ "TypeName": "helper", "Role": "Helper", "Prompt": "go on for me" });
    let calls = vec![
        ("define_subagent", kind),
        ("invoke_subagent", task),
        meridian(&SPAWN),
        meridian(&SPAWN),
    ];
    let said = scene.turn(&window, "the third question", calls);
    for spawn in ["p2", "p3"] {
        assert!(said[2..].iter().any(|it| it.contains(spawn)), "{said:?}");
        assert_eq!(scene.parent(spawn).as_deref(), Some("c1"));
    }

    // A new conversation has the same of ours, and is another one's.
    window.enter("/clear");
    home.wait_until("c1", |it| it.moved_to.as_deref() == Some("c2"));
    scene.turn(&window, "the fourth question", vec![meridian(&SPAWN)]);
    assert!(scene.system().contains("Your task directory is"));
    assert_eq!(scene.parent("p4").as_deref(), Some("c2"));
    window.close();
    home.end("c1");

    // Alone it has all of the conversation, and nothing of ours.
    let window = scene.bare(&first);
    scene.turn(&window, "the fifth question", vec![]);
    let asked = &scene.model.asked()[0];
    assert!(asked["contents"].to_string().contains("the first question"));
    let system = scene.system();
    assert!(
        !system.contains("Your task directory is") && !system.contains(PLUGIN),
        "{system}"
    );
    window.close();
    assert_eq!(fs::read_to_string(&settings).unwrap(), saved);
    let found = Command::new("find")
        .arg(&own)
        .args(["-name", "*meridian*"])
        .output();
    let ours = home::text(&found.unwrap().stdout);
    // What its tool takes, and an empty directory, which it doesn't always make.
    let expected = [
        "antigravity-cli/mcp/meridian-next_meridian",
        "antigravity-cli/mcp/meridian-next_meridian/meridian.json",
        "antigravity-cli/plugin_data/meridian-next",
    ];
    for path in ours.lines() {
        assert!(
            expected.iter().any(|it| own.join(it) == Path::new(path)),
            "{path}"
        );
    }

    // It goes on with Meridian too, also in agy's own sandbox.
    let window = scene.chat(&["chat", "--continue", "c1", "--arg=--sandbox"]);
    let running = home.wait_until("c1", |it| !it.ended);
    assert_eq!(native_id(&running), first);
    let said = scene.turn(&window, "the sixth question", vec![meridian(&SPAWN)]);
    assert!(said[0].contains("p5"), "{said:?}");
    assert_eq!(scene.parent("p5").as_deref(), Some("c1"));
    let asked: &Value = &scene.model.asked()[0];
    assert!(asked["contents"].to_string().contains("the fifth question"));
    println!(
        "[LIVE] agy: Meridian knows each conversation of a chat, and alone they have nothing of it"
    );
}
