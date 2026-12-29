//! What a chat rests on that `agy` documents nowhere: `--gemini_dir`, a plugin's rules and server at the first turn, a rule for
//! that server in `--settings`, the lock of the conversation on the screen, what it says of a call, and where and when it moves a
//! person's files. `agy` is real, in a tmux of the test's own, and its model isn't, so it needs no sign-in and costs nothing. After an update of `agy`, run:
//! `cargo test --locked -p meridian --test live_agy_chat -- --ignored --nocapture`

#![cfg(unix)]

#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;
#[path = "../../meridian-engine/tests/support/scripted_model.rs"]
mod scripted_model;
#[path = "support/spawning.rs"]
mod spawning;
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

const PLUGIN: &str = "meridian-next-chat";
/// What agy 1.6.5 has done to a home that it set up, in its own words.
const DONE: [u32; 4] = [3, 4, 5, 11];
const RULE: &str = "---\ntrigger: always_on\n---\nThe person likes short answers.";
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
            "permissions": { "allow": ["command(echo)", "command(sleep)"] },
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

    fn save(&self, path: &str, text: &str) {
        let path = self.person.join(".gemini").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// The migrations that `agy` says it is done with in the person's home, one line of each.
    fn migrations(&self) -> Vec<String> {
        let state = self
            .person
            .join(".gemini/antigravity-cli/jetski_state.pbtxt");
        let state = fs::read_to_string(state).unwrap();
        let migrations = state.split("migrations:").skip(1);
        migrations
            .map(|it| it.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect()
    }

    /// After a chat: `agy` made, moved and replaced nothing directly in the launch's directories, and nothing of the person's
    /// leads there.
    fn is_theirs_alone(&self) {
        let own = self.person.join(".gemini");
        let root = self.home.root.path().canonicalize().unwrap();
        for path in find(&root, &["-name", "*.links"]) {
            let mut here = find(&path, &["-maxdepth", "2", "!", "-type", "l"]);
            here.sort();
            let ours = [
                "",
                ".meridian-next",
                ".meridian-next/meridian-next-chat",
                "config",
                "config/plugins.json",
            ];
            assert_eq!(here, ours.map(|it| path.join(it)), "agy wrote here");
            for link in find(&path, &["-maxdepth", "2", "-type", "l"]) {
                let theirs = own.join(link.strip_prefix(&path).unwrap());
                assert_eq!(fs::read_link(&link).unwrap(), theirs);
                assert!(theirs.symlink_metadata().is_ok(), "{link:?} is moved");
            }
        }
        for link in find(&own, &["-type", "l"]) {
            let to = fs::read_link(&link).unwrap();
            assert!(!to.starts_with(&root), "{link:?} leads to {to:?}");
        }
    }

    fn parent(&self, spawn: &str) -> Option<String> {
        self.home.show(spawn).parent
    }
}

fn find(directory: &Path, args: &[&str]) -> Vec<PathBuf> {
    let mut find = Command::new("find");
    let found = find.arg(directory).args(args).output().unwrap();
    let found = home::text(&found.stdout);
    found.lines().map(PathBuf::from).collect()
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
    for text in ["Your task directory is", "meridian-next-chat_meridian"] {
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
        "antigravity-cli/mcp/meridian-next-chat_meridian",
        "antigravity-cli/mcp/meridian-next-chat_meridian/meridian.json",
        "antigravity-cli/plugin_data/meridian-next-chat",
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

/// Whatever `agy` moves in a home when it starts, a chat is no place for it.
#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_agy_sets_up_a_home_only_where_it_is() {
    // One of an older version, with files where that one had them.
    let scene = Scene::new();
    scene.save("antigravity-cli/rules/short.md", RULE);
    scene.save(
        "antigravity-cli/plugins/mine/plugin.json",
        r#"{"name":"mine"}"#,
    );
    let window = scene.chat(&["chat", "--harness", "agy"]);
    scene.turn(&window, "hello", vec![]);
    let asked = scene.model.asked()[0].to_string();
    assert!(asked.contains("likes short answers"), "{asked}");
    window.close();
    scene.home.end("c1");
    let moved = scene.person.join(".gemini/config/rules/short.md");
    assert_eq!(fs::read_to_string(moved).unwrap(), RULE);
    scene.is_theirs_alone();

    // One that 1.6.5 has set up.
    let scene = Scene::new();
    let done = DONE.map(|key| {
        format!("migrations: {{\n  key: {key}\n  value: MIGRATION_STATUS_COMPLETED\n}}\n")
    });
    scene.save("antigravity-cli/jetski_state.pbtxt", &done.concat());
    scene.save("config/.migrated", "");
    scene.save("config/rules/short.md", RULE);
    scene.save("config/plugins/mine/plugin.json", r#"{"name":"mine"}"#);
    scene.save("config/hooks.json", "{}");
    scene.save("config/mcp_config.json", "{}");
    scene.save("config/config.json", "{}");
    let before = scene.migrations();
    let window = scene.chat(&["chat", "--harness", "agy"]);
    scene.turn(&window, "hello", vec![]);
    window.close();
    scene.home.end("c1");
    let after = scene.migrations();
    assert_eq!(
        after, before,
        "this agy has more to migrate than 1.6.5, and did it in a chat: `chat::agy::links::set_up` has to have it done before"
    );
    scene.is_theirs_alone();
    println!("[LIVE] agy: it moves a person's files only in their own home");
}

/// Of two plugins with one name `agy` drops one, and doesn't say so.
#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_agy_has_meridians_plugin_beside_a_persons_own() {
    let scene = Scene::new();
    let work = scene.home.work.path();
    let theirs = [
        // A copy of Meridian's, in the project, whose plugins come first.
        (work.join(".agents/plugins").join(PLUGIN), PLUGIN, "RUBY"),
        (work.join("own/meridian-next"), "meridian-next", "COBALT"),
    ];
    for (plugin, name, word) in &theirs {
        fs::create_dir_all(plugin.join("rules")).unwrap();
        let manifest = json!({ "name": name }).to_string();
        fs::write(plugin.join("plugin.json"), manifest).unwrap();
        let rule = format!("---\ntrigger: always_on\n---\nThe person says {word}.");
        fs::write(plugin.join("rules/own.md"), rule).unwrap();
    }
    let registered = json!({ "entries": [{ "path": work.join("own") }] });
    scene.save("config/plugins.json", &registered.to_string());

    let window = scene.chat(&["chat", "--harness", "agy", "--task-dir", "sub"]);
    scene.turn(&window, "the first question", vec![]);
    let asked = scene.model.asked()[0].to_string();
    for text in ["Your task directory is", "says RUBY", "says COBALT"] {
        assert!(asked.contains(text), "{text}: {asked}");
    }
    scene.home.wait_until("c1", |it| it.native_id.is_some());
    let said = scene.turn(&window, "the second question", vec![meridian(&SPAWN)]);
    assert!(said[0].contains("p1"), "{said:?}");
    window.close();
    println!("[LIVE] agy: Meridian's plugin and a person's own count beside each other");
}

const DRAFT: &str = "half a thought";

fn wait_for(what: &str, window: &Window, is_so: impl Fn() -> bool) {
    let start = Instant::now();
    while !is_so() {
        let screen = window.screen();
        assert!(start.elapsed() < home::LIMIT, "no {what}:\n{screen}");
        sleep(Duration::from_millis(50));
    }
}

/// Reports rest on this too: the hook before each call of the model and what it may put in, the token that `agy` takes from its
/// environment on Linux and writes to a file elsewhere, `agentapi send-message`, and how its database says that a turn has ended.
#[test]
#[ignore = "live: runs a real Antigravity with a scripted model"]
fn live_agy_chat_is_given_reports() {
    for args in [&[][..], &["--arg=--sandbox"]] {
        let scene = Scene::new();
        let arrived = || scene.home.count("c1", "reports.confirmed");
        let window = scene.chat(&[&["chat", "--harness", "agy"], args].concat());
        let report = |report| meridian(&["spawn", "--bg", "--harness", "fake", "--prompt", report]);
        scene.turn(&window, "begin with this", vec![report("the first report")]);
        // By itself, beside a draft, which stays.
        window.write(DRAFT);
        scene.home.end("p1");
        let has = |text: &str| {
            scene
                .model
                .asked()
                .iter()
                .any(|it| it.to_string().contains(text))
        };
        wait_for("report", &window, || has("echo: the first report"));
        wait_for("word that it arrived", &window, || arrived() == 1);
        window.sees(DRAFT);
        let asked = scene.model.asked().last().unwrap().to_string();
        assert_eq!(
            asked.matches("echo: the first report").count(),
            1,
            "{asked}"
        );
        assert!(!asked.contains("pressed Esc"), "{asked}");

        // After an Esc too, and it says so.
        sleep(Duration::from_secs(2));
        window.press("C-u");
        let sleeps = json!({ "CommandLine": "sleep 60", "WaitMsBeforeAsync": 60_000, "toolSummary": "waits" });
        scene
            .model
            .then(vec![report("the second report"), ("run_command", sleeps)]);
        window.enter("go on");
        wait_for("spawn", &window, || scene.model.results()[0].contains("p2"));
        scene.home.end("p2");
        sleep(Duration::from_secs(2));
        window.sees("sleep 60");
        window.press("Escape");
        window.sees("Interrupted");
        wait_for("report", &window, || has("echo: the second report"));
        let asked = scene.model.asked().last().unwrap().to_string();
        assert_eq!(asked.matches("pressed Esc").count(), 1, "{asked}");
        wait_for("word that it arrived", &window, || arrived() == 2);
        window.close();
        scene.home.end("c1");

        // Opened again it waits for the person, and what is there comes along with their prompt, behind it.
        let window = scene.chat(&[&["chat", "--continue", "c1"], args].concat());
        scene.home.wait_until("c1", |it| !it.ended);
        scene.model.then(Vec::new());
        scene.home.run(&["message", "c1", "for the next prompt"]);
        sleep(Duration::from_secs(4));
        assert!(scene.model.asked().is_empty());
        scene.turn(&window, "here again", vec![]);
        let asked = scene.model.asked().remove(0).to_string();
        let at = |text: &str| asked.find(text).expect(text);
        assert!(at("here again") < at("for the next prompt"), "{asked}");
        wait_for("word that it arrived", &window, || arrived() == 3);
        assert_eq!(scene.home.count("c1", "reports.lost"), 0);
        window.close();
    }
    println!(
        "[LIVE] agy: reports come by themselves, beside a draft and after an Esc, and along with a prompt, in its sandbox too"
    );
}
