//! What the shim does between a person's OpenCode and its server, with a stand-in for both.

#[path = "support/chats.rs"]
mod chats;
#[expect(dead_code, reason = "the other tests need more of it")]
#[path = "support/home.rs"]
mod home;

use chats::Chat;
use home::Home;
use meridian::wire::HeldUp;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const OPENCODE: [&str; 4] = [
    "--harness",
    "opencode",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
];
const SPAWN: [&str; 6] = ["spawn", "--bg", "--harness", "fake", "--prompt", "hello"];

struct OpenCode(Chat);

impl OpenCode {
    fn start(home: &Home, args: &[&str]) -> Self {
        Self(Chat::start(home, args))
    }

    /// The status, and what was answered.
    fn ask(&mut self, ask: Value) -> (String, Value) {
        self.0.enter(&ask.to_string());
        let mut answer = self.0.json();
        let status = answer["status"].as_str().unwrap().to_owned();
        (status, answer["body"].take())
    }

    /// Has to succeed.
    fn done(&mut self, path: &str, body: Value) -> Value {
        let ask = json!({ "method": "POST", "path": path, "body": body });
        let (status, mut answer) = self.ask(ask);
        assert_eq!(status, "200", "{path}: {answer}");
        answer["data"].take()
    }

    fn begin(&mut self, body: Value) -> String {
        let session = self.done("/api/session", body);
        session["id"].as_str().unwrap().to_owned()
    }

    fn delete(&mut self, session: &str) {
        let path = format!("/api/session/{session}");
        let (status, _) = self.ask(json!({ "method": "DELETE", "path": path }));
        assert_eq!(status, "204");
    }

    fn prompt(&mut self, session: &str, body: Value) -> Value {
        self.done(&format!("/api/session/{session}/prompt"), body)
    }
}

#[test]
fn an_opencode_conversation_is_on_record_before_its_agent_does_anything() {
    let home = Home::new();
    let sub = home.work.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let agent = env!("CARGO_BIN_EXE_fake_agent");
    let spawn = [&SPAWN[..], &["--program", agent]].concat();
    let spawn = json!({ "args": spawn });
    let there = [&OPENCODE[..], &["--task-dir", "sub"]].concat();
    let mut chat = OpenCode::start(&home, &there);
    let a = chat.begin(json!({}));
    let ran = chat.prompt(&a, spawn.clone());
    let told = ran["told"].as_str().unwrap();
    assert!(told.contains("sub\n"), "{told}");
    assert_eq!(ran["said"], "p1", "{ran}");
    assert_eq!(home.show("c1").native_id, Some(a.clone()));

    let forked = chat.done(&format!("/api/session/{a}/fork"), json!({}));
    let b = forked["id"].as_str().unwrap().to_owned();
    assert_eq!(home.show("c1").moved_to, None, "nobody wrote to it yet");
    assert_eq!(chat.prompt(&b, spawn.clone())["said"], "p2");
    assert_eq!(home.show("c1").moved_to.as_deref(), Some("c2"));
    let parents = ["p1", "p2"].map(|it| home.show(it).parent.unwrap());
    assert_eq!(parents, ["c1", "c2"]);

    let of_an_agent = chat.begin(json!({ "parentID": a }));
    let refused = chat.prompt(&of_an_agent, spawn.clone());
    let why = refused["said"].as_str().unwrap();
    assert!(why.contains("a subagent's"), "{why}");
    let mut of_the_person = spawn.clone();
    of_the_person["is_persons"] = json!(true);
    let refused = chat.prompt(&a, of_the_person);
    let why = refused["said"].as_str().unwrap();
    assert!(why.contains("one that a person runs in this chat"), "{why}");

    // Until OpenCode's chats can be given something, it says so.
    home.wait_until("c1", |it| {
        let reports = it.chat_reports.as_ref();
        reports.is_some_and(|it| it.held_up == Some(HeldUp::NotWithThisCli))
    });
    chat.0.exit();

    let mut again = OpenCode::start(&home, &["--continue", "c1", "--program", agent]);
    assert_eq!(again.0.given, a);
    assert_eq!(again.prompt(&a, spawn)["said"], "p3");
    assert_eq!(home.show("p3").parent.as_deref(), Some("c1"));
    again.0.exit();
}

/// One that a bare OpenCode began.
fn keep(home: &Home, session: &str, waits: bool) {
    let kept = json!({ "id": session, "waits": waits });
    let file = home.root.path().join(format!("{session}.session"));
    std::fs::write(file, kept.to_string()).unwrap();
}

#[test]
fn an_opencode_conversation_is_taken_on_by_whatever_may_ask_its_model() {
    let home = Home::new();
    for old in ["ses_old", "ses_deleted"] {
        keep(&home, old, false);
    }
    std::fs::create_dir(home.work.path().join("sub")).unwrap();
    let there = [&OPENCODE[..], &["--task-dir", "sub"]].concat();
    let mut chat = OpenCode::start(&home, &there);
    let a = chat.begin(json!({}));
    // What `/btw` sends.
    let answered = chat.done("/api/session/ses_old/generate", json!({}));
    assert!(answered["told"].is_string(), "{answered}");
    home.wait_until("c2", |it| it.native_id.as_deref() == Some("ses_old"));
    assert_eq!(home.show("c1").moved_to, None, "the person stays there");

    chat.delete("ses_deleted");
    chat.delete(&a);
    let began = Instant::now();
    chat.0.exit();
    // Nothing runs in what isn't there. Meridian gives up after ten seconds.
    assert!(began.elapsed() < Duration::from_secs(6));
    assert!(!home.threads().join("c3").exists());
}

#[test]
fn an_opencode_conversation_waits_for_no_other() {
    let home = Home::new();
    keep(&home, "ses_old", true);
    let mut chat = OpenCode::start(&home, &OPENCODE);
    let path = "/api/session/ses_old/generate";
    let ask = json!({ "method": "POST", "path": path, "body": {} });
    // Twice, and it is still taken on once.
    for _ in 0..2 {
        chat.0.enter(&ask.to_string());
    }
    std::thread::sleep(Duration::from_millis(300));
    let new = chat.begin(json!({}));
    assert_ne!(new, "ses_old");
    keep(&home, "ses_old", false);
    for _ in 0..2 {
        let answer = chat.0.json();
        assert_eq!(answer["body"]["data"]["id"], "ses_old", "{answer}");
    }
    chat.0.exit();
    let ids = ["c1", "c2"].map(|it| home.show(it).native_id.unwrap());
    assert_eq!(ids, [new, "ses_old".to_owned()]);
    assert!(!home.threads().join("c3").exists());
}

#[test]
fn only_its_own_tui_gets_into_an_opencode_server() {
    let home = Home::new();
    let mut chat = OpenCode::start(&home, &OPENCODE);
    let mut status = |path: &str, headers: Value| {
        let ask = json!({ "method": "GET", "path": path, "headers": headers });
        chat.ask(ask).0
    };
    let terminal = "/api/experimental/persistent-pty/pty_1/connect";
    let ticketed = format!("{terminal}?ticket=secret-ticket");
    let upgrade = json!({ "Connection": "Upgrade", "Upgrade": "websocket" });
    let mut of_a_page = upgrade.clone();
    of_a_page["Origin"] = json!("http://localhost:3000");
    for (path, headers) in [
        ("/api/session/active", json!({})),
        (
            "/api/session/active",
            json!({ "Authorization": "Basic b3BlbmNvZGU6" }),
        ),
        ("/api/session/active?ticket=secret-ticket", upgrade.clone()),
        (terminal, upgrade.clone()),
        (&ticketed, json!({})),
        (&ticketed, of_a_page),
    ] {
        assert_eq!(status(path, headers), "401", "{path}");
    }
    assert_eq!(status(&ticketed, upgrade), "400", "the server's own answer");
    chat.0.exit();
    let procs = home.threads().join("c1/procs");
    for file in std::fs::read_dir(procs).unwrap() {
        let path = file.unwrap().path();
        let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        assert!(!text.contains("secret-ticket"), "{}", path.display());
    }
}
