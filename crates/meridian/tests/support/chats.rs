//! Chats, with a stand-in for Claude and with the fake TUI, that a test types into.

#![allow(dead_code, reason = "not every test needs all of it")]

use super::home::{Home, Lines, end_of};
use meridian::wire::{ClientRequest, ClientResponse};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Write;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};

/// A chat with a stand-in for Claude that runs the hooks and the MCP server Meridian gives it.
pub struct Chat {
    pub next: Child,
    /// The process of the CLI.
    pub tui: u32,
    /// Its arguments, as JSON. The stand-in for Codex doesn't say them.
    pub given: String,
    pub stdin: ChildStdin,
    lines: Lines,
    /// The last that was typed: what a line that never comes would have answered.
    entered: String,
    /// What its client was told while something else was read.
    told: VecDeque<Value>,
}

pub const CLAUDE: [&str; 6] = [
    "--harness",
    "claude",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
    "--arg",
    "--tui",
];

pub const PI: [&str; 6] = [
    "--harness",
    "pi",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
    "--arg",
    "--tui",
];

pub const FAKE: [&str; 6] = [
    "--harness",
    "fake",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
    "--arg",
    "--tui",
];

impl Chat {
    pub fn start(home: &Home, args: &[&str]) -> Self {
        Self::start_with(home.command(args))
    }

    #[track_caller]
    pub fn start_with(mut command: Command) -> Self {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut next = command.spawn().unwrap();
        let lines = Lines::of(next.stdout.take().unwrap());
        let entered = "its start".to_owned();
        let first = lines.next(&entered).unwrap();
        let first = first.strip_prefix("READY ").unwrap();
        let (tui, given) = first.split_once(' ').unwrap_or((first, ""));
        let (tui, given) = (tui.parse().unwrap(), given.to_owned());
        let stdin = next.stdin.take().unwrap();
        let told = VecDeque::new();
        Self {
            next,
            tui,
            given,
            stdin,
            lines,
            entered,
            told,
        }
    }

    pub fn enter(&mut self, line: &str) {
        line.clone_into(&mut self.entered);
        writeln!(self.stdin, "{line}").unwrap();
    }

    #[track_caller]
    pub fn line(&mut self) -> String {
        loop {
            let line = self.lines.next(&self.entered).unwrap();
            match line.strip_prefix("client: ") {
                Some(told) => self.told.push_back(serde_json::from_str(told).unwrap()),
                None => return line,
            }
        }
    }

    /// A client like Meridian's plugin stays with it from here on, in the place of the one before.
    pub fn follow(&mut self, session: &str) {
        self.enter(&format!("follow {session}"));
        assert_eq!(self.told(), "done");
    }

    pub fn say(&mut self, word: Value) {
        self.enter(&format!("say {word}"));
    }

    /// The next that a client is told.
    #[track_caller]
    pub fn told(&mut self) -> Value {
        if let Some(told) = self.told.pop_front() {
            return told;
        }
        let line = self.lines.next(&self.entered).unwrap();
        let told = line.strip_prefix("client: ");
        serde_json::from_str(told.unwrap_or_else(|| panic!("{line}"))).unwrap()
    }

    #[track_caller]
    pub fn json(&mut self) -> Value {
        let line = self.line();
        let json = serde_json::from_str(&line);
        json.unwrap_or_else(|error| panic!("{error} after {}: {line}", self.entered))
    }

    /// To one that was there before, as with `/resume`. Returns what the hook answered.
    pub fn go_to(&mut self, session: &str) -> Value {
        self.enter(&format!("move {session} resume"));
        self.json()["moved"].take()
    }

    /// To a new one, as with `/clear`.
    pub fn clear(&mut self, session: &str) {
        self.enter(&format!("move {session} clear"));
        self.json();
    }

    /// Meridian's output, and whether it did what it was asked.
    pub fn cli(&mut self, session: &str, args: &[&str]) -> (String, bool) {
        self.enter(&format!("cli-as {session} {}", json!(args)));
        let ran = self.json();
        (ran["ran"].as_str().unwrap().to_owned(), ran["code"] == 0)
    }

    /// Of a [`FAKE`] one: what the daemon answers to a child of its TUI.
    pub fn ask(&mut self, session: &str, request: &ClientRequest) -> ClientResponse {
        self.enter(&format!("ask {session} {}", json!(request)));
        serde_json::from_str(&self.line()).unwrap()
    }

    /// It has this conversation on its screen from here on.
    pub fn turn_to(&mut self, session: &str) {
        self.shows(session, false);
    }

    /// The same, and its person has just begun it.
    pub fn begin(&mut self, session: &str) {
        self.shows(session, true);
    }

    fn shows(&mut self, session: &str, begins: bool) {
        let shows = ClientRequest::ReportConversation {
            native_id: session.to_owned(),
            shown: true,
            tool_use_id: None,
            instructions: None,
            begins,
            chat: None,
        };
        let answer = self.ask(session, &shows);
        let is_done = matches!(answer, ClientResponse::ConversationReported { .. });
        assert!(is_done, "{answer:?}");
    }

    /// The same of its tool. `how` is `tool` or `bare-tool`.
    pub fn tool(&mut self, how: &str, args: &[&str]) -> (String, bool) {
        self.enter(&format!("{how} {}", json!({ "args": args })));
        self.tool_answer()
    }

    pub fn tool_answer(&mut self) -> (String, bool) {
        let answer = self.json();
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str();
        let text = text.unwrap_or_else(|| panic!("{answer}"));
        (text.to_owned(), result["isError"] == false)
    }

    #[track_caller]
    pub fn exit(mut self) {
        self.enter("exit 0");
        assert!(self.end().success());
    }

    /// How `meridian-next` ended, once what was done to it or its CLI has had that effect.
    #[track_caller]
    pub fn end(&mut self) -> ExitStatus {
        end_of(&mut self.next, &self.entered)
    }
}

/// A chat with a stand-in for both halves of Codex.
pub struct Codex {
    pub chat: Chat,
    asked: u32,
    /// Answers that came while another was waited for.
    pub early: Vec<Value>,
}

pub const CODEX: [&str; 6] = [
    "--harness",
    "codex",
    "--program",
    env!("CARGO_BIN_EXE_fake_agent"),
    "--arg",
    "--tui",
];

impl Codex {
    /// Returns the conversation on its screen too.
    pub fn start(home: &Home, args: &[&str]) -> (Self, String) {
        let mut codex = Self {
            chat: Chat::start(home, args),
            asked: 1,
            early: Vec::new(),
        };
        let opened = codex.answer(&json!(1));
        let id = opened["thread"]["id"].as_str().unwrap().to_owned();
        (codex, id)
    }

    pub fn ask(&mut self, id: &str, method: &str, params: Value) -> Value {
        self.asked += 1;
        let id = json!(format!("{id}{}", self.asked));
        let message = json!({ "id": id, "method": method, "params": params });
        self.chat.enter(&message.to_string());
        id
    }

    pub fn answer(&mut self, id: &Value) -> Value {
        self.reply(id)["result"].take()
    }

    pub fn reply(&mut self, id: &Value) -> Value {
        loop {
            if let Some(at) = self.early.iter().position(|it| it["id"] == *id) {
                return self.early.remove(at);
            }
            let answer = self.chat.json();
            self.early.push(answer);
        }
    }

    pub fn refused(&mut self, id: &Value) -> String {
        let reply = self.reply(id);
        let why = reply["error"]["message"].as_str();
        why.unwrap_or_else(|| panic!("{reply}")).to_owned()
    }

    /// A new conversation. `id` is how the request's own ID begins.
    pub fn open(&mut self, id: &str, params: Value) -> String {
        let asked = self.ask(id, "thread/start", params);
        let opened = self.answer(&asked);
        opened["thread"]["id"].as_str().unwrap().to_owned()
    }

    pub fn resume(&mut self, thread: &str) {
        let asked = self.ask("", "thread/resume", json!({ "threadId": thread }));
        self.answer(&asked);
    }

    pub fn turn(&mut self, thread: &str, is: &str) {
        let asked = self.ask("", "turn", json!({ "threadId": thread, "is": is }));
        self.answer(&asked);
    }

    /// What an agent in this conversation gets from Meridian, by `shell` or `tool`.
    pub fn meridian(&mut self, how: &str, thread: &str, args: &[&str]) -> (String, bool) {
        let asked = self.ask("", how, json!({ "threadId": thread, "args": args }));
        self.said(&asked)
    }

    pub fn said(&mut self, asked: &Value) -> (String, bool) {
        let answer = self.answer(asked);
        let text = answer["text"].as_str().unwrap().to_owned();
        (text, answer["done"] == true)
    }

    /// The next message that isn't an answer: the server asks something, or a note for the person.
    pub fn asked(&mut self) -> Value {
        loop {
            let is_it = |it: &Value| !it["method"].is_null();
            if let Some(at) = self.early.iter().position(is_it) {
                return self.early.remove(at);
            }
            let message = self.chat.json();
            self.early.push(message);
        }
    }
}
