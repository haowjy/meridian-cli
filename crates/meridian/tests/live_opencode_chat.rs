//! What a person's OpenCode chat rests on when it is given the tool, reports and messages, with a real server and a real TUI in a tmux of the
//! test's own. Most of that OpenCode documents nowhere. The model is scripted, so it needs no sign-in and costs nothing. After an
//! update of OpenCode, run:
//! `cargo test --locked -p meridian --test live_opencode_chat -- --ignored --nocapture`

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

use real_opencode::{Scene, shell, wait_for};
use scripted_model::Call;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;
use window::Window;

const DRAFT: &str = "half a thought";

/// A spawn whose report is this.
fn spawn(report: &str) -> Call {
    let agent = env!("CARGO_BIN_EXE_fake_agent");
    shell(&format!(
        "meridian spawn --bg --harness fake --program '{agent}' --prompt '{report}'"
    ))
}

/// What the model was asked last, all of the conversation.
fn last_asked(scene: &Scene) -> String {
    scene.model.asked().last().unwrap()["messages"].to_string()
}

fn is_idle(scene: &Scene, window: &Window, calls: usize) {
    wait_for("the end of its turn", || {
        scene.model.asked().len() == calls && !window.screen().contains("esc interrupt")
    });
}

#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_opencode_chat_is_given_reports() {
    let scene = Scene::new(json!({ "permission": { "shell": { "*": "allow", "id *": "ask" } } }));
    scene.model.then(vec![spawn("the first report")]);
    let window = scene.chat(&["--harness", "opencode"]);
    window.enter("begin with this");
    // By itself, beside a draft. That turn asks the person as any other does, and the draft stays.
    wait_for("the spawn", || scene.model.results() == ["p1\n"]);
    is_idle(&scene, &window, 2);
    scene.model.then(vec![shell("id -u")]);
    window.write(DRAFT);
    window.sees("The report of p1 is in");
    window.sees("Permission required");
    window.press("Enter");
    is_idle(&scene, &window, 2);
    let asked = last_asked(&scene);
    let times = asked.matches("echo: the first report").count();
    assert_eq!(times, 1, "{asked}");
    let answer = &scene.model.results()[0];
    assert!(answer.trim().parse::<u32>().is_ok(), "{answer}");
    window.sees(DRAFT);

    // An Esc in a turn of the person's holds the next report back until their prompt.
    scene
        .model
        .then(vec![spawn("the second report"), shell("id -u")]);
    window.press("C-u");
    window.enter("go on");
    window.sees("Permission required");
    window.press("Escape");
    let c1 = || scene.run(&["spawn", "show", "c1"]);
    wait_for("the report to be ready", || {
        c1().contains("reports and messages come with their next prompt")
    });
    sleep(Duration::from_secs(5));
    assert!(!window.screen().contains("The report of p2 is in"));
    scene.model.then(Vec::new());
    window.enter("the last question");
    window.sees("The report of p2 is in");
    is_idle(&scene, &window, 1);
    let asked = last_asked(&scene);
    let at = |it: &str| asked.find(it).unwrap();
    assert!(
        at("echo: the second report") < at("the last question"),
        "{asked}"
    );
    println!(
        "[LIVE] opencode, a chat: a report by itself, which asks beside a draft, and one held after an Esc"
    );
}

const TOOL: &str = "meridian-next-chat_meridian";

fn tool(prompt: &str) -> Call {
    let args = ["spawn", "--harness", "fake", "--prompt", prompt];
    (TOOL, json!({ "args": args }))
}

/// The person has another server with the same tool, and is asked before whatever they don't name.
fn careful(ours: &str) -> Scene {
    let theirs = json!({
        "type": "local", "command": [env!("CARGO_BIN_EXE_meridian-next"), "mcp"], "codemode": false,
    });
    Scene::new(json!({
        "permission": { "*": "ask", "subagent": "allow", TOOL: ours },
        "mcp": { "meridian": theirs },
    }))
}

#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_opencode_chat_has_the_tool() {
    let scene = careful("ask");
    let task = json!({ "agent": "general", "description": "help", "prompt": "go on for me" });
    // Nobody is there. Both the agent and its subagent make one of the last two calls.
    let calls = [
        &["one", "two", "three"].map(tool)[..],
        &[("subagent", task)],
    ]
    .concat();
    let calls = [calls, vec![tool("four"), tool("five")]].concat();
    scene.model.then(calls);
    let window = scene.chat(&["--harness", "opencode"]);
    window.enter("begin with this");
    let has_come = |report: &str| {
        let results = scene.model.results();
        results.iter().any(|it| it.contains(report))
    };
    for report in ["one", "two", "three", "four", "five"] {
        wait_for(report, || has_come(&format!("echo: {report}")));
    }
    for spawn in ["p1", "p2", "p3", "p4", "p5"] {
        let shown = scene.home.show(spawn);
        assert_eq!(shown.parent.as_deref(), Some("c1"), "{spawn}");
    }
    wait_for("the end of all turns", || {
        !window.screen().contains("esc interrupt")
    });

    // The one of theirs is asked about, though all that differs is the server's name.
    let theirs = ("meridian_meridian", tool("six").1);
    scene.model.then(vec![theirs]);
    window.enter("and with this");
    window.sees("Permission required");
    assert!(!scene.run(&["spawn", "list"]).contains("p6"));
    window.press("Escape");
    window.close();
    drop(window);

    let server = Server::start(&scene);
    let servers = || server.ask("GET", "/api/mcp", &Value::Null).to_string();
    wait_for("the person's own", || servers().contains("\"meridian\""));
    assert!(!servers().contains("meridian-next-chat"));

    let scene = careful("deny");
    scene.model.then(vec![tool("one")]);
    let window = scene.chat(&["--harness", "opencode"]);
    window.enter("begin with this");
    wait_for("the refusal", || {
        scene.model.results()[0].contains("No tool named")
    });
    println!(
        "[LIVE] opencode, a chat: the tool runs unasked, for a subagent too. Nothing else does, a bare OpenCode hasn't got it, and a deny counts"
    );
}

/// By the address that it is given, OpenCode finds what tabs its window had.
#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_opencode_chat_has_its_tabs_again() {
    let scene = Scene::new(json!({}));
    let window = scene.chat(&["--harness", "opencode"]);
    for (at, words) in ["the first tab", "the second tab"].into_iter().enumerate() {
        if at > 0 {
            window.enter("/new");
            sleep(Duration::from_secs(2));
        }
        window.enter(words);
        is_idle(&scene, &window, at + 1);
    }
    let tabs = |window: &Window| {
        let screen = window.screen();
        let bar = screen.lines().find(|it| it.trim_end().ends_with('+'));
        bar.unwrap_or_default().matches("done").count()
    };
    wait_for("two tabs", || tabs(&window) == 2);
    window.press("C-c");
    // Its tmux has gone with it.
    wait_for("the end of the chat", || window.screen().is_empty());
    let window = scene.chat(&["--continue", "c1"]);
    wait_for("the tabs again", || tabs(&window) == 2);
    println!("[LIVE] opencode, a chat: its tabs come back when it is continued");
}

struct Server {
    process: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Server {
    fn start(scene: &Scene) -> Self {
        let args = ["serve", "--stdio", "--port", "0"];
        let mut command = scene.alone(scene.home.command_of("opencode", &args));
        command.env("OPENCODE_PASSWORD", "secret");
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut process = command.stderr(Stdio::null()).spawn().unwrap();
        let mut line = String::new();
        let said = process.stdout.take().unwrap();
        BufReader::new(said).read_line(&mut line).unwrap();
        let said: Value = serde_json::from_str(&line).unwrap();
        let url = said["url"].as_str().unwrap().to_owned();
        Self { process, url }
    }

    fn ask(&self, method: &str, path: &str, body: &Value) -> Value {
        let url = format!("{}{path}", self.url);
        let body = body.to_string();
        let mut curl = Command::new("curl");
        curl.args(["-sf", "-u", "opencode:secret", "-X", method, &url]);
        curl.args(["-H", "content-type: application/json"]);
        if method != "GET" {
            curl.args(["-d", &body]);
        }
        let answer = curl.output().unwrap();
        assert!(answer.status.success(), "{method} {path}: {answer:?}");
        serde_json::from_slice(&answer.stdout).unwrap_or_default()
    }
}

/// The gate goes by this: whoever asks after the answer to a prompt finds its turn, and a post is saved by the time of its own.
#[test]
#[ignore = "live: runs a real OpenCode with a scripted model"]
fn live_opencode_answers_once_it_has_begun() {
    let scene = Scene::new(json!({}));
    let server = Server::start(&scene);
    wait_for("its models", || {
        let plugins = server.ask("GET", "/api/plugin", &Value::Null);
        plugins["data"].as_array().is_some_and(|it| !it.is_empty())
    });
    let session = server.ask("POST", "/api/session", &json!({}));
    let id = session["data"]["id"].as_str().unwrap();
    let is_active = || {
        let active = server.ask("GET", "/api/session/active", &Value::Null);
        active["data"].get(id).is_some()
    };
    let path = |rest: &str| format!("/api/session/{id}{rest}");
    for at in 0..20 {
        scene.model.then(vec![shell("sleep 0.2")]);
        let post =
            json!({ "id": format!("msg_chat_{at}"), "text": "a report", "description": "it" });
        let prompt = json!({ "id": format!("msg_{at}"), "text": "a prompt", "delivery": "steer" });
        let (route, body) = match at % 2 {
            0 => ("/synthetic", post),
            _ => ("/prompt", prompt),
        };
        server.ask("POST", &path(route), &body);
        assert!(is_active(), "{route}");
        if at % 2 == 0 {
            let message = path(&format!("/message/msg_chat_{at}"));
            let item = format!("\"msg_chat_{at}\"");
            let inbox = server.ask("GET", &path("/inbox"), &Value::Null).to_string();
            assert!(
                inbox.contains(&item)
                    || server
                        .ask("GET", &message, &Value::Null)
                        .to_string()
                        .contains(&item)
            );
        }
        wait_for("the end of its turn", || !is_active());
    }
    println!("[LIVE] opencode: a turn runs, and a post is saved, by the time of the answer");
}
