//! Chats, with a stand-in for Claude and with the fake TUI, that a test types into.

#![allow(dead_code, reason = "not every test needs all of it")]

use super::home::Home;
use meridian::wire::{ClientRequest, ClientResponse};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Lines, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// A chat with a stand-in for Claude that runs the hooks and the MCP server Meridian gives it.
pub struct Chat {
    pub next: Child,
    /// The process of the CLI.
    pub tui: u32,
    /// Its arguments, as JSON. The stand-in for Codex doesn't say them.
    pub given: String,
    pub stdin: ChildStdin,
    pub lines: Lines<BufReader<ChildStdout>>,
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

    pub fn start_with(mut command: Command) -> Self {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut next = command.spawn().unwrap();
        let mut lines = BufReader::new(next.stdout.take().unwrap()).lines();
        let first = lines.next().unwrap().unwrap();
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
            told,
        }
    }

    pub fn enter(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
    }

    pub fn line(&mut self) -> String {
        loop {
            let line = self.lines.next().unwrap().unwrap();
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
    pub fn told(&mut self) -> Value {
        if let Some(told) = self.told.pop_front() {
            return told;
        }
        let line = self.lines.next().unwrap().unwrap();
        let told = line.strip_prefix("client: ");
        serde_json::from_str(told.unwrap_or_else(|| panic!("{line}"))).unwrap()
    }

    pub fn json(&mut self) -> Value {
        serde_json::from_str(&self.line()).unwrap()
    }

    /// Returns what the hook answered.
    pub fn go_to(&mut self, session: &str) -> Value {
        self.enter(&format!("move {session}"));
        self.json()["moved"].take()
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
        let shows = ClientRequest::ReportConversation {
            native_id: session.to_owned(),
            shown: true,
            tool_use_id: None,
            instructions: None,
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

    pub fn exit(mut self) {
        self.enter("exit 0");
        assert!(self.next.wait().unwrap().success());
    }
}
