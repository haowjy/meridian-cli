//! Chats, with a stand-in for Claude and with the fake TUI, that a test types into.

#![allow(dead_code, reason = "not every test needs all of it")]

use super::home::Home;
use meridian::wire::{ClientRequest, ClientResponse};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Lines, Write};
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

/// A chat with a stand-in for Claude that runs the hooks and the MCP server Meridian gives it.
pub struct Chat {
    pub next: Child,
    pub stdin: ChildStdin,
    pub lines: Lines<BufReader<ChildStdout>>,
}

pub const CLAUDE: [&str; 6] = [
    "--harness",
    "claude",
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
        let mut command = home.command(args);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut next = command.spawn().unwrap();
        let mut lines = BufReader::new(next.stdout.take().unwrap()).lines();
        let first = lines.next().unwrap().unwrap();
        assert!(first.starts_with("READY"), "{first}");
        let stdin = next.stdin.take().unwrap();
        Self { next, stdin, lines }
    }

    pub fn enter(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
    }

    pub fn line(&mut self) -> String {
        self.lines.next().unwrap().unwrap()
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
