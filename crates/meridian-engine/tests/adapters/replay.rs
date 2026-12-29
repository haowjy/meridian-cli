//! Plays a recorded or made-up conversation to the engine, with the adapter of its CLI.

use meridian_engine::adapter::{
    HarnessKind, LaunchRequest, Sandbox, SandboxPolicy, SessionMode, System,
};
use meridian_engine::core::{Engine, EngineStep, Input};
use meridian_engine::events::HarnessEvent as Event;
use serde_json::Value;
use std::path::Path;

pub fn message(id: &str, may_join: bool) -> Input {
    Input::Message {
        id: id.into(),
        text: format!("text of {id}"),
        may_join,
    }
}

pub fn interrupt(target: Option<&str>) -> Input {
    Input::Interrupt {
        interrupt_id: "the-interrupt".into(),
        target_message_id: target.map(str::to_owned),
    }
}

/// The text of these events, without the reasoning.
pub fn streamed(events: &[Event]) -> String {
    let text = events.iter().filter_map(|event| match event {
        Event::Stream {
            text,
            reasoning: false,
        } => Some(text.as_str()),
        _ => None,
    });
    text.collect()
}

/// One short line for an event, and none for those that only show progress.
pub fn brief(event: &Event) -> Option<String> {
    let ids = |ids: &[String]| ids.join("+");
    Some(match event {
        Event::Phase { .. } | Event::Stream { .. } | Event::ResponseCompleted { .. } => {
            return None;
        }
        Event::ToolStart { .. } | Event::ToolEnd { .. } => return None,
        Event::NativeBound { .. } => "bound".into(),
        Event::ExecutionStarted { message_ids } => format!("started {}", ids(message_ids)),
        Event::ExecutionJoined { message_ids } => format!("joined {}", ids(message_ids)),
        Event::MessageSending { id } => format!("sending {id}"),
        Event::MessageRefused { id } => format!("refused {id}"),
        Event::MessageFailed { id, .. } => format!("failed {id}"),
        Event::MessageUnknown { id } => format!("unknown {id}"),
        Event::MessageWithdrawn { id } => format!("withdrawn {id}"),
        Event::MessageSaved { ids: saved } => format!("saved {}", ids(saved)),
        Event::PermissionOpened { tool, .. } => format!("asks {tool}"),
        Event::PermissionClosed { decision, .. } => format!("closed {decision}"),
        Event::BackgroundChanged { running } => format!("background {running}"),
        Event::ExecutionCompleted { text } => format!("completed {text}"),
        Event::ExecutionCancelled { interrupt_id, .. } => {
            format!(
                "cancelled {}",
                interrupt_id.as_deref().unwrap_or("by itself")
            )
        }
        Event::ExecutionError { reason, .. } => format!("error {reason}"),
        Event::HarnessExited { .. } => "exited".into(),
        Event::ConversationHeld { native_id, .. } => format!("held {native_id}"),
        Event::SubagentHeld { native_id, .. } => format!("subagent held {native_id}"),
        Event::ConversationShown { native_id, .. } => format!("shown {native_id}"),
        Event::ConversationActive { native_id, active } => format!("active {native_id} {active}"),
        Event::ActivityKnown { is_known } => format!("activity known {is_known}"),
        Event::InstructionsHeld { native_id, .. } => format!("instructions held {native_id}"),
        Event::UnknownMessage { kind, .. } => format!("reported {kind}"),
    })
}

/// A message that is saved at the moment an execution takes it up isn't mentioned again.
pub fn briefs(events: &[Event]) -> Vec<String> {
    let mut briefs: Vec<String> = Vec::new();
    for brief in events.iter().filter_map(brief) {
        let saved = brief.strip_prefix("saved ");
        let last = briefs.last().and_then(|it| it.split_once(' '));
        let at_once = matches!(last, Some(("started" | "joined", ids)) if saved == Some(ids));
        if !at_once {
            briefs.push(brief);
        }
    }
    briefs
}

/// Of a recording.
pub fn lines(name: &str) -> Vec<String> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let recording = std::fs::read_to_string(fixtures.join(name)).unwrap();
    recording.lines().map(str::to_owned).collect()
}

pub struct Run {
    pub engine: Engine,
    recording: std::vec::IntoIter<String>,
    pub events: Vec<Event>,
    /// What was written to the CLI and not looked at yet.
    pub written: Vec<Value>,
    /// The CLI was to be signalled.
    pub signalled: bool,
}

/// With a whole path, on any system.
pub fn ask_first(request: &mut LaunchRequest) {
    let [ledger, temp_dir] = match cfg!(windows) {
        true => [r"C:\ledger", r"C:\temp"],
        false => ["/ledger", "/temp"],
    };
    request.sandbox = Some(Sandbox {
        policy: SandboxPolicy::read_and_ask(),
        ledger: ledger.into(),
        temp_dir: temp_dir.into(),
        server: None,
    });
}

impl Run {
    pub fn new(kind: HarnessKind, mode: SessionMode, asks_first: bool, recording: &str) -> Self {
        let mut request = LaunchRequest::new(kind, mode, "/work".into());
        // The recordings are from there.
        request.system = System::Linux;
        if asks_first {
            ask_first(&mut request);
        }
        Self::of(&request, recording)
    }

    pub fn of(request: &LaunchRequest, recording: &str) -> Self {
        Self::with(Engine::new(request, None), recording)
    }

    pub fn with(engine: Engine, recording: &str) -> Self {
        let recorded = match recording {
            "" => Vec::new(),
            name => lines(name),
        };
        let read = recorded.iter().filter_map(|line| line.strip_prefix("< "));
        let lines: Vec<_> = read.map(str::to_owned).collect();
        let mut run = Self {
            engine,
            recording: lines.into_iter(),
            events: Vec::new(),
            written: Vec::new(),
            signalled: false,
        };
        run.input(Input::Opened);
        run
    }

    pub fn claude(recording: &str) -> Self {
        Self::new(HarnessKind::Claude, SessionMode::Fresh, false, recording)
    }

    pub fn codex(recording: &str) -> Self {
        Self::new(HarnessKind::Codex, SessionMode::Fresh, false, recording)
    }

    pub fn take(&mut self, step: EngineStep) {
        self.events.extend(step.events);
        self.signalled |= step.request_signal_interrupt;
        let lines = step.lines_to_write.iter();
        self.written
            .extend(lines.map(|line| serde_json::from_str::<Value>(line).unwrap()));
    }

    pub fn input(&mut self, input: Input) {
        let step = self.engine.input(input);
        self.take(step);
    }

    pub fn feed(&mut self, line: Value) {
        self.line(&line.to_string());
    }

    pub fn line(&mut self, line: &str) {
        let step = self.engine.stdout_line(line);
        self.take(step);
    }

    pub fn tick(&mut self, now_ms: u64) {
        let step = self.engine.tick(now_ms);
        self.take(step);
    }

    pub fn exit(&mut self) {
        let step = self.engine.exited(Some(0), None, 0, None);
        self.take(step);
    }

    /// Play the recording up to and including the next line with this text in it.
    pub fn until(&mut self, text: &str) {
        loop {
            let line = self.recording.next().expect(text);
            let step = self.engine.stdout_line(&line);
            self.take(step);
            if line.contains(text) {
                return;
            }
        }
    }

    pub fn rest(&mut self) {
        while let Some(line) = self.recording.next() {
            let step = self.engine.stdout_line(&line);
            self.take(step);
        }
    }

    pub fn answer(&mut self, allow: bool) {
        let id = self.engine.core.permissions.first().unwrap().clone();
        let message = None;
        self.input(Input::Answer { id, allow, message });
    }

    #[track_caller]
    pub fn expect(&mut self, expected: &[&str]) {
        assert_eq!(briefs(&std::mem::take(&mut self.events)), expected);
    }

    pub fn written(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.written)
    }

    /// Input and output tokens of each model call so far.
    pub fn usage(&self) -> Vec<(u64, u64)> {
        let usage = self.events.iter().filter_map(|event| match event {
            Event::ResponseCompleted {
                input_tokens,
                output_tokens,
                ..
            } => Some((*input_tokens, *output_tokens)),
            _ => None,
        });
        usage.collect()
    }
}
