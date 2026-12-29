//! What a person's OpenCode chat rests on when it is given reports and messages, with a real server and a real TUI in a tmux of the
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

use real_opencode::{Scene, Window, shell, wait_for};
use scripted_model::Call;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

const DRAFT: &str = "half a thought";

/// A spawn whose report is this.
fn spawn(report: &str) -> Call {
    let agent = env!("CARGO_BIN_EXE_fake_agent");
    shell(&format!(
        "meridian spawn --bg --harness fake --program '{agent}' --prompt '{report}'"
    ))
}

fn question() -> Call {
    let option = json!({ "label": "x", "description": "d" });
    let question = json!({ "question": "Which?", "header": "h", "options": [option] });
    ("question", json!({ "questions": [question] }))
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
    // By itself, beside a draft. In that turn nobody is asked, and it goes on.
    wait_for("the spawn", || scene.model.results() == ["p1\n"]);
    is_idle(&scene, &window, 2);
    scene.model.then(vec![shell("id -u"), question()]);
    window.write(DRAFT);
    window.sees("The report of p1 is in");
    is_idle(&scene, &window, 3);
    let asked = last_asked(&scene);
    assert_eq!(
        asked.matches("echo: the first report").count(),
        1,
        "{asked}"
    );
    let declined = scene.model.results();
    assert_eq!(declined.len(), 2);
    for it in &declined {
        assert!(it.contains("Declined by Meridian"), "{declined:?}");
    }
    window.sees(DRAFT);

    // The person's own turn asks them. An Esc there holds the next report back until their prompt.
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
    println!("[LIVE] opencode, a chat: a report by itself, nobody asked, held after an Esc");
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
