//! What the shim does between a person's OpenCode and its server, with a stand-in for both.

#[path = "support/chats.rs"]
mod chats;
#[path = "support/home.rs"]
mod home;
#[path = "support/spawning.rs"]
mod spawning;

use chats::Chat;
use home::{Home, kill};
use meridian::wire::HeldUp;
use serde_json::{Value, json};
use spawning::wait_for;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const OPENCODE: [&str; 4] = [
    "--harness",
    "opencode",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
];
const SPAWN: [&str; 6] = ["spawn", "--bg", "--harness", "fake", "--prompt", "hello"];

struct OpenCode {
    chat: Chat,
    /// That came while an answer was waited for.
    events: VecDeque<Value>,
    prompts: u32,
}

impl OpenCode {
    fn start(home: &Home, args: &[&str]) -> Self {
        Self::with(Chat::start(home, args))
    }

    fn with(chat: Chat) -> Self {
        Self {
            chat,
            events: VecDeque::new(),
            prompts: 0,
        }
    }

    fn answer(&mut self) -> Value {
        loop {
            let mut line = self.chat.json();
            match line["event"].take() {
                Value::Null => return line,
                event => self.events.push_back(event),
            }
        }
    }

    /// The next event of this kind that the TUI hears.
    fn event(&mut self, kind: &str) -> Value {
        loop {
            let event = self.events.pop_front();
            let event = event.unwrap_or_else(|| self.chat.json()["event"].take());
            assert!(!event.is_null(), "an answer came");
            if event["type"] == kind {
                return event;
            }
        }
    }

    /// The status, and what was answered.
    fn ask(&mut self, ask: Value) -> (String, Value) {
        self.chat.enter(&ask.to_string());
        let mut answer = self.answer();
        let status = answer["status"].as_str().unwrap().to_owned();
        (status, answer["body"].take())
    }

    /// Doesn't wait for its answer.
    fn send(&mut self, path: &str, body: Value) {
        let ask = json!({ "method": "POST", "path": path, "body": body });
        self.chat.enter(&ask.to_string());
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

    /// Returns its ID.
    fn prompt(&mut self, session: &str) -> String {
        self.prompts += 1;
        let id = format!("msg_{}", self.prompts);
        let body = json!({ "id": id, "text": "hi", "delivery": "steer" });
        self.done(&format!("/api/session/{session}/prompt"), body);
        id
    }

    /// A person, a model or a fault does this.
    fn test(&mut self, what: &str, session: &str, mut body: Value) -> Value {
        body["session"] = json!(session);
        self.done(&format!("/test/{what}"), body)
    }

    fn turn(&mut self, session: &str) {
        self.prompt(session);
        self.test("end", session, json!({ "how": "succeeded" }));
    }

    /// What Meridian answers the agent in a turn of the person's.
    fn meridian(&mut self, session: &str, args: Value) -> String {
        self.prompt(session);
        let said = self.test("run", session, args);
        self.test("end", session, json!({ "how": "succeeded" }));
        said.as_str().unwrap().to_owned()
    }

    /// The same, by the tool.
    fn tool(&mut self, session: &str, args: &[&str]) -> String {
        let said = self.test("tool", session, json!({ "args": args }));
        said.as_str().unwrap().to_owned()
    }

    fn exit(self) {
        self.chat.exit();
    }
}

fn session(home: &Home, id: &str) -> Value {
    let file = home.root.path().join(format!("{id}.session"));
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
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
    assert_eq!(chat.meridian(&a, spawn.clone()), "p1");
    let told = session(&home, &a)["told"].take();
    assert!(told.as_str().unwrap().contains("sub\n"), "{told}");
    assert_eq!(home.show("c1").native_id, Some(a.clone()));

    let forked = chat.done(&format!("/api/session/{a}/fork"), json!({}));
    let b = forked["id"].as_str().unwrap().to_owned();
    assert_eq!(home.show("c1").moved_to, None, "nobody wrote to it yet");
    assert_eq!(chat.meridian(&b, spawn.clone()), "p2");
    assert_eq!(home.show("c1").moved_to.as_deref(), Some("c2"));
    assert_eq!(home.show("c2").moved_from.as_deref(), Some("c1"));
    assert_eq!(home.show("c1").moved_from, None);
    let parents = ["p1", "p2"].map(|it| home.show(it).parent.unwrap());
    assert_eq!(parents, ["c1", "c2"]);

    let mut of_the_person = spawn.clone();
    of_the_person["is_persons"] = json!(true);
    let why = chat.meridian(&a, of_the_person);
    assert!(
        why.contains("a command that a person runs in this chat"),
        "{why}"
    );
    chat.exit();

    let mut again = OpenCode::start(&home, &["--continue", "c1", "--program", agent]);
    assert_eq!(again.chat.given, a);
    assert_eq!(again.meridian(&a, spawn), "p3");
    assert_eq!(home.show("p3").parent.as_deref(), Some("c1"));
    again.exit();
}

#[test]
fn the_tool_acts_for_the_opencode_conversation_that_calls_it() {
    let home = Home::new();
    let mut chat = OpenCode::start(&home, &OPENCODE);
    let a = chat.begin(json!({}));
    assert_eq!(chat.tool(&a, &SPAWN), "p1");
    let forked = chat.done(&format!("/api/session/{a}/fork"), json!({}));
    let b = forked["id"].as_str().unwrap().to_owned();
    assert_eq!(chat.tool(&b, &SPAWN), "p2");

    // OpenCode names the subagent's own session. That one works for the conversation that began it, and so does its own.
    let mut session = b;
    for spawn in ["p3", "p4"] {
        let began = chat.test("subagent", &session, json!({}));
        session = began.as_str().unwrap().to_owned();
        wait_for(|| {
            let said = chat.tool(&session, &SPAWN);
            assert!(said == spawn || said.contains("try again"), "{said}");
            said == spawn
        });
    }
    let said = chat.meridian(&session, json!({ "args": SPAWN }));
    assert_eq!(said, "p5", "a command of its shell does the same");

    // One that OpenCode began by itself is none of the chat's.
    keep(&home, "ses_automation", false);
    let why = chat.tool("ses_automation", &SPAWN);
    assert!(
        why.contains("does not hold conversation ses_automation"),
        "{why}"
    );
    chat.exit();
    let parents = ["p1", "p2", "p3", "p4", "p5"].map(|it| home.show(it).parent.unwrap());
    assert_eq!(parents, ["c1", "c2", "c2", "c2", "c2"]);
}

#[test]
fn whose_a_subagent_is_doesnt_go_by_which_is_known_first() {
    let home = Home::new();
    let mut chat = OpenCode::start(&home, &OPENCODE);
    let a = chat.begin(json!({}));
    let first = chat.test("subagent", &a, json!({ "waits": true }));
    let first = first.as_str().unwrap();
    let second = chat.test("subagent", first, json!({}));
    let second = second.as_str().unwrap();
    // OpenCode has said whose the second one is, and not yet whose the first one is.
    std::thread::sleep(Duration::from_millis(500));
    keep_as(&home, json!({ "id": first, "parentID": a, "time": {} }));
    wait_for(|| {
        let said = chat.tool(second, &SPAWN);
        assert!(said == "p1" || said.contains("try again"), "{said}");
        said == "p1"
    });

    keep(&home, "ses_automation", false);
    let other = chat.test("subagent", "ses_automation", json!({}));
    std::thread::sleep(Duration::from_millis(500));
    let why = chat.tool(other.as_str().unwrap(), &SPAWN);
    assert!(why.contains("does not hold conversation"), "{why}");
    chat.exit();
    assert_eq!(home.show("p1").parent.unwrap(), "c1");
}

/// Its model, and a server by the name that Meridian gives its own.
const THEIRS: &str =
    r#"{ "model":"mine/old",  "mcp":{"servers":{"meridian-next-chat":{"url":"mine"}}}}"#;

#[test]
fn what_an_opencode_chat_starts_has_the_persons_configuration() {
    const NAME: &str = "OPENCODE_CONFIG_CONTENT";
    for theirs in [Some(THEIRS), Some(""), None] {
        let home = Home::new();
        let mut command = home.command(&[&OPENCODE[..], &["--model", "cli/new"]].concat());
        command.env_remove(NAME);
        command.envs(theirs.map(|it| (NAME, it)));
        let mut chat = OpenCode::with(Chat::start_with(command));
        let a = chat.begin(json!({}));
        let shows = ["--arg", "--show-variable", "--arg", NAME];
        let spawn = [&SPAWN[..], &shows].concat();
        assert_eq!(chat.tool(&a, &spawn), "p1");
        assert_eq!(chat.meridian(&a, json!({ "args": spawn })), "p2");
        chat.exit();
        for spawn in ["p1", "p2"] {
            let said = home.run(&["spawn", "wait", spawn]);
            let shown = format!("{NAME}: {theirs:?}");
            assert!(said.contains(&shown), "{said}\n{shown}");
        }
    }
}

#[test]
fn opencode_waits_for_no_person_before_the_tool() {
    let home = Home::new();
    let mut chat = OpenCode::start(&home, &OPENCODE);
    let a = chat.begin(json!({}));
    let asks = json!({ "args": SPAWN, "asks": true });
    assert_eq!(chat.test("tool", &a, asks), "p1");
    // What else it asks is the person's to answer.
    chat.test("ask", &a, json!({}));
    chat.event("permission.asked");
    chat.exit();
}

/// One that a bare OpenCode began.
fn keep(home: &Home, session: &str, waits: bool) {
    keep_as(home, json!({ "id": session, "waits": waits }));
}

fn keep_as(home: &Home, kept: Value) {
    let session = kept["id"].as_str().unwrap();
    let file = home.root.path().join(format!("{session}.session"));
    // In one step, as the server reads it at any time.
    let new = file.with_extension("new");
    std::fs::write(&new, kept.to_string()).unwrap();
    std::fs::rename(new, file).unwrap();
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
    chat.exit();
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
        chat.chat.enter(&ask.to_string());
    }
    std::thread::sleep(Duration::from_millis(300));
    let new = chat.begin(json!({}));
    assert_ne!(new, "ses_old");
    keep(&home, "ses_old", false);
    for _ in 0..2 {
        let answer = chat.answer();
        assert_eq!(answer["body"]["data"]["id"], "ses_old", "{answer}");
    }
    chat.exit();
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
    chat.exit();
    let procs = home.threads().join("c1/procs");
    for file in std::fs::read_dir(procs).unwrap() {
        let path = file.unwrap().path();
        let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        assert!(!text.contains("secret-ticket"), "{}", path.display());
    }
}

/// Where the TUI of this chat found its proxy, each time that it was opened.
fn addresses(home: &Home, chat: &str) -> Vec<String> {
    let journal = std::fs::read_to_string(home.journal(chat)).unwrap();
    let urls = journal.split("\"server.ready\",\"url\":\"").skip(1);
    urls.map(|it| it.split('"').next().unwrap().to_owned())
        .collect()
}

/// OpenCode finds the tabs of a window by this address alone, and says nothing when it finds none.
#[test]
fn an_opencode_chat_has_an_address_of_its_own_that_stays() {
    let home = Home::new();
    let session = {
        let mut chat = OpenCode::start(&home, &OPENCODE);
        let session = chat.begin(json!({}));
        chat.exit();
        session
    };
    let open_again = || {
        let chat = OpenCode::start(&home, &["--continue", "c1"]);
        assert_eq!(chat.chat.given, session);
        chat
    };
    let chat = open_again();
    let another = OpenCode::start(&home, &OPENCODE);
    another.exit();
    chat.exit();
    let [first, second] = &addresses(&home, "c1")[..] else {
        panic!("it was open twice");
    };
    assert_eq!(first, second);
    let (host, path) = first["http://".len()..].split_once('/').unwrap();
    let other = &addresses(&home, "c2")[0];
    assert!(!other.ends_with(path), "{other}");

    // Another program has the port, on every address of this machine. It gets nothing, and the chat opens.
    let port: u16 = host.split_once(':').unwrap().1.parse().unwrap();
    let theirs = std::net::TcpListener::bind(("0.0.0.0", port)).unwrap();
    theirs.set_nonblocking(true).unwrap();
    open_again().exit();
    assert_ne!(&addresses(&home, "c1")[2], first);
    assert!(theirs.accept().is_err(), "it was asked something");
    drop(theirs);
    open_again().exit();
    assert_eq!(&addresses(&home, "c1")[3], first);
}

/// A chat whose person had a turn, which has ended.
struct Lead<'a> {
    home: &'a Home,
    chat: OpenCode,
    session: String,
}

impl<'a> Lead<'a> {
    fn new(home: &'a Home) -> Self {
        let mut chat = OpenCode::start(home, &OPENCODE);
        let session = chat.begin(json!({}));
        chat.turn(&session);
        Self {
            home,
            chat,
            session,
        }
    }

    /// The person has another program open the same conversation.
    fn again(home: &'a Home, session: String) -> Self {
        let chat = OpenCode::start(home, &["--continue", "c1"]);
        assert_eq!(chat.chat.given, session);
        Self {
            home,
            chat,
            session,
        }
    }

    fn turn(&mut self) {
        self.chat.turn(&self.session);
    }

    fn test(&mut self, what: &str, body: Value) -> Value {
        self.chat.test(what, &self.session, body)
    }

    fn end(&mut self, how: &str) {
        self.test("end", json!({ "how": how }));
    }

    fn path(&self, rest: &str) -> String {
        format!("/api/session/{}/{rest}", self.session)
    }

    fn prompt(&mut self) {
        self.chat.prompt(&self.session);
    }

    /// Whether a turn runs in it.
    fn works(&self) -> bool {
        let session = session(self.home, &self.session);
        session["time"]["busy"] != session["time"]["idle"]
    }

    fn post(&mut self, rest: &str) -> String {
        let path = format!("/api/session/{}/{rest}", self.session);
        let ask = json!({ "method": "POST", "path": path, "body": {} });
        self.chat.ask(ask).0
    }

    /// Its agent has started a spawn that has reported this.
    fn spawn(&mut self, report: &str) -> String {
        let args = ["spawn", "--bg", "--harness", "fake", "--prompt", report];
        let said = self.test("run", json!({ "args": args }));
        let handle = said.as_str().unwrap().split_whitespace().next().unwrap();
        self.home.end(handle);
        handle.to_owned()
    }

    /// What the model has got, or gets next: each item's kind and text.
    fn items(&self) -> Vec<(String, String)> {
        let session = session(self.home, &self.session);
        let items = ["messages", "inbox"].map(|it| session[it].as_array().cloned());
        let items = items.into_iter().flatten().flatten();
        let text = |it: &Value, name: &str| it[name].as_str().unwrap_or_default().to_owned();
        let items = items.map(|it| (text(&it, "type"), text(&it, "text")));
        items.collect()
    }

    /// What Meridian gave it.
    fn given(&self) -> Vec<String> {
        let ours = self.items().into_iter();
        let ours = ours.filter(|(kind, text)| kind == "synthetic" && !text.is_empty());
        ours.map(|(_, text)| text).collect()
    }

    fn wait_given(&self, count: usize) {
        wait_for(|| self.given().len() >= count);
        self.wait_settled();
    }

    fn wait_settled(&self) {
        wait_for(|| {
            let reports = self.home.show("c1").chat_reports.unwrap();
            reports.on_their_way.is_empty()
        });
    }

    fn held_up(&self) -> Option<HeldUp> {
        self.home.show("c1").chat_reports.unwrap().held_up
    }

    /// What the lists say.
    fn is_idle(&self) -> bool {
        self.home.run(&["live"]).contains(" idle")
    }
}

fn is_marked(text: &str) -> bool {
    text.contains("may have had this report before")
}

#[test]
fn a_report_begins_a_turn_of_its_own() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.spawn("the work");
    lead.wait_given(1);
    let given = lead.given();
    assert!(given[0].contains("echo: the work") && !is_marked(&given[0]));
    wait_for(|| !lead.is_idle());
    // It asks as in any other turn.
    lead.test("ask", json!({}));
    lead.chat.event("permission.asked");
    lead.end("succeeded");
    wait_for(|| lead.is_idle());

    lead.test("begin", json!({}));
    // It works on while the person is elsewhere, so nobody else opens it.
    let other = lead.chat.begin(json!({}));
    lead.chat.turn(&other);
    home.wait_until("c1", |it| it.moved_to.is_some());
    let refused = home.refusal(&["--continue", "c1"]);
    assert!(
        refused.contains("still has an execution running"),
        "{refused}"
    );
    lead.chat.exit();
}

#[test]
fn a_report_waits_for_the_prompt_after_an_esc_and_goes_before_it() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.chat.prompt(&lead.session.clone());
    lead.spawn("the work");
    assert_eq!(lead.post("interrupt"), "204");
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    assert_eq!(lead.given().len(), 0);
    lead.chat.prompt(&lead.session.clone());
    let items = lead.items();
    let kinds: Vec<_> = items.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(kinds, ["user", "user", "synthetic", "user"]);
    assert!(!is_marked(&lead.given()[0]));
    lead.wait_settled();

    // While a turn runs, a prompt goes alone.
    lead.spawn("more");
    lead.chat.prompt(&lead.session.clone());
    assert_eq!(lead.given().len(), 1);
    lead.end("succeeded");
    lead.wait_given(2);
    lead.chat.exit();
}

/// OpenCode would take the report into the prompt's turn, whichever it gets first.
#[test]
fn a_prompt_waits_while_a_report_is_on_its_way_into_opencode() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.test("next", json!({ "late": 1000 }));
    lead.spawn("the work");
    wait_for(|| lead.given().len() == 1);
    let began = Instant::now();
    lead.chat.prompt(&lead.session.clone());
    assert!(began.elapsed() > Duration::from_millis(500), "it was sent");
    let kinds: Vec<_> = lead.items().into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["user", "synthetic", "user"]);
    lead.wait_settled();
    lead.chat.exit();
}

#[test]
fn an_opencode_that_takes_no_report_is_given_none() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.test("next", json!({ "status": 400 }));
    lead.spawn("the work");
    wait_for(|| lead.held_up() == Some(HeldUp::NotWithThisCli));
    lead.turn();
    assert_eq!(lead.given().len(), 0);
    let ready = home.show("c1").chat_reports.unwrap().ready;
    assert_eq!(ready.len(), 1, "it can still be read");
    lead.chat.exit();
}

/// Without an answer nobody knows whether a turn still comes of it, so from then on reports only go along with prompts.
#[test]
fn after_a_post_without_an_answer_nothing_starts_by_itself() {
    for (next, arrived) in [
        (json!({ "is_silent": true }), true),
        (json!({ "status": 500 }), false),
    ] {
        let home = Home::new();
        let mut lead = Lead::new(&home);
        lead.test("next", next);
        lead.spawn("one");
        wait_for(|| lead.held_up() == Some(HeldUp::OnlyWithPrompts));
        lead.wait_settled();
        assert_eq!(lead.given().len(), usize::from(arrived));
        lead.end("succeeded");
        lead.turn();
        assert_eq!(lead.given().len(), 1);
        assert_eq!(is_marked(&lead.given()[0]), !arrived);
        lead.spawn("two");
        std::thread::sleep(Duration::from_millis(3000));
        assert_eq!(lead.given().len(), 1);
        for command in [&["live"][..], &["spawn", "show", "c1"]] {
            wait_for(|| {
                let said = home.run(command);
                said.contains("only with its person's prompts")
            });
        }
        lead.turn();
        assert_eq!(lead.given().len(), 2);
        lead.wait_settled();
        lead.chat.exit();
    }
}

/// Whoever has the conversation next has it once, or once more with a mark if the model may have read it.
#[test]
fn a_report_survives_the_end_of_opencode_and_of_the_shim() {
    for (dies, was_saved) in [("before", 0), ("saved", 1), ("shim", 1)] {
        let home = Home::new();
        let mut lead = Lead::new(&home);
        let next = match dies {
            "shim" => json!({ "is_silent": true }),
            _ => json!({ "dies": dies }),
        };
        lead.test("next", next);
        lead.spawn("the work");
        if dies == "shim" {
            wait_for(|| lead.given().len() == 1);
            kill(home.shim("c1"));
        }
        wait_for(|| home.count("c1", "server.ended") == 1);
        lead.chat.chat.enter("exit 0");
        lead.chat.chat.end();
        wait_for(|| home.count("c1", "process.ended") == 1);
        assert_eq!(lead.given().len(), was_saved, "{dies}");

        let mut lead = Lead::again(&home, lead.session);
        lead.wait_settled();
        lead.turn();
        lead.wait_given(1);
        assert_eq!(lead.given().len(), 1, "{dies}");
        assert_eq!(is_marked(&lead.given()[0]), was_saved == 0, "{dies}");
        lead.chat.exit();
    }
}

#[test]
fn what_opencode_took_without_a_daemon_the_next_one_hears_of() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.test("next", json!({ "late": 1000 }));
    lead.spawn("the work");
    wait_for(|| lead.given().len() == 1);
    home.kill_daemon();
    std::thread::sleep(Duration::from_millis(1000));
    lead.end("succeeded");
    lead.wait_settled();
    lead.turn();
    assert_eq!(lead.given().len(), 1);
    lead.chat.exit();
}

/// The daemon is there and doesn't answer, until this is dropped.
#[cfg(unix)]
struct Silence(String);

#[cfg(unix)]
impl Silence {
    fn of(home: &Home) -> Self {
        let silence = Self(home.daemon().to_string());
        silence.signal("-STOP");
        silence
    }

    fn signal(&self, name: &str) {
        let mut kill = std::process::Command::new("kill");
        assert!(kill.args([name, &self.0]).status().unwrap().success());
    }
}

#[cfg(unix)]
impl Drop for Silence {
    fn drop(&mut self) {
        self.signal("-CONT");
    }
}

#[cfg(unix)]
#[test]
fn an_esc_stops_the_prompt_that_was_held_before_it() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.prompt();
    lead.spawn("the work");
    let silence = Silence::of(&home);
    let (prompt, esc) = (lead.path("prompt"), lead.path("interrupt"));
    lead.chat.send(&prompt, json!({ "id": "msg_held" }));
    std::thread::sleep(Duration::from_millis(80));
    lead.chat.send(&esc, json!({}));
    // Their order says little here, as the TUI hears each on a connection of its own.
    let mut answers = [(); 2].map(|()| lead.chat.answer()["status"].take().to_string());
    answers.sort();
    assert_eq!(answers, [r#""200""#, r#""204""#]);
    assert!(!lead.works(), "the prompt came after the Esc");
    drop(silence);
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    std::thread::sleep(Duration::from_millis(500));
    let kinds: Vec<_> = lead.items().into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["user", "user", "user"]);
    assert!(!lead.works());
    lead.turn();
    assert_eq!(lead.given().len(), 1);
    lead.chat.exit();
}

#[cfg(unix)]
#[test]
fn a_prompt_that_is_lost_while_it_is_held_leaves_the_chat_waiting() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let silence = Silence::of(&home);
    let body = json!({ "id": "msg_lost" });
    let ask = json!({ "method": "POST", "path": lead.path("prompt"), "body": body, "breaks": 120 });
    lead.chat.chat.enter(&ask.to_string());
    std::thread::sleep(Duration::from_millis(400));
    drop(silence);
    home.run(&["message", "c1", "hello"]);
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    assert!(lead.is_idle());
    assert_eq!(lead.items().len(), 1, "it never got to OpenCode");
    lead.turn();
    assert!(lead.given()[0].contains("hello"));
    lead.chat.exit();
}

/// The first one reads no more, and a long prompt fills all that lies between it and the server.
#[test]
fn a_tui_that_reads_nothing_hides_nothing_from_meridian() {
    for begins in [false, true] {
        let home = Home::new();
        let mut lead = Lead::new(&home);
        if !begins {
            lead.prompt();
        }
        let other = lead.chat.begin(json!({}));
        lead.chat.prompt(&other);
        home.wait_until("c1", |it| it.moved_to.is_some());
        lead.chat.chat.enter("join");
        lead.chat.event("server.connected");
        let long = json!({ "id": "msg_long", "text": "x".repeat(20 << 20) });
        lead.chat
            .done(&format!("/api/session/{other}/prompt"), long);
        for _ in 0..45 {
            lead.test("ask", json!({}));
        }
        match begins {
            true => drop(lead.test("begin", json!({}))),
            false => lead.end("succeeded"),
        }
        lead.chat.chat.enter("leave");
        std::thread::sleep(Duration::from_millis(500));
        let again = ["--continue", "c1"];
        if begins {
            let refused = home.refusal(&again);
            assert!(refused.contains("still has an execution"), "{refused}");
        } else {
            Lead::again(&home, lead.session.clone()).chat.exit();
        }
        lead.chat.exit();
    }
}

#[test]
fn nobody_opens_a_conversation_while_meridian_does_not_know_what_runs() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.prompt();
    let other = lead.chat.begin(json!({}));
    lead.chat.turn(&other);
    home.wait_until("c1", |it| it.moved_to.is_some());
    lead.test("cut", json!({ "is_mute": true }));
    lead.end("succeeded");
    let again = ["--continue", "c1"];
    wait_for(|| home.refusal(&again).contains("lost sight"));
    lead.test("speak", json!({}));
    wait_for(|| {
        let log = std::fs::read_to_string(home.log("c1")).unwrap();
        log.contains(r#""is_known":true"#)
    });
    Lead::again(&home, lead.session.clone()).chat.exit();
    lead.chat.exit();
}

/// Half a second is what they may wait for each other, and the rest is for a busy machine.
const LIMIT: Duration = Duration::from_millis(900);

/// Each of them is answered only at its end, and the first prompt is given up.
#[test]
fn an_esc_waits_no_longer_behind_many() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let (shell, prompt, esc) = (
        lead.path("shell"),
        lead.path("prompt"),
        lead.path("interrupt"),
    );
    for _ in 0..4 {
        lead.chat.send(&shell, json!({ "command": "sleep 100" }));
        std::thread::sleep(Duration::from_millis(15));
    }
    let body = json!({ "id": "msg_lost" });
    let ask = json!({ "method": "POST", "path": prompt, "body": body, "breaks": 1 });
    lead.chat.chat.enter(&ask.to_string());
    lead.chat.send(&prompt, json!({ "id": "msg_next" }));
    std::thread::sleep(Duration::from_millis(15));
    let began = Instant::now();
    lead.chat.send(&esc, json!({}));
    // Their order says little here, as the TUI hears each on a connection of its own.
    let mut answers = [(); 2].map(|()| lead.chat.answer()["status"].take().to_string());
    answers.sort();
    let took = began.elapsed();
    assert_eq!(answers, [r#""200""#, r#""204""#]);
    assert!(took < LIMIT, "{took:?}");
    assert!(!lead.works(), "the prompt came after the Esc");
    lead.chat.send("/test/exit_shell", json!({}));
    for _ in 0..5 {
        lead.chat.answer();
    }
    lead.chat.exit();
}

/// As without Meridian, it isn't before anything until all of it is there.
#[test]
fn an_esc_waits_for_no_prompt_that_is_still_on_its_way() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.prompt();
    let body = json!({ "id": "msg_late" });
    let ask = json!({ "method": "POST", "path": lead.path("prompt"), "body": body, "late": 2000 });
    lead.chat.chat.enter(&ask.to_string());
    std::thread::sleep(Duration::from_millis(100));
    let began = Instant::now();
    let answer = lead.post("interrupt");
    let took = began.elapsed();
    assert!(took < LIMIT, "{took:?}");
    assert_eq!(answer, "204");
    assert!(!lead.works());
    assert_eq!(lead.chat.answer()["status"], "200");
    assert!(lead.works(), "it came after the Esc");
    lead.chat.exit();
}

/// OpenCode saves the report and never says so.
#[test]
fn a_report_holds_no_prompt_up_for_long_and_none_after_it() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    for count in 1..3 {
        lead.prompt();
        lead.spawn(&format!("work {count}"));
        assert_eq!(lead.post("interrupt"), "204");
        wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
        lead.test("next", json!({ "is_silent": true }));
        for _ in 0..2 {
            let began = Instant::now();
            lead.prompt();
            assert!(began.elapsed() < LIMIT, "{:?}", began.elapsed());
        }
        assert_eq!(lead.given().len(), count);
        // It began no turn, so nothing has to stay away.
        lead.wait_settled();
        lead.end("succeeded");
    }
    lead.spawn("the last");
    lead.wait_given(3);
    assert!(!lead.given().iter().any(|it| is_marked(it)));
    lead.chat.exit();
}

#[test]
fn a_shell_command_that_goes_on_keeps_reports_away_and_says_so() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let shell = lead.path("shell");
    lead.chat.send(&shell, json!({ "command": "sleep 100" }));
    lead.spawn("one");
    wait_for(|| lead.held_up() == Some(HeldUp::RequestOpen));
    for said in [home.run(&["live"]), home.run(&["spawn", "show", "c1"])] {
        assert!(said.contains("asked for"), "{said}");
    }
    let offers = || home.count("c1", "reports.given");
    let before = offers();
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(offers(), before, "it was offered again");
    assert_eq!(lead.given().len(), 0);
    // A prompt takes it along.
    lead.turn();
    assert_eq!(lead.given().len(), 1);
    lead.spawn("two");
    wait_for(|| lead.held_up() == Some(HeldUp::RequestOpen));
    lead.chat.send("/test/exit_shell", json!({}));
    for _ in 0..2 {
        lead.chat.answer();
    }
    lead.wait_given(2);
    lead.chat.exit();
}

#[test]
fn whoever_misses_events_waits_for_the_person() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    lead.chat.events.clear();
    lead.test("cut", json!({}));
    lead.chat.event("server.connected");
    lead.spawn("the work");
    wait_for(|| lead.held_up() == Some(HeldUp::WaitsForPerson));
    lead.turn();
    lead.wait_given(1);
    lead.chat.exit();
}

#[test]
fn what_a_spawn_asks_for_is_shown_wherever_the_person_is() {
    let home = Home::new();
    let mut lead = Lead::new(&home);
    let elsewhere = json!({ "method": "GET", "path": "/api/model?location%5Bdirectory%5D=%2Felse%20where", "body": {} });
    lead.chat.ask(elsewhere);
    let args = json!([
        "spawn",
        "--bg",
        "--harness",
        "fake",
        "--prompt",
        "more",
        "--arg",
        "--permission"
    ]);
    lead.test("run", json!({ "args": args }));
    let shown = [(); 2].map(|()| lead.chat.event("tui.toast.show"));
    let directories = shown
        .each_ref()
        .map(|it| it["location"]["directory"].as_str().unwrap());
    let here = home.work.path().canonicalize().unwrap();
    assert!(directories.contains(&"/else where"), "{directories:?}");
    assert!(
        directories.contains(&here.to_str().unwrap()),
        "{directories:?}"
    );
    let text = shown[0]["data"]["message"].as_str().unwrap();
    assert!(
        text.contains("p1 asks you to let it use") && text.contains("spawn answer p1 "),
        "{text}"
    );
    assert!(shown[0]["data"]["duration"].as_u64().unwrap() > 1000);
    assert_eq!(lead.given().len(), 0);

    // A TUI that comes again has nothing on its screen, and without a daemon nobody knows whether it still counts.
    lead.test("cut", json!({}));
    lead.chat.event("server.connected");
    for _ in directories {
        let again = lead.chat.event("tui.toast.show");
        let again = again["data"]["message"].as_str().unwrap();
        assert_eq!(again.lines().next(), text.lines().next());
    }
    home.kill_daemon();
    assert_eq!(lead.chat.event("tui.toast.show")["data"]["duration"], 1);
    lead.chat.exit();
}
