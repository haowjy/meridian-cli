//! What a person's Codex chat rests on that Codex documents nowhere, asked of the real `codex app-server` with a scripted
//! model, so without a login and without cost. Run it on each new version of Codex:
//! `cargo test -p meridian-engine --test live_codex_chat -- --ignored`.

#[path = "support/scripted_model.rs"]
mod scripted_model;

use meridian_engine::adapter::codex_tui::{FromTui, Gift, Instead, News, Talk, TuiLink};
use meridian_engine::adapter::{Fate, Telling};
use scripted_model::ScriptedModel;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(30);

struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    link: TuiLink,
    talk: Talk,
    news: Vec<News>,
    /// What the TUI hears.
    heard: Vec<Value>,
    asked: u64,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(home: &Path, model: &ScriptedModel, limit: Option<u32>) -> Self {
        let limit = limit.map(|it| format!("tool_output_token_limit = {it}\n"));
        let config = format!(
            "model = \"gpt-5.6-luna\"\nmodel_provider = \"scripted\"\n{}\
             approval_policy = \"never\"\nsandbox_mode = \"danger-full-access\"\n\
             [model_providers.scripted]\nname = \"scripted\"\nbase_url = \"{}/v1\"\nwire_api = \"responses\"\n",
            limit.unwrap_or_default(),
            model.url
        );
        std::fs::write(home.join("config.toml"), config).unwrap();
        let mut child = Command::new("codex")
            .arg("app-server")
            .current_dir(home)
            .env("CODEX_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("Codex is installed");
        let (sender, lines) = channel();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        let mut server = Self {
            stdin: child.stdin.take().unwrap(),
            child,
            lines,
            link: TuiLink::default(),
            talk: Talk::default(),
            news: Vec::new(),
            heard: Vec::new(),
            asked: 0,
        };
        let client = json!({ "name": "codex-tui", "version": "0.0.0" });
        let capabilities = json!({ "experimentalApi": true });
        server.ask(
            "initialize",
            json!({ "clientInfo": client, "capabilities": capabilities }),
        );
        server.send(&json!({ "method": "initialized" }).to_string());
        server
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
    }

    /// Reads on until this is so.
    fn until(&mut self, what: &str, is_so: impl Fn(&Self) -> bool) {
        let limit = Instant::now() + LIMIT;
        while !is_so(self) {
            assert!(Instant::now() < limit, "{what}: {:#?}", self.heard);
            if let Ok(line) = self.lines.recv_timeout(Duration::from_millis(50)) {
                match self.link.from_server(&line, &mut self.talk).instead {
                    None => self.heard.push(serde_json::from_str(&line).unwrap()),
                    Some(Instead::ToServer(request)) => self.send(&request),
                    Some(Instead::Nothing | Instead::Instruct { .. } | Instead::ToTui(_)) => {}
                }
            }
            for look in self.talk.to_look(None) {
                let seen = look.read();
                assert!(seen.problem().is_none());
                self.talk.looked(seen);
            }
            self.news.extend(self.talk.news());
        }
    }

    /// As the TUI. Returns the whole answer.
    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.asked += 1;
        let id = json!(self.asked);
        let request = json!({ "id": id, "method": method, "params": params }).to_string();
        let request = match self.link.from_tui(&request, &mut self.talk) {
            FromTui::Pass => request,
            FromTui::Open(opening) => self.link.open(opening, Telling::default()),
            FromTui::Hold(prompt) => self.talk.let_go(prompt, None),
        };
        self.send(&request);
        let is_it = |it: &Value| it["id"] == id && it["method"].is_null();
        self.until(method, |server| server.heard.iter().any(is_it));
        self.heard.iter().find(|it| is_it(it)).unwrap().clone()
    }

    fn refusal(&mut self, method: &str, params: Value) -> String {
        let answer = self.ask(method, params);
        let message = answer["error"]["message"].as_str();
        message.unwrap_or_else(|| panic!("{answer}")).to_owned()
    }

    fn rests(&mut self) {
        let has_ended = |it: &News| matches!(it, News::Ended { .. });
        self.until("the turn ends", |it| it.news.iter().any(has_ended));
        self.news.clear();
    }
}

fn begins(message: &str, beginning: &str) {
    assert!(message.starts_with(beginning), "{message}");
}

#[test]
#[ignore = "it needs Codex"]
fn live_codex_takes_what_the_shim_gives() {
    for limit in [None, Some(100)] {
        let home = tempfile::tempdir().unwrap();
        let sleep = json!({ "cmd": "sleep 2" });
        let model = ScriptedModel::new(vec![("exec_command", sleep)]);
        let mut server = Server::start(home.path(), &model, limit);
        let opened = server.ask("thread/start", json!({ "cwd": home.path() }));
        let thread = &opened["result"]["thread"]["id"];
        let turn = |input: Value| json!({ "threadId": thread, "input": input });
        let prompt = json!([{ "type": "text", "text": "hi" }]);

        let mut steer = turn(prompt.clone());
        steer["expectedTurnId"] = json!("none");
        let refused = server.refusal("turn/steer", steer);
        begins(&refused, "no active turn to steer");
        let mut unreadable = turn(prompt.clone());
        unreadable["additionalContext"] = json!({ "a": { "value": "x" } });
        let refused = server.refusal("turn/start", unreadable);
        begins(&refused, "Invalid request: ");

        server.news.clear();
        let mut persons = turn(prompt);
        persons["clientUserMessageId"] = json!("mine");
        server.ask("turn/start", persons);
        let refused = server.refusal("turn/start", turn(json!([])));
        begins(&refused, "failed to submit turn input: EmptyInput");
        server.rests();

        let text: String = (0..6_000).map(|it| format!("<{it:08}>")).collect();
        let native_id = thread.as_str().unwrap();
        let gift = Gift {
            offer: "c1.0",
            native_id,
            text: &text,
            shown: Some("The report of **p1** is in."),
            begins: false,
        };
        let request = server.talk.start(gift, "2026-12-29T00:00:00Z").unwrap();
        server.send(&request);
        let arrived = News::Settled {
            offer: "c1.0".to_owned(),
            fate: Fate::Arrived,
        };
        server.until("it arrives", |it| it.news.contains(&arrived));
        let is_shown = |it: &Value| it["params"]["item"]["kind"] == "automation";
        server.until("the TUI shows it", |it| it.heard.iter().any(is_shown));
        server.rests();

        let asked = model.asked();
        let input = asked.last().unwrap()["input"].as_array().unwrap();
        let outputs = input.iter().filter(|it| it["name"] == "meridian");
        let parts = outputs.map(|it| it["output"].as_str().unwrap().rsplit_once('\n').unwrap().0);
        let whole: String = parts.collect();
        assert!(whole.starts_with(&text), "not whole or not in order");
    }
}
